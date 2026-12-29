import UIKit
import os

/// 键盘扩展的入口。
///
/// 启动顺序：loadView 只建轻量视图并画出首帧 → viewWillAppear 读设置、按输入框类型定模式；
/// 引擎已存在时，词库换了（App 刚下完完整词库）就丢掉旧引擎，否则重新读入被别的进程改过的个人词库 →
/// viewDidAppear 之后的下一拍才创建引擎、接 AI（Apple 模型预热或本地模型加载）。
/// 加载慢的键盘会被宿主杀掉，所以 viewDidLoad 里不做任何重活。
final class KeyboardViewController: UIInputViewController {
    private let input = InputController(makeEngine: { EngineFactory.makeEngine(source: $0) },
                                        currentLexicon: { EngineFactory.lexiconSource() })
    /// 键盘写宿主输入框的默认通道。编辑常用语时会临时换成 EditingBufferOutput，结束后换回来。
    private lazy var proxyOutput: ProxyTextOutput = {
        let output = ProxyTextOutput(controller: self)
        // 键盘自己写文档就是一次主动操作：组字全选态到此结束，不再把它当宿主丢弃去恢复。
        output.onWrite = { [weak self] in self?.remarkedSelectionText = nil }
        return output
    }()
    /// 浮动提示条：划动动作被挡下时（没开完全访问、没选中文字、剪贴板是空的）用它说话。
    private var noticeLabel: UILabel?
    private var noticeHideWork: DispatchWorkItem?
    /// 「全选」在宿主给不出选区时记下的全文。紧接的复制、剪切拿它顶替选区，用前先比对当前正文是否还是这一份。
    private var fullSelectionBuffer: String?
    /// 组字重绘（全选第三档）成功后记下的全文，宿主丢弃 marked text 时据此写回。
    private var remarkedSelectionText: String?

    /// 常用语编辑草稿状态
    private var phraseEditing: EditingBufferOutput?
    private var phraseDraftID = UUID()
    private var phraseDraftText = ""
    private var phraseDraftAlias = ""
    private var phraseField: PhraseEditorBar.Field = .text

    /// 添加词条录入草稿状态
    private var userWordEditing: EditingBufferOutput?
    private var wordDraftCode = ""
    private var wordDraftWord = ""
    private var wordField: UserWordEditorBar.Field = .code
    /// 大小写档位；nil 表示逐字改过（自定义，无档位选中）
    private var wordCaseMode: UserWordDraft.CaseMode?
    private var wordMessage: String?
    /// 这次录入是否从快捷设置磁贴进来（结束后回快捷设置）
    private var wordEditingFromSettings = false

    /// AI 控制器与暂存快照均按需懒创建：控制器 `init` / `loadView` / 冷启动 `viewWillAppear` 阶段不触碰
    /// `LocalModelCoordinator.shared`、`AppleChoiceModel`、`AppGroup`（`containermanagerd` XPC）或磁盘路径
    private var aiStorage: AIController?
    private var ai: AIController {
        if let existing = aiStorage { return existing }
        let created = AIController()
        created.onStatusChange = { [weak self] status in
            guard let self else { return }
            let loadedNow = created.localLoader.state == .loaded
            let localJustLoaded = loadedNow && !self.localModelWasLoaded
            self.localModelWasLoaded = loadedNow
            self.aiStatus = status
            self.aiNotice = created.topBarNotice ?? ""
            if localJustLoaded, self.input.isComposing {
                self.input.requestAIRefresh()
            }
            self.render()
        }
        aiStorage = created
        return created
    }

    private var voiceStorage: VoiceInputController?
    private var showsMemoryUsage: Bool { settings.showsMemoryUsage }
    private var settingsWatcher: SettingsWatcher?
    /// 内存读数每秒都在变，单独挂一个定时器只刷空格右下角那个角标（不整盘重配键面）
    private var memoryTicker: Timer?
    /// 剪贴板历史存在键盘自己的容器里
    private let clipboardStore = ClipboardStore()
    /// WebDAV 同步配置与运行状态（只在同步页面打开时使用）
    private var syncConfig = SyncConfig()
    private var syncBusy = false
    /// 自动同步：键盘显示期间每 5 秒检查一次，数据变化防抖 5 秒，或每 5 分钟定期同步
    private var autoSyncTimer: Timer?
    private var autoSyncDirtyAt: Date?
    private var autoSyncNextAllowedAt: Date?
    private var autoSyncFailureCount = 0
    private var autoSyncInFlight = false
    /// 正在应用同步结果时不要把自己刚写回的数据又标记成待同步
    private var isApplyingSyncOutcome = false
    private lazy var voicePolisher: VoicePolishing = FallbackVoicePolisher(
        apple: AppleVoicePolisher(),
        local: LocalLLMVoicePolisher(preferredModelID: { [weak self] in
            self?.settings.localModelID
        })
    )
    private var voice: VoiceInputController {
        if let existing = voiceStorage { return existing }
        let created = VoiceInputController(
            makeSession: { delegate in
                AuxBridgeLoader.shared()?.makeVoiceSession(delegate: delegate)
            },
            availableMemory: { Int(os_proc_available_memory()) },
            evictHeavyModels: { [weak self] in
                if let ai = self?.aiStorage {
                    ai.yieldForTemporaryTask()
                } else {
                    LocalModelCoordinator.shared.yieldAllForTemporaryTask()
                }
            },
            vocabulary: { [weak self] in
                guard let self else { return [] }
                return self.voiceTerms
            },
            correct: { [weak self] (text: String) -> String in
                guard let self else { return text }
                let engine = self.input.ensureEngine()
                let corrected = engine.correctVoiceTranscript(text)
                return self.voiceMatcher.match(text, corrected: corrected)
            },
            polisher: voicePolisher,
            polishEnabled: { [weak self] in
                self?.settings.voicePolish ?? false
            },
            asrMode: { [weak self] in
                self?.settings.voiceASRMode ?? .apple
            }
        )
        created.voiceSettings = { [weak self] in self?.settings ?? IMESettings() }
        created.onChange = { [weak self] in
            guard let self else { return }
            self.render()
            if self.voiceStorage?.isActive == false && self.isVisible {
                self.aiStorage?.restoreLocalModelIfYielded()
            }
        }
        created.onLevel = { [weak self] (level: Float) in self?.rootView.voicePanelIfLoaded?.setLevel(level) }
        created.onPreview = { [weak self] (text: String) in self?.previewVoice(text) }
        created.onDiscardPreview = { [weak self] in self?.endVoicePreview(commit: false) }
        created.onCommit = { [weak self] (text: String) in
            guard let self else { return }
            if self.markedVoiceDocument != nil {
                self.previewVoice(text)
                self.endVoicePreview(commit: true)
            } else if !self.voicePreviewInterrupted {
                self.input.commitVoiceTranscript(text)
            }
            if self.isVisible {
                self.aiStorage?.restoreLocalModelIfYielded()
            }
        }
        created.onNotice = { [weak self] (note: String) in
            self?.showTemporaryVoiceNotice(note)
        }
        voiceStorage = created
        return created
    }

    private var voiceTerms: [String] = []
    private var voiceMatcher = VoiceLexiconMatcher()
    private var markedVoiceDocument: UUID?
    private var markedVoiceText = ""
    private var voicePreviewInterrupted = false

    private func beginVoiceInput() {
        endVoicePreview(commit: false)
        voicePreviewInterrupted = false
        if settings.voiceLexiconMatchEnabled {
            let phrases = PhraseStore.loadForKeyboard(overrideURL: EngineFactory.phrasesOverrideURL)
            voiceMatcher = VoiceLexiconMatcher(phrases: phrases)
            let engine = input.ensureEngine()
            _ = engine.reloadUserDictionaryIfChanged()
            voiceTerms = VoiceTerms.vocabulary(personal: engine.voiceVocabulary(limit: 100), phrases: phrases)
        } else {
            voiceTerms = []
        }
        voice.begin(hasFullAccess: effectiveHasFullAccess)
    }

    /// Use the host's marked range, not repeated deleteBackward calls. Revisions
    /// can shrink, replace or extend the hypothesis, including multi-unit characters.
    private func previewVoice(_ text: String) {
        guard !voicePreviewInterrupted else { return }
        guard let id = currentDocumentID, id == documentID, !input.isComposing,
              textDocumentProxy.selectedText?.isEmpty != false else {
            // Before any preview, fall back to ordinary final-only insertion when
            // a host cannot provide a stable identifier. Never replace a selection.
            if markedVoiceDocument == nil && textDocumentProxy.selectedText?.isEmpty != false && currentDocumentID == documentID { return }
            endVoicePreview(commit: true)
            voicePreviewInterrupted = true
            return
        }
        if let previous = markedVoiceDocument, previous != id {
            endVoicePreview(commit: false)
            voicePreviewInterrupted = true
            return
        }
        guard text != markedVoiceText else { return }
        if text.isEmpty {
            endVoicePreview(commit: false)
            return
        }
        markedVoiceDocument = id
        markedVoiceText = text
        textDocumentProxy.setMarkedText(text, selectedRange: NSRange(location: text.utf16.count, length: 0))
    }

    private func endVoicePreview(commit: Bool) {
        guard let id = markedVoiceDocument else { return }
        markedVoiceDocument = nil
        markedVoiceText = ""
        guard currentDocumentID == id else { return }
        if !commit && textDocumentProxy.selectedText?.isEmpty != false {
            textDocumentProxy.setMarkedText("", selectedRange: NSRange(location: 0, length: 0))
        }
        textDocumentProxy.unmarkText()
        input.hostTextDidChange()
    }

    private var voiceNotice: String?
    private var voiceNoticeClearTask: Task<Void, Never>?

    private func showTemporaryVoiceNotice(_ note: String) {
        voiceNotice = note
        voiceNoticeClearTask?.cancel()
        voiceNoticeClearTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(3.5))
            guard let self, !Task.isCancelled else { return }
            self.voiceNotice = nil
            self.render()
        }
        render()
    }

    /// 状态行文字显示 2 秒后自动收起（不再常驻显示中文/英文）。
    private func showTransientStatus(_ text: String) {
        statusTextVisible = true
        lastShownStatus = text
        statusNoticeHideWork?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self, self.lastShownStatus == text else { return }
            self.statusTextVisible = false
            self.render()
        }
        statusNoticeHideWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.0, execute: work)
    }

    /// 立即收起状态行文字（从语音 / 添加词条 / 触控板等临时态回到常态时用，避免补弹模式名）。
    private func hideTransientStatus() {
        statusNoticeHideWork?.cancel()
        statusNoticeHideWork = nil
        statusTextVisible = false
        lastShownStatus = nil
    }

    private let pendingCompositions = PendingCompositionStore(fileURL: EngineFactory.pendingCompositionsURL)
    private var lifecycleObservers: [NSObjectProtocol] = []
    /// 宿主曾失活或收起过：下一次重连即使用新 documentIdentifier 也允许回退恢复原输入框的组合
    private var hostInterrupted = false
    private var rootView: KeyboardRootView!
    private var feedback: KeyFeedback!

    private var page: KeyboardPage = .letters
    private var symbolCategory: SymbolCategory = .common
    private var isSymbolPanelLocked = false
    private var shift = ShiftState()
    private var traits = FieldTraits()
    private var settings = IMESettings()
    private var hasLoadedSettings = false
    private var documentID: UUID?
    private var aiStatus = ""
    /// 顶栏只显示需要注意的 AI 状态；正常加载完成留空，模型名和内存都看空格键
    private var aiNotice = ""
    /// 状态行文字只在状态变化时显示 2 秒就自动收起（不再常驻显示「中文 / 英文」）。
    /// 内容没变时不重置计时，避免打字反复 render 把它一直挂住。
    private var statusTextVisible = false
    private var lastStatusText: String?
    private var lastStatusWasOverride = false
    private var lastShownStatus: String?
    private var statusNoticeHideWork: DispatchWorkItem?
    private var panelNotice: String?
    /// 滑动 / 扇形菜单里的「清空记忆」二次确认时间戳（快捷设置面板自己另有一套）
    private var clearMemoryActionArmedAt: CFTimeInterval = 0
    /// 键盘当前是否处在显示周期内（viewDidAppear 到 viewWillDisappear 之间）
    private var isVisible = false
    private var didRegisterWithCoordinator = false
    /// `viewWillAppear` 到 `viewDidAppear` 异步收尾完成期间置为 true，避免同步到达的 `NSExtensionHostDidBecomeActive` 重复加载设置与引擎
    private var appearSetupPending = false
    /// 键盘在可见状态下经历过宿主失活（下拉控制中心 / 切后台但未走 viewWillDisappear）：
    /// 只有这种真正从失活切回的场景才需要由 `hostDidBecomeActive` 补做设置与模型恢复，正常呼出末尾迟到的通知不重复执行
    private var resignedWhileVisible = false
    /// 本轮输入是否进入过组合态：只在组合结束瞬间按需清理暂存快照，空闲态每次 `render()` 不再做磁盘 `stat`
    private var hadActiveComposition = false
    /// 星语竖条备选栏的展开来源（每次输入重绘都收起）：点词块 / 点编码音节
    private enum NovaVerticalStripMode: Equatable {
        case block(Int)
        case syllable(Int)
    }
    private var novaStripMode: NovaVerticalStripMode?
    /// 点编码进入单字编辑时保存的整句词块快照：引擎切到该音节的局部候选后，
    /// 候选栏仍继续画整句词块（目标单字黄色高亮），不画局部候选表，避免和竖条备选栏重复。
    private struct NovaSyllableSentenceSnapshot {
        let syllableIndex: Int
        let inputKey: String
        let blocks: [IMECandidateBlock]
    }
    private var novaSyllableSnapshot: NovaSyllableSentenceSnapshot?
    /// 短词备选自动展开：点备选要一次上屏；手动点词块展开仍保持「替换后继续组句」
    private var novaShortAlternativesAutoOpened = false
    /// 点音节改字时，展示下标 → pager 候选下标的 1:1 映射
    private var novaLocalCandidateIndices: [Int] = []
    /// 编码行与候选栏共用栅格、滚动联动，只绑一次
    private var novaScrollSyncBound = false
    /// 本地模型上一次状态回调时是否已加载：只在「刚加载好」那一下请求按 AI 重排
    private var localModelWasLoaded = false
    /// 快捷设置面板打开的时刻。刚打开的一小段时间内忽略面板上的点按：
    /// 面板盖住了字母键，快速打字时紧跟着的几下不能误改 AI 模式或开关
    private var settingsOpenedAt: CFTimeInterval = 0
    private var settingsOpenGeneration: UInt64 = 0
    private static let panelTouchLockout: CFTimeInterval = 0.4

    private var panelAcceptsTouches: Bool {
        CACurrentMediaTime() - settingsOpenedAt >= Self.panelTouchLockout
    }

    private var effectiveHasFullAccess: Bool {
        #if DEBUG
        if let marker = AppGroup.debugSimulateFullAccessURL,
           FileManager.default.fileExists(atPath: marker.path) {
            return true
        }
        #endif
        return hasFullAccess
    }

    #if DEBUG && targetEnvironment(simulator)
    private var simulatedUnfolded = false
    #endif

    private var isUnfoldedDisplay: Bool {
        #if DEBUG && targetEnvironment(simulator)
        if simulatedUnfolded {
            return true
        }
        #endif
        return KeyboardPosture.isUnfolded(
            horizontalIsRegular: traitCollection.horizontalSizeClass == .regular,
            verticalIsCompact: traitCollection.verticalSizeClass == .compact,
            width: viewIfLoaded?.bounds.width ?? 0
        )
    }

    private var pendingDeferredRestore: (docID: UUID, excluded: UUID?)?
    /// 本次 viewWillAppear 的时刻（诊断记录里算呼出各阶段的耗时）
    private var appearStartedAt: TimeInterval = 0

    private enum RestorePolicy {
        /// 冷启动首帧前：零磁盘 I/O、零宿主 XPC，留到 viewDidAppear 首帧之后恢复
        case deferAll
        /// 热呼出 viewWillAppear 首帧前：同一 documentID 精确命中时立即恢复（零宿主 XPC）；
        /// 需要跨进程读 documentContextBeforeInput 的回退匹配留到紧随其后的 viewDidAppear 恢复
        case exactOnlyDeferFallback
        /// 键盘已在屏幕上切换输入框（textDidChange / hostDidBecomeActive）：立即完整匹配恢复
        case immediate
    }

    deinit {
        KeyboardTrace.event("controller.deinit")
        autoSyncTimer?.invalidate()
        autoSyncTimer = nil
        if didRegisterWithCoordinator {
            LocalModelCoordinator.shared.controllerDidDisappear(ObjectIdentifier(self))
        }
        for observer in lifecycleObservers {
            NotificationCenter.default.removeObserver(observer)
        }
        EngineFactory.disposeAsync(input.takeEngineForAsyncDispose())
    }

    // MARK: - 生命周期

    override func loadView() {
        let start = KeyboardTrace.now
        KeyboardTrace.controllerCreated(phase: "loadView")
        let root = KeyboardRootView()
        rootView = root
        view = root
        KeyboardTrace.event("controller.loadViewDone", "\(KeyboardTrace.ms(since: start))ms")
    }

    override func viewDidLoad() {
        let start = KeyboardTrace.now
        super.viewDidLoad()
        feedback = KeyFeedback(view: rootView)
        settingsWatcher = SettingsWatcher { [weak self] in
            guard let self, self.isVisible, !self.appearSetupPending else { return }
            let latest = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
            guard latest != self.settings else { return }
            let old = self.settings
            self.reloadSettings()
            if old.aiMode != latest.aiMode || old.novaTreeCap != latest.novaTreeCap ||
                old.novaModelID != latest.novaModelID || old.novaRestartID != latest.novaRestartID ||
                old.localModelID != latest.localModelID { self.ensureEngineAndAI() }
            self.syncMemoryTicker()
            self.render()
        }
        rootView.keyboard.delegate = self
        rootView.keyboard.globeButton.addTarget(
            self,
            action: #selector(handleInputModeList(from:with:)),
            for: .allTouchEvents
        )
        rootView.onCreateBar = { [weak self] bar in
            bar.delegate = self
        }
        rootView.onCreateStrip = { [weak self] strip in
            strip.delegate = self
        }
        rootView.onCreateGrid = { [weak self] grid in
            grid.delegate = self
        }
        rootView.onCreateSymbolPanel = { [weak self] panel in
            panel.delegate = self
        }
        rootView.onCreateClipboardPanel = { [weak self] panel in
            panel.delegate = self
        }
        rootView.onCreatePhrasePanel = { [weak self] panel in
            panel.delegate = self
        }
        rootView.onCreateUserWordPanel = { [weak self] panel in
            panel.delegate = self
        }
        rootView.onCreateUserWordEditor = { [weak self] editor in
            guard let self else { return }
            editor.onCancel = { [weak self] in self?.cancelUserWordEditing() }
            editor.onSave = { [weak self] in self?.saveUserWordEditing() }
            editor.onSelectField = { [weak self] field in self?.switchUserWordField(to: field) }
            editor.onSelectCaseMode = { [weak self] mode in self?.applyUserWordCaseMode(mode) }
            editor.onToggleLetterCase = { [weak self] index in self?.toggleUserWordLetterCase(at: index) }
            editor.onTouchDown = { [weak self] in self?.feedback.keyDown() }
        }
        rootView.onCreatePhraseEditor = { [weak self] editor in
            guard let self else { return }
            editor.onCancel = { [weak self] in self?.cancelPhraseEditing() }
            editor.onSave = { [weak self] in self?.savePhraseEditing() }
            editor.onSelectField = { [weak self] field in self?.switchPhraseField(to: field) }
            editor.onTouchDown = { [weak self] in self?.feedback.keyDown() }
        }
        rootView.onCreateSettingsPanel = { [weak self] panel in
            guard let self else { return }
            panel.delegate = self
            panel.installLinkHosts(in: self)
        }
        rootView.onCreateLetterSwipeConfig = { [weak self] panel in
            guard let self else { return }
            panel.delegate = self
        }
        rootView.onCreateSyncConfig = { [weak self] panel in
            guard let self else { return }
            panel.delegate = self
            panel.onEditAction = { [weak self] action in
                self?.handleSyncEditAction(action)
            }
        }
        rootView.onCreateVoicePanel = { [weak self] panel in
            guard let self else { return }
            panel.installLinkHost(in: self)
            panel.onFinish = { [weak self] in
                guard let self else { return }
                self.feedback.keyDown()
                self.voiceStorage?.finish()
            }
            panel.onCancel = { [weak self] in
                guard let self else { return }
                self.feedback.keyDown()
                self.voiceStorage?.cancel()
            }
            panel.onTogglePause = { [weak self] in
                guard let self else { return }
                self.feedback.keyDown()
                self.voiceStorage?.togglePause()
            }
            panel.onRetry = { [weak self] in
                guard let self else { return }
                self.feedback.keyDown()
                self.voiceNotice = nil
                self.voiceNoticeClearTask?.cancel()
                self.beginVoiceInput()
                self.render()
            }
        }
        rootView.onCreateT9CandidatePanel = { [weak self] panel in
            panel.delegate = self
        }
        rootView.toolbar.onToggleSettings = { [weak self] in
            guard let self else { return }
            self.ensureSettingsLoaded()
            self.feedback.keyDown()
            self.voiceStorage?.cancel()
            self.setSettingsExpanded(!self.rootView.isSettingsExpanded)
            self.render()
        }
        rootView.toolbar.onToggleClipboard = { [weak self] in
            guard let self else { return }
            self.ensureSettingsLoaded()
            self.feedback.keyDown()
            self.toggleToolPanel(.clipboard)
        }
        rootView.toolbar.onTogglePhrase = { [weak self] in
            guard let self else { return }
            self.ensureSettingsLoaded()
            self.feedback.keyDown()
            self.toggleToolPanel(.phrase)
        }
        rootView.toolbar.onToggleVoice = { [weak self] in
            guard let self else { return }
            self.ensureSettingsLoaded()
            self.feedback.keyDown()
            if self.voiceStorage?.isActive == true {
                self.voiceStorage?.finish()
            } else {
                self.setSettingsExpanded(false)
                self.voiceNotice = nil
                self.voiceNoticeClearTask?.cancel()
                self.beginVoiceInput()
            }
            self.render()
        }
        rootView.toolbar.onToggleSplit = { [weak self] in
            guard let self else { return }
            self.ensureSettingsLoaded()
            self.feedback.keyDown()
            self.settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
            // 展开内屏切折叠屏专用开关；直板机横屏切横屏专用开关（竖屏时工具栏不显示这颗键）
            if self.input.isT9ModeActive {
                self.settings.nineKeyRightHanded.toggle()
            } else if self.isUnfoldedDisplay {
                self.settings.splitUnfoldedKeyboard.toggle()
            } else {
                self.settings.splitLandscapeKeyboard.toggle()
            }
            self.settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
            self.input.apply(self.settings)
            self.render()
        }
        rootView.toolbar.onDismiss = { [weak self] in self?.dismissKeyboard() }
        rootView.toolbar.onSelectIdlePrediction = { [weak self] word in
            guard let self else { return }
            self.ensureSettingsLoaded()
            self.feedback.keyDown()
            self.input.commitIdlePrediction(word)
        }

        registerForTraitChanges([UITraitHorizontalSizeClass.self, UITraitVerticalSizeClass.self]) { (self: Self, _) in
            guard self.isViewLoaded else { return }
            let landscape = self.traitCollection.verticalSizeClass == .compact
            let unfolded = self.isUnfoldedDisplay
            if unfolded && !self.hasLoadedSettings {
                self.ensureSettingsLoaded()
            }
            self.rootView.landscape = landscape
            self.rootView.unfolded = unfolded
            self.rootView.updateHeight(landscape: landscape, unfolded: unfolded, width: self.view.bounds.width)
            self.render()
        }

        input.output = proxyOutput
        input.allowsCloud = { [weak self] in self?.hasFullAccess == true }
        input.onChange = { [weak self] in self?.render() }
        input.onEngineCreated = { [weak self] engine in self?.ai.attach(engine) }
        input.onEngineDropped = { [weak self] in self?.aiStorage?.detachEngine() }
        let center = NotificationCenter.default
        lifecycleObservers = [
            center.addObserver(forName: .NSExtensionHostWillResignActive, object: nil, queue: .main) { [weak self] note in
                let sender = note.object as AnyObject?
                MainActor.assumeIsolated {
                    guard let self, self.matchesExtensionContext(sender: sender) else { return }
                    KeyboardTrace.event("host.willResignActive", "visible=\(self.isVisible)")
                    if self.isVisible {
                        self.resignedWhileVisible = true
                    }
                    self.hostInterrupted = true
                    // 首次请求麦克风权限弹出系统授权框时也会触发 willResignActive：
                    // 保留 .preparing 阶段等待用户授权返回；已处于收音/识别/整理态时立即中止
                    if let vc = self.voiceStorage, vc.isActive, vc.phase != .preparing {
                        vc.cancel()
                    }
                    self.saveCurrentComposition()
                    if self.rootView.isSettingsExpanded {
                        self.setSettingsExpanded(false)
                        self.render()
                    }
                    if self.didRegisterWithCoordinator {
                        LocalModelCoordinator.shared.controllerDidDisappear(ObjectIdentifier(self))
                    }
                }
            },
            center.addObserver(forName: .NSExtensionHostDidBecomeActive, object: nil, queue: .main) { [weak self] note in
                let sender = note.object as AnyObject?
                MainActor.assumeIsolated {
                    guard let self, self.matchesExtensionContext(sender: sender) else { return }
                    KeyboardTrace.event("host.didBecomeActive",
                                        "visible=\(self.isVisible) resigned=\(self.resignedWhileVisible) pending=\(self.appearSetupPending)")
                    self.hostDidBecomeActive()
                }
            }
        ]

        // 键盘高度由根视图里的内容约束决定；真正的首次键位构建推迟到 viewWillAppear 拿到宿主 traits 与地球键需求后一次完成
        rootView.updateHeight(landscape: false, unfolded: false, width: view.bounds.width)
        KeyboardTrace.event("controller.viewDidLoadDone", "\(KeyboardTrace.ms(since: start))ms")
    }

    /// 同一键盘扩展进程会同时驻留多个宿主应用的控制器，只响应属于自己宿主会话（extensionContext）的通知
    private func matchesExtensionContext(sender: AnyObject?) -> Bool {
        if let expected = extensionContext, let sender {
            return sender === expected
        }
        return true
    }

    private var lexiconGeneration = 0

    private func refreshSystemReplacements() {
        lexiconGeneration &+= 1
        let generation = lexiconGeneration
        guard settings.systemTextReplacementEnabled else {
            input.setSystemReplacements([])
            return
        }
        requestSupplementaryLexicon { [weak self] lexicon in
            var seen = Set<SystemReplacement>()
            let entries = lexicon.entries.compactMap { entry -> SystemReplacement? in
                guard let value = SystemReplacement(entry.userInput, entry.documentText),
                      seen.insert(value).inserted else { return nil }
                return value
            }
            Task { @MainActor [weak self] in
                guard let self, self.lexiconGeneration == generation,
                      self.settings.systemTextReplacementEnabled else { return }
                self.input.setSystemReplacements(entries)
                if self.hasFullAccess { try? SystemReplacement.cache(entries) }
            }
        }
    }

    private func reloadSettings() {
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        #if DEBUG && targetEnvironment(simulator)
        if let marker = AppGroup.debugSimulateUnfoldedURL {
            simulatedUnfolded = FileManager.default.fileExists(atPath: marker.path)
        } else {
            simulatedUnfolded = false
        }
        #endif
        hasLoadedSettings = true
        input.apply(settings)
        refreshSystemReplacements()
        feedback.configure(settings: settings, hasFullAccess: hasFullAccess)
        // 字号设置随设置一起生效：冷启动首帧就按已保存的字号算好顶部条与键盘高度
        if isViewLoaded {
            rootView.setFontSizes(candidate: settings.candidateFontSize,
                                  encoding: settings.syllableFontSize)
            rootView.setShowsCandidateProbability(settings.showCandidateProbability)
        }
    }

    private func ensureSettingsLoaded() {
        if !hasLoadedSettings {
            reloadSettings()
        }
    }

    private func hostDidBecomeActive() {
        guard isViewLoaded else { return }
        if currentDocumentID != nil { syncKeyboardAppearance() }
        if currentDocumentID != nil, currentDocumentID != documentID {
            syncField(policy: appearSetupPending ? .deferAll : (isVisible ? .immediate : .deferAll))
        } else {
            // 下拉控制中心等回到同一个输入框：这次中断已经结束，之后从 A 直接点到 B 时仍要排除 A
            hostInterrupted = false
        }
        // 只有「键盘原本可见、经历过 willResignActive 且未重走 viewWillAppear」时才在这里补做设置与模型恢复；
        // 正常呼出滑入动画尾声迟到的 DidBecomeActive 不重复读盘或重置冷加载倒计时
        guard isVisible, !appearSetupPending, resignedWhileVisible else { return }
        resignedWhileVisible = false
        didRegisterWithCoordinator = true
        LocalModelCoordinator.shared.controllerWillAppear(ObjectIdentifier(self))
        reloadSettings()
        if !input.isComposing {
            input.keyboardWillAppear()
        }
        ensureEngineAndAI(deferColdLocalLoad: true)
        render()
    }

    private func ensureEngineAndAI(deferColdLocalLoad: Bool = false) {
        ai.apply(settings, deferColdLocalLoad: deferColdLocalLoad)
        input.ensureEngine()
        if settings.aiMode != .off, input.isComposing {
            input.requestAIRefresh()
        }
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        appearStartedAt = KeyboardTrace.now
        appearSetupPending = true
        resignedWhileVisible = false
        let isWarm = input.engine != nil
        KeyboardTrace.event("appear.will",
                            "engine=\(isWarm ? "warm" : "cold") sinceSpawn=\(KeyboardTrace.sinceProcessSpawnMs)ms")
        #if DEBUG && targetEnvironment(simulator)
        if let marker = AppGroup.debugSimulateUnfoldedURL {
            simulatedUnfolded = FileManager.default.fileExists(atPath: marker.path)
        }
        #endif
        let landscape = traitCollection.verticalSizeClass == .compact
        let unfolded = isUnfoldedDisplay
        if unfolded && !isWarm {
            // 展开内屏首帧需按用户偏好决定采用两侧分离还是整排布局
            ensureSettingsLoaded()
        }
        rootView.landscape = landscape
        rootView.unfolded = unfolded
        rootView.updateHeight(landscape: landscape, unfolded: unfolded, width: view.bounds.width)
        setSettingsExpanded(false)
        if isWarm {
            // 热呼出（引擎已驻留，AppGroup 路径已缓存）：同步刷新设置与个人词库变更；
            // 暂存组合只在精确命中同一 documentID 时当场恢复（零宿主 XPC），跨输入框回退匹配留到首帧之后
            didRegisterWithCoordinator = true
            LocalModelCoordinator.shared.controllerWillAppear(ObjectIdentifier(self))
            reloadSettings()
            input.keyboardWillAppear()
            syncField(policy: .exactOnlyDeferFallback)
        } else {
            // 直板机与合盖外屏冷呼出（input.engine == nil, unfolded == false）：
            // 首帧前零 containermanagerd AppGroup XPC、零磁盘 stat / read、零引擎创建、零宿主 XPC，且只做单次键位构建
            syncField(policy: .deferAll)
        }
        KeyboardTrace.event("appear.willDone",
                            "\(KeyboardTrace.ms(since: appearStartedAt))ms sinceSpawn=\(KeyboardTrace.sinceProcessSpawnMs)ms")
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        syncKeyboardAppearance()
        isVisible = true
        syncMemoryTicker()
        startAutoSyncTimer()
        didRegisterWithCoordinator = true
        KeyboardTrace.event("appear.did",
                            "+\(KeyboardTrace.ms(since: appearStartedAt))ms sinceSpawn=\(KeyboardTrace.sinceProcessSpawnMs)ms")
        LocalModelCoordinator.shared.controllerWillAppear(ObjectIdentifier(self))

        if currentDocumentID != nil, currentDocumentID != documentID {
            syncField(policy: input.engine != nil ? .exactOnlyDeferFallback : .deferAll)
        }
        // 屏幕底边的系统手势会推迟最下一行键的 touchesBegan
        view.window?.gestureRecognizers?.forEach { $0.delaysTouchesBegan = false }
        DispatchQueue.main.async { [weak self] in
            guard let self, self.isVisible else { return }
            self.appearSetupPending = false
            let settingsStart = KeyboardTrace.now
            self.ensureSettingsLoaded()
            let postureChanged = self.rootView.unfolded != self.isUnfoldedDisplay
            if postureChanged {
                self.rootView.unfolded = self.isUnfoldedDisplay
            }
            let settingsMs = KeyboardTrace.ms(since: settingsStart)
            if !self.input.isComposing {
                self.input.keyboardWillAppear()
            }
            self.restoreDeferredPendingCompositionIfNeeded()
            let engineStart = KeyboardTrace.now
            self.ensureEngineAndAI(deferColdLocalLoad: true)
            let engineMs = KeyboardTrace.ms(since: engineStart)
            if postureChanged
                || self.rootView.keyboard.config.nineKey != self.input.isT9ModeActive
                || self.rootView.unfoldedNineKey
                || self.settings.portraitIdleNextWordBar {
                self.render()
            }
            if self.pendingCompositions.mayHaveEntries {
                self.pendingCompositions.purgeExpired()
            }
            let loaderState = self.aiStorage?.localLoader.state ?? .idle
            KeyboardTrace.event(
                "appear.ready",
                "+\(KeyboardTrace.ms(since: self.appearStartedAt))ms settings=\(settingsMs)ms engine=\(engineMs)ms ai=\(self.settings.aiMode.rawValue) model=\(loaderState)"
            )
        }
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        input.cancelCloud()
        let shown = "shownFor=\(KeyboardTrace.ms(since: appearStartedAt))ms"
        let report = input.takeLatencyReport()
        if let latency = report.summary {
            KeyboardTrace.event("disappear.will", "\(shown) \(latency)")
        } else {
            KeyboardTrace.event("disappear.will", shown)
        }
        if report.stats.hasActivity {
            KeyboardTrace.saveDiagnostics(
                report.stats.makeSnapshot(
                    lexiconKind: diagnosticsLexiconLabel,
                    aiRoute: diagnosticsAIRouteLabel
                )
            )
        }
        isVisible = false
        appearSetupPending = false
        resignedWhileVisible = false
        hostInterrupted = true
        // 状态行的 2 秒提示：撤掉定时器并复位，下次呼出键盘时提示能重新显示一轮
        statusNoticeHideWork?.cancel()
        statusNoticeHideWork = nil
        statusTextVisible = false
        lastShownStatus = nil
        lastStatusText = nil
        lastStatusWasOverride = false
        memoryTicker?.invalidate()
        memoryTicker = nil
        stopAutoSyncTimer()
        voiceStorage?.cancel()
        rootView.keyboard.cancelActiveTouches()
        saveCurrentComposition()
        pendingDeferredRestore = nil
        documentID = nil
        hadActiveComposition = false
        input.resetComposition()
        aiStorage?.keyboardWillHide()
        if didRegisterWithCoordinator {
            LocalModelCoordinator.shared.controllerDidDisappear(ObjectIdentifier(self))
        }
        page = traits.startPage
        isSymbolPanelLocked = false
        setGridExpanded(false)
        setSettingsExpanded(false)
    }

    override func viewWillLayoutSubviews() {
        let landscape = traitCollection.verticalSizeClass == .compact
        let unfolded = isUnfoldedDisplay
        if unfolded && !hasLoadedSettings {
            ensureSettingsLoaded()
        }
        let nineKey = input.isT9ModeActive
        let unfoldedNineKey = unfolded && !landscape && nineKey
        // 横屏也支持分离键盘（Nova 行为）：展开内屏跟随 splitUnfoldedKeyboard，直板机横屏跟随 splitLandscapeKeyboard
        let split = !nineKey && settings.splitKeyboardActive(unfolded: unfolded, landscape: landscape)
        rootView.landscape = landscape
        rootView.unfolded = unfolded
        rootView.updateHeight(landscape: landscape, unfolded: unfolded, width: view.bounds.width)
        if !rootView.keyboard.isConfigured
            || rootView.keyboard.config.showsGlobe != needsInputModeSwitchKey
            || rootView.keyboard.config.landscape != landscape
            || rootView.keyboard.config.split != split
            || rootView.keyboard.config.nineKey != nineKey
            || rootView.unfoldedNineKey != unfoldedNineKey {
            render()
        }
        super.viewWillLayoutSubviews()
    }

    override func didReceiveMemoryWarning() {
        super.didReceiveMemoryWarning()
        if let ai = aiStorage {
            ai.didReceiveMemoryWarning()
        } else {
            LocalModelCoordinator.shared.handleUIKitMemoryWarning()
        }
        if voiceStorage?.isActive != true {
            voiceStorage?.releaseSession()
        }
        if isViewLoaded {
            rootView.releaseHiddenPanels()
        }
    }

    // MARK: - 输入框

    override func textDidChange(_ textInput: UITextInput?) {
        super.textDidChange(textInput)
        guard isViewLoaded else { return }
        guard let newID = currentDocumentID else {
            // 宿主切后台、截图或输入框收起瞬间 documentIdentifier 可能短暂为 nil：先保存快照，不清空屏幕上的未完成输入
            // 此时不恢复组字：换输入框后把旧框全文写进新框是错的，只把标志作废
            remarkedSelectionText = nil
            hostInterrupted = true
            saveCurrentComposition()
            return
        }
        if newID != documentID || currentTraits() != traits {
            // 换了输入框：组字全选态作废，避免把旧框内容恢复到新框
            remarkedSelectionText = nil
            // 换了输入框（或同一输入框在消失后重新获得焦点）：首帧前或异步收尾未完时不抢做磁盘/XPC
            let policy: RestorePolicy = (!isVisible || appearSetupPending) ? .deferAll : .immediate
            syncField(policy: policy)
        } else {
            syncKeyboardAppearance()
            // 同一个输入框：组字全选后宿主若丢弃了 marked text，正文会被清空，这里把全文写回。
            // 键盘自己写文档会先清标志，故标志还在就说明变化来自宿主，不会误伤用户主动输入/删除。
            restoreRemarkedSelectionIfDiscarded()
            hostInterrupted = false
            input.hostTextDidChange()
            render()
        }
    }

    /// 当前输入框的标识。头文件里写的是非可选的 UUID，但输入框正在消失时系统会给 nil，
    /// 直接读 textDocumentProxy.documentIdentifier 会在桥接成 UUID 时崩溃（2026-11-12 在模拟器里遇到：
    /// 点「收起键盘」后再点输入框，textDidChange 里读到 nil）。所以按 Objective-C 的方式读出可选值
    private var currentDocumentID: UUID? {
        let getter = #selector(getter: UITextDocumentProxy.documentIdentifier)
        guard let proxy = textDocumentProxy as? NSObject, proxy.responds(to: getter) else { return nil }
        return proxy.perform(getter)?.takeUnretainedValue() as? UUID
    }

    private func currentTraits() -> FieldTraits {
        let proxy = textDocumentProxy
        return FieldTraits(keyboardType: proxy.keyboardType ?? .default,
                           returnKeyType: proxy.returnKeyType ?? .default)
    }

    private func saveCurrentComposition() {
        guard let docID = documentID else { return }
        let currentIsT9 = settings.keyboardLayout == .nineKey
        if let snapshot = input.compositionSnapshot() {
            pendingCompositions.save(
                snapshot,
                for: docID,
                traits: traits,
                isT9: currentIsT9,
                contextBefore: input.context.text
            )
        } else if pendingDeferredRestore?.docID != docID {
            pendingCompositions.remove(for: docID, matchingIsT9: currentIsT9)
        }
    }

    private func restoreDeferredPendingCompositionIfNeeded() {
        guard let pending = pendingDeferredRestore else { return }
        pendingDeferredRestore = nil
        guard documentID == pending.docID,
              !input.isComposing,
              !traits.startsInEnglish,
              pendingCompositions.mayHaveEntries else { return }
        let snapshot = pendingCompositions.take(
            for: pending.docID,
            traits: traits,
            isT9: settings.keyboardLayout == .nineKey,
            contextBefore: textDocumentProxy.documentContextBeforeInput,
            excludingFallbackID: pending.excluded
        )
        if let snapshot, !snapshot.isEmpty {
            input.beginField(traits, restoring: snapshot)
        }
    }

    // 宿主可以在不改变 documentIdentifier 的情况下更新外观。临时缺失不等于明确的 default。
    private func syncKeyboardAppearance(resetMissing: Bool = false) {
        let appearance = textDocumentProxy.keyboardAppearance
        guard appearance != nil || resetMissing else { return }
        let style = KeyboardTheme.overrideStyle(for: appearance ?? .default)
        guard rootView.overrideUserInterfaceStyle != style else { return }
        rootView.overrideUserInterfaceStyle = style
        rootView.updateTraitsIfNeeded()
        rootView.keyboard.refreshColors()
        rootView.toolbar.refreshColors()
    }

    private func syncField(policy: RestorePolicy = .immediate) {
        voiceStorage?.cancel()
        pendingDeferredRestore = nil
        let previousDocID = documentID
        let wasInterrupted = hostInterrupted
        hostInterrupted = false
        saveCurrentComposition()

        let newTraits = currentTraits()
        let newID = currentDocumentID
        traits = newTraits
        // 先把 documentID 置空，避免 beginField 内部 resetComposition 触发 render 时误删即将接管的记录
        documentID = nil
        syncKeyboardAppearance(resetMissing: previousDocID != newID || previousDocID == nil)
        shift.reset()
        page = newTraits.startPage
        isSymbolPanelLocked = false
        switch newTraits.keyboardType {
        case .URL, .emailAddress:
            symbolCategory = .network
        case _ where newTraits.startsInEnglish:
            symbolCategory = .english
        default:
            symbolCategory = .common
        }
        setGridExpanded(false)
        setSettingsExpanded(false)
        let currentIsT9 = settings.keyboardLayout == .nineKey
        let snapshot: String?
        if let newID, !newTraits.startsInEnglish {
            // 同一屏幕直接从输入框 A 点到另一个同类型输入框 B 时（previousDocID 非空且未经过收起 / 失活），
            // 排除刚存下的 A，不把 A 的未完成拼音带到 B；等稍后点回 A 时再恢复
            let excluded = (!wasInterrupted && previousDocID != newID) ? previousDocID : nil
            switch policy {
            case .deferAll:
                // 冷启动首帧前：不访问磁盘（零 stat）、不访问宿主 XPC，留到 viewDidAppear 首帧之后按需检查恢复
                pendingDeferredRestore = (docID: newID, excluded: excluded)
                snapshot = nil
            case .exactOnlyDeferFallback:
                if pendingCompositions.hasExactEntry(for: newID, isT9: currentIsT9) {
                    snapshot = pendingCompositions.take(
                        for: newID,
                        traits: newTraits,
                        isT9: currentIsT9,
                        contextBefore: textDocumentProxy.documentContextBeforeInput,
                        excludingFallbackID: excluded
                    )
                } else if pendingCompositions.mayHaveEntries {
                    pendingDeferredRestore = (docID: newID, excluded: excluded)
                    snapshot = nil
                } else {
                    snapshot = nil
                }
            case .immediate:
                if pendingCompositions.mayHaveEntries {
                    snapshot = pendingCompositions.take(
                        for: newID,
                        traits: newTraits,
                        isT9: currentIsT9,
                        contextBefore: textDocumentProxy.documentContextBeforeInput,
                        excludingFallbackID: excluded
                    )
                } else {
                    snapshot = nil
                }
            }
        } else {
            snapshot = nil
        }
        input.beginField(newTraits, restoring: snapshot)
        documentID = newID
    }

    // MARK: - 刷新界面

    private func render() {
        guard isViewLoaded else { return }
        let composing = input.isComposing
        let chinese = input.isChineseMode
        let landscape = rootView.landscape
        let unfolded = rootView.unfolded
        let nineKey = input.isT9ModeActive
        let unfoldedNineKey = unfolded && !landscape && nineKey
        let split = !nineKey && settings.splitKeyboardActive(unfolded: unfolded, landscape: landscape)

        let t9RailMode: T9SideRailView.Mode
        if !nineKey {
            t9RailMode = .empty
        } else if page == .numbers {
            t9RailMode = .punctuation(T9SideRailView.numericSymbols)
        } else if composing && !unfoldedNineKey {
            let syls = input.view.effectiveT9Syllables
            t9RailMode = syls.isEmpty ? .punctuation(T9SideRailView.chinesePunctuation) : .syllables(syls)
        } else {
            t9RailMode = .punctuation(T9SideRailView.chinesePunctuation)
        }

        rootView.unfoldedNineKey = unfoldedNineKey
        rootView.nineKeyRightHanded = settings.nineKeyRightHanded
        // 组合中途由直板展开为双区九宫格时，立即同步清除旧的候选网格展开状态，防止不可见的 isGridExpanded 持续拦截异步 AI 改选
        if unfoldedNineKey && (rootView.isGridExpanded || input.isGridExpanded) {
            setGridExpanded(false)
        }

        var config = KeyboardView.Config()
        config.page = page
        config.chineseMode = chinese
        config.shift = shift.mode
        config.returnTitle = traits.returnKeyTitle(isComposing: composing)
        config.returnProminent = traits.returnKeyIsProminent && !composing
        config.showsGlobe = needsInputModeSwitchKey
        config.landscape = landscape
        config.split = split
        config.nineKey = nineKey
        config.t9SideRailMode = t9RailMode
        config.isComposing = composing
        // 空格键三个角标：右上=输入方案（英文态显示「英文」），左上=模型短名，右下=内存读数（调试开关开时才显示）
        config.schemeBadge = chinese
            ? (hasLoadedSettings ? settings.shuangpin.badgeTitle : nil)
            : "英文"
        config.modelBadge = aiStorage?.activeModelBadge
        config.memoryBadge = showsMemoryUsage ? KeyboardMemory.badgeText : nil
        config.arcFanEnabled = settings.spaceArcFanEnabled
        config.arcFanActions = settings.spaceArcFanActions
        config.arcFanBackgroundPercent = settings.spaceArcFanBackgroundPercent
        config.letterSwipeMap = settings.letterSwipeMap.isEmpty ? nil : settings.letterSwipeMap
        config.keyPreviewEnabled = settings.keyPreview
        rootView.keyboard.apply(config)

        // 候选样式由快捷设置切换：经典候选栏 / 星语整句词块行，两者同框不同时可见
        let displayStyle: IMESettings.CandidateStyle = (input.pager.hasReplacement || input.pager.hasCloudTop) ? .classic : settings.candidateStyle
        rootView.setCandidateStyle(displayStyle)
        // 候选词 / 编码字号：下发到各候选视图，并按新字号重算顶部条与键盘高度
        rootView.setFontSizes(candidate: settings.candidateFontSize,
                              encoding: settings.syllableFontSize)
        // 候选概率显示开关：控制星语词块与备选是否显示置信度百分比
        rootView.setShowsCandidateProbability(settings.showCandidateProbability)

        rootView.isComposing = composing
        if composing {
            hadActiveComposition = true
            if rootView.isSettingsExpanded {
                setSettingsExpanded(false)
            }
            let pager = input.pager
            let novaStyleEnabled = displayStyle == .nova
            // 整句星语模式下词块行承担整句展示，音节行右侧的灰色预览藏掉省空间
            rootView.strip.showsSentence = !novaStyleEnabled
            let composition = CompositionModel(view: input.view, display: settings.syllableDisplay)
            rootView.strip.show(composition, landscape: landscape, prominent: unfoldedNineKey)
            if !unfoldedNineKey {
                if novaStyleEnabled {
                    // 编码行与候选栏共用栅格、滚动联动，只绑一次
                    bindNovaScrollSyncIfNeeded()
                    // 星语整句词块行：候选 blocks 由引擎 candidateBlocks 提供，点词块展开备选浮层
                    let panel = rootView.novaBar
                    panel.delegate = self
                    let blocks = novaBlocks()
                    let alignment = NovaBlockAlignment(blocks: blocks,
                                                       syllableCount: composition.syllables.count)
                    let widths = rootView.strip.alignedChipWidths
                    if let activeSyllable = input.view.activeSyllableIndex {
                        // 点编码改单字：候选栏保持整句词块，把目标音节对应的单字单独高亮黄色；
                        // 竖条备选栏显示该音节的单字备选。仅在没有整句快照时（改拼音等其它进入
                        // 局部候选的路径）才改画局部候选表。
                        rootView.novaOverlayIfLoaded?.close()
                        if let snap = novaSyllableSnapshot,
                           snap.syllableIndex == activeSyllable,
                           snap.inputKey == novaInputKey(),
                           !snap.blocks.isEmpty {
                            let keepsSyllableStrip = novaStripMode == .syllable(activeSyllable)
                            if !keepsSyllableStrip {
                                rootView.novaVerticalStripIfLoaded?.close()
                                novaStripMode = nil
                                novaLocalCandidateIndices = []
                            }
                            novaShortAlternativesAutoOpened = false
                            let shownBlocks = novaSentenceBlocks(highlighting: activeSyllable,
                                                                 from: snap.blocks)
                            let shownAlignment = NovaBlockAlignment(
                                blocks: shownBlocks,
                                syllableCount: composition.syllables.count)
                            panel.show(shownBlocks, landscape: landscape, openedBlock: nil,
                                       alignment: shownAlignment,
                                       syllableWidths: widths,
                                       inlineAlts: [])
                            panel.highlightBlock(forSyllable: activeSyllable)
                        } else {
                            // 点音节改字：候选栏改画该音节的局部候选表，竖条备选栏也展示这份单字候选
                            // （由 compositionStrip didTapSyllable 在 tapSyllable 之后打开，避免每次 render 重开重置页码）
                            rootView.novaVerticalStripIfLoaded?.close()
                            novaStripMode = nil
                            novaSyllableSnapshot = nil
                            novaShortAlternativesAutoOpened = false
                            novaLocalCandidateIndices = Array(pager.candidates.indices)
                            panel.showLocalCandidates(pager.candidates.map(\.text), landscape: landscape)
                        }
                    } else {
                        novaStripMode = nil
                        novaSyllableSnapshot = nil
                        rootView.novaVerticalStripIfLoaded?.close()
                        novaLocalCandidateIndices = []
                        // 短词单块、至少 1 个备选：备选内联显示在首选后面（数量按词长封顶），点一下直接上屏。
                        // 不再自动弹浮层——浮层会盖住编码行，导致无法接着打字。
                        let inlineAlts = novaInlineAlternatives(for: blocks)
                        panel.show(blocks, landscape: landscape, openedBlock: nil,
                                   alignment: alignment, syllableWidths: widths,
                                   inlineAlts: inlineAlts)
                        panel.highlightBlock(forSyllable: nil)
                    }
                } else {
                    let inlineAlts = pager.candidates.indices.map { inlineAlternatives(for: $0) }
                    rootView.bar.show(pager.candidates, alternatives: inlineAlts,
                                      hasMore: pager.hasMore, landscape: landscape)
                }
                if rootView.isGridExpanded {
                    rootView.grid.show(pager.candidates, hasMore: pager.hasMore, landscape: landscape)
                }
            }
        } else {
            if hadActiveComposition {
                hadActiveComposition = false
                if pendingDeferredRestore == nil, pendingCompositions.mayHaveEntries, let docID = documentID {
                    pendingCompositions.remove(for: docID, matchingIsT9: settings.keyboardLayout == .nineKey)
                }
            }
            setGridExpanded(false)
        }
        let mode = chinese ? (nineKey ? "九宫格" : "中文") : "英文"
        let notice: String? = lexiconNote ?? (aiNotice.isEmpty ? nil : aiNotice)
        let voiceActive = voiceStorage?.isActive == true && !composing
        // 状态行不再常驻显示「中文 / 英文」：只在状态变化时出现，2 秒后自动收起。
        // 语音 / 添加词条 / 触控板等临时态也按 2 秒消失；从临时态回到常态时直接收起，不补弹模式名。
        var status = notice.map { "\(mode) · \($0)" } ?? mode
        var statusIsOverride = false
        if let vNote = voiceNotice, !composing {
            status = vNote
            statusIsOverride = true
        }
        if rootView.isEditingUserWord && !composing {
            status = "添加词条"
            statusIsOverride = true
        }
        if rootView.keyboard.isTrackpadActive {
            status = "左右滑动移动光标"
            statusIsOverride = true
        }
        if voiceActive {
            status = "语音输入中"
            statusIsOverride = true
        }
        rootView.isVoiceActive = voiceActive
        // 语音面板占的也是按键区：开语音就把工具面板收掉（编辑中的常用语 / 词条一并作废）
        if voiceActive {
            endPhraseEditing()
            endUserWordEditing()
            if rootView.toolPanel != nil { rootView.toolPanel = nil }
        }
        if voiceActive, let vc = voiceStorage {
            let panel = rootView.voicePanel
            panel.apply(.init(
                phase: vc.phase,
                transcript: vc.transcript,
                landscape: landscape,
                asrMode: vc.activeASRMode,
                elapsedSeconds: vc.elapsedSeconds
            ))
            if let cap = vc.captureView, cap.superview !== panel.captureContainer {
                cap.removeFromSuperview()
                cap.frame = panel.captureContainer.bounds
                panel.captureContainer.addSubview(cap)
                rootView.layoutIfNeeded()
            }
        }
        let statusChanged = status != lastStatusText
        let cameFromOverride = lastStatusWasOverride
        lastStatusText = status
        lastStatusWasOverride = statusIsOverride
        if statusIsOverride {
            if statusChanged { showTransientStatus(status) }
        } else if statusChanged {
            if cameFromOverride {
                hideTransientStatus()
            } else {
                showTransientStatus(status)
            }
        }
        rootView.toolbar.setStatus(statusTextVisible ? status : "")
        rootView.toolbar.setClipboardControl(
            visible: settings.toolbarClipboard && !composing && !voiceActive,
            active: rootView.toolPanel == .clipboard)
        rootView.toolbar.setPhraseControl(
            visible: settings.toolbarPhrase && !composing && !voiceActive,
            active: rootView.toolPanel == .phrase)
        rootView.toolbar.setVoiceControl(
            visible: settings.voiceInput && !composing && !rootView.isEditingPhrase
                && !rootView.isEditingUserWord,
            active: voiceActive)
        rootView.toolbar.setSettingsControl(visible: settings.toolbarQuickSettings)
        // 展开内屏或横屏都提供分离键盘按钮：展开内屏配 Duo，直板机横屏一键切换整排/分离
        let unfoldedAccessory: IdleToolbarView.UnfoldedAccessory
        if nineKey {
            unfoldedAccessory = unfolded
                ? .nineKeyHandedness(rightHanded: settings.nineKeyRightHanded)
                : .hidden
        } else if unfolded || landscape {
            unfoldedAccessory = .splitKeyboard(isSplit: split)
        } else {
            unfoldedAccessory = .hidden
        }
        rootView.toolbar.setUnfoldedAccessory(unfoldedAccessory)
        let showSettings = !composing && !voiceActive && rootView.isSettingsExpanded
        rootView.toolbar.setPanelOpen(showSettings, notice: panelNotice)
        if showSettings {
            rootView.settingsPanel.apply(makeSettingsPanelState(landscape: landscape, isUnfolded: unfolded))
        }
        let showSymbols = page == .symbols
        rootView.isSymbolPanelVisible = showSymbols
        if showSymbols {
            rootView.symbolPanel.apply(.init(category: symbolCategory, isLocked: isSymbolPanelLocked, landscape: landscape))
        }
        if unfoldedNineKey && !showSettings && !showSymbols && !voiceActive {
            rootView.toolbar.setIdlePredictions([])
            if composing {
                rootView.t9CandidatePanel.apply(
                    .composing(
                        candidates: input.pager.candidates,
                        hasMore: input.pager.hasMore,
                        syllables: input.view.effectiveT9Syllables
                    ),
                    landscape: landscape
                )
            } else {
                input.refreshIdlePredictions()
                rootView.t9CandidatePanel.apply(.idle(words: input.idlePredictions), landscape: landscape)
            }
        } else {
            let showPortraitIdlePredictions = settings.portraitIdleNextWordBar
                && !composing
                && !voiceActive
                && !showSettings
                && !showSymbols
                && chinese
                && !rootView.keyboard.isTrackpadActive
                && voiceNotice == nil
                && lexiconNote == nil
            if showPortraitIdlePredictions {
                input.refreshIdlePredictions(limit: 16)
                rootView.toolbar.setIdlePredictions(input.idlePredictions)
            } else {
                rootView.toolbar.setIdlePredictions([])
            }
        }
    }

    /// 还没有完整词库时，状态栏提示去 App 里下载（比 AI 选词的状态要紧）
    private var lexiconNote: String? {
        guard input.engine != nil else { return nil }
        switch input.engineLexicon {
        case .downloaded, .bundledFull: return nil
        case .fallback: return "基础词库，打开 AI 拼音 App 下载完整词库"
        case nil: return "还没有中文词库，打开 AI 拼音 App 下载"
        }
    }

    private var diagnosticsLexiconLabel: String {
        switch input.engineLexicon {
        case .downloaded: return "完整词库（已下载）"
        case .bundledFull: return "完整词库（内置）"
        case .fallback: return "基础词库"
        case nil: return "未加载"
        }
    }

    private var diagnosticsAIRouteLabel: String {
        switch settings.aiMode {
        case .off:
            return "仅规则"
        case .apple:
            if aiStorage?.chooser.knownAvailability == true {
                return "Apple 智能"
            }
            return aiStatus.isEmpty ? "Apple 智能" : aiStatus
        case .local:
            let model = ModelCatalog.find(settings.localModelID) ?? ModelCatalog.all.first(where: \.isDownloaded)
            if let model, model.isDownloaded {
                return "本地模型（\(model.title)）"
            }
            return "本地模型（未下载）"
        case .nova:
            let model = NovaModel.resolved(preferenceID: settings.novaModelID)
            return "星语 Nova（\(model.shortTitle)）"
        }
    }

    /// 内存读数每秒都在变，而 render() 只在按键/切态时跑：开着显示时单独挂一个 1 秒定时器，
    /// 只换空格键右下角那个角标（不整盘重配键面，也不碰工具栏状态行）。
    /// 用 .common 模式，手指按在候选上滚动时也照常刷新。
    private func syncMemoryTicker() {
        memoryTicker?.invalidate()
        memoryTicker = nil
        guard showsMemoryUsage else { return }
        let timer = Timer(timeInterval: 1.0, repeats: true) { [weak self] _ in
            guard let self, self.showsMemoryUsage else { return }
            self.rootView.keyboard.setMemoryBadge(KeyboardMemory.badgeText)
        }
        RunLoop.main.add(timer, forMode: .common)
        memoryTicker = timer
    }

    /// 展开 / 收起候选网格。InputController 要知道：网格开着时到达的 AI 结果先压着，收起后再刷新
    private func setGridExpanded(_ expanded: Bool) {
        rootView.isGridExpanded = expanded
        input.isGridExpanded = expanded
    }

    private func setSettingsExpanded(_ expanded: Bool) {
        panelNotice = nil
        settingsOpenGeneration &+= 1
        if expanded && !rootView.isSettingsExpanded {
            settingsOpenedAt = CACurrentMediaTime()
            rootView.settingsPanel.setLinksInteractive(false)
            rootView.settingsPanel.resetToGrid()
            let generation = settingsOpenGeneration
            DispatchQueue.main.asyncAfter(deadline: .now() + Self.panelTouchLockout) { [weak self] in
                guard let self,
                      self.settingsOpenGeneration == generation,
                      self.rootView.isSettingsExpanded else { return }
                self.rootView.settingsPanel.setLinksInteractive(true)
            }
        } else if !expanded {
            rootView.settingsPanelIfLoaded?.resetToGrid()
            rootView.settingsPanelIfLoaded?.setLinksInteractive(false)
        }
        rootView.isSettingsExpanded = expanded
    }

    private func makeSettingsPanelState(landscape: Bool, isUnfolded: Bool) -> QuickSettingsPanelView.State {
        let downloaded = ModelCatalog.all.filter(\.isDownloaded)
        let selected = ModelCatalog.find(settings.localModelID)
        let active = (selected?.isDownloaded == true) ? selected : downloaded.first
        let subtitle: String
        if let model = active {
            let shortTitle = model.title.replacingOccurrences(of: "通义", with: "")
            subtitle = downloaded.count > 1 && settings.aiMode == .local
                ? "\(shortTitle) · 切换"
                : shortTitle
        } else {
            subtitle = "去 App 下载"
        }
        // `.local` / `.off` 模式下尚未探测过 Apple 智能可用性时，绝不在主线程同步访问 `chooser.isAvailable`（会触发 0.6–1.5s 跨进程 XPC 阻塞），
        // 先用缓存值绘制面板并在后台探测后自动刷新
        let appleAvailable: Bool
        if let known = ai.chooser.knownAvailability {
            appleAvailable = known
        } else {
            appleAvailable = false
            ai.probeAppleAvailabilityIfNeeded { [weak self] in
                guard let self, self.rootView.isSettingsExpanded else { return }
                self.render()
            }
        }
        return QuickSettingsPanelView.State(
            settings: settings,
            hasFullAccess: effectiveHasFullAccess,
            appleAvailable: appleAvailable,
            localModelSubtitle: subtitle,
            hasDownloadedLocalModel: active != nil,
            landscape: landscape,
            isUnfolded: isUnfolded,
            showsMemoryUsage: showsMemoryUsage
        )
    }

    private func pickCandidate(at index: Int) {
        // 界面先收起，InputController 等选完词再知道：收起会放出压着的 AI 刷新，不能抢在选词之前改掉下标
        rootView.isGridExpanded = false
        input.selectCandidate(at: index)
        input.isGridExpanded = false
    }
}

// MARK: - 按键

extension KeyboardViewController: KeyboardViewDelegate {
    func keyboardView(_ keyboardView: KeyboardView, didTrigger action: KeyAction) {
        ensureSettingsLoaded()
        // 同步数据页面：按键用于输入网址 / 账号 / 密码，复制/剪切/粘贴/全选作用于同步页输入框，其余动作屏蔽
        if rootView.isSyncConfigMode {
            let panel = rootView.syncConfig
            switch action {
            case .selectAll:
                handleSyncEditAction(.selectAll)
                return
            case .copy:
                handleSyncEditAction(.copy)
                return
            case .cut:
                handleSyncEditAction(.cut)
                return
            case .paste:
                handleSyncEditAction(.paste)
                return
            default:
                break
            }
            guard panel.activeField != nil else { return }
            feedback.keyDown()
            switch action {
            case .letter(let c):
                let letter = shift.isUppercase ? String(c).uppercased() : String(c)
                shift.didTypeLetter()
                panel.insertText(letter)
            case .symbol(let s), .literal(let s):
                panel.insertText(s)
            case .space:
                panel.insertText(" ")
            case .backspace:
                panel.deleteBackward()
            case .shift:
                shift.tap(at: CACurrentMediaTime())
                render()
            case .page(let newPage):
                page = newPage
                shift.reset()
                render()
            case .returnKey:
                panel.commitField()
            default:
                break
            }
            return
        }
        // 字母滑动设置模式：键盘只作「选字母」用，其余输入动作一律屏蔽，
        // 避免配置过程中误上屏 / 误触发模型加载；面板本身的按钮由面板自己处理。
        if rootView.isLetterSwipeConfigMode {
            let config = rootView.letterSwipeConfig
            if config.isCustomInputActive {
                feedback.keyDown()
                switch action {
                case .letter(let c):
                    config.insertCustomText(String(c))
                case .symbol(let s), .literal(let s):
                    config.insertCustomText(s)
                case .backspace:
                    config.deleteCustomBackward()
                case .page(let newPage):
                    // 自定义字符允许切到数字/符号页去取符号
                    page = newPage
                    shift.reset()
                    render()
                case .returnKey:
                    config.commitCustomInput()
                default:
                    break
                }
                return
            }
            if case .letter(let c) = action {
                feedback.keyDown()
                config.selectLetter(String(c))
            }
            return
        }
        switch action {
        case .letter(let c):
            restoreDeferredPendingCompositionIfNeeded()
            if isVisible { aiStorage?.restoreLocalModelIfYielded() }
            let letter = shift.isUppercase ? Character(c.uppercased()) : c
            shift.didTypeLetter()
            input.typeLetter(letter)
        case .t9Key(let digit, _):
            restoreDeferredPendingCompositionIfNeeded()
            if isVisible { aiStorage?.restoreLocalModelIfYielded() }
            input.typeT9Key(digit)
        case .t9Separator:
            if input.isComposing {
                input.typeT9Key("'")
            } else {
                page = .symbols
                shift.reset()
                render()
            }
        case .t9Clear:
            input.clearComposition()
        case .symbol(let s):
            input.typeSymbol(s)
        case .literal(let s):
            input.typeLiteral(s)
        case .shift:
            shift.tap(at: CACurrentMediaTime())
            render()
        case .backspace:
            input.backspace()
        case .space:
            input.space()
        case .returnKey:
            input.returnKey()
        case .toggleLanguage:
            input.toggleLanguage()
        case .page(let newPage):
            page = newPage
            shift.reset()
            render()
        case .globe:
            break
        case .newline:
            input.insertNewline()
            render()
        case .commitFirstCandidate:
            if !input.pager.candidates.isEmpty { pickCandidate(at: 0) }
        case .clearComposition:
            if input.clearComposition() { feedback.deleteStep() }
            render()
        case .paste:
            pasteFromPasteboard()
        case .selectAll:
            selectAllDocumentText()
        case .copy:
            copySelection(cutting: false)
        case .cut:
            copySelection(cutting: true)
        case .voiceInput:
            // 复用工具栏的语音开关
            rootView.toolbar.onToggleVoice?()
        case .quickSettings:
            setSettingsExpanded(!rootView.isSettingsExpanded)
            // 和工具栏齿轮入口走同一条刷新：扇形菜单是转发到这里来的，
            // 少了 render() 面板就停在旧状态（默认 apple），跟工具栏进来的信息不一致。
            render()
        case .phrases:
            toggleToolPanel(.phrase)
        case .clipboard:
            toggleToolPanel(.clipboard)
        case .cycleInputScheme:
            cycleInputScheme()
        case .toggleKeyboardLayout:
            let next: IMESettings.KeyboardLayoutMode = settings.keyboardLayout == .qwerty ? .nineKey : .qwerty
            applyKeyboardLayout(next)
        case .cycleAIMode:
            settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
            // The panel power switch restores the previous engine. The cycle
            // shortcut must still wrap from off to Apple to reach every engine.
            var order: [IMESettings.AIMode] = [.apple]
            if ModelCatalog.all.contains(where: \.isDownloaded) { order.append(.local) }
            if NovaModel.resolved(preferenceID: settings.novaModelID).isReady { order.append(.nova) }
            order.append(.off)
            let idx = order.firstIndex(of: settings.aiMode) ?? 0
            applyAIMode(order[(idx + 1) % order.count])
        case .cycleCandidateStyle:
            cycleCandidateStyle()
        case .restartModel:
            restartNovaShortcut()
        case .cycleNovaTreeCap:
            cycleNovaTreeCap()
        case .toggleSyllableDisplay:
            toggleSyllableDisplayShortcut()
        case .addUserWord:
            startUserWordEditing(fromSettings: false)
        case .manageUserWords:
            toggleToolPanel(.userWords)
        case .letterSwipeSettings:
            enterLetterSwipeConfigMode()
        case .openAppSettings:
            openAppSettingsFromShortcut()
        case .clearMemory:
            clearMemoryFromShortcut()
        case .toggleQuickSetting(let item):
            toggleQuickSetting(item)
        }
    }

    // MARK: - 快捷设置动作的共享实现（面板与上下滑 / 扇形菜单共用）

    private func applyAIMode(_ mode: IMESettings.AIMode) {
        panelNotice = nil
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        switch mode {
        case .local:
            let downloaded = ModelCatalog.all.filter(\.isDownloaded)
            guard !downloaded.isEmpty else {
                panelNotice = "尚未下载本地模型，请从主屏幕打开「AI 拼音」下载"
                render()
                return
            }
            if settings.aiMode == .local,
               downloaded.count > 1,
               let currentIdx = downloaded.firstIndex(where: { $0.id == settings.localModelID }) {
                let next = downloaded[(currentIdx + 1) % downloaded.count]
                settings.localModelID = next.id
                panelNotice = "已切换为\(next.title)"
            } else if ModelCatalog.find(settings.localModelID)?.isDownloaded != true {
                settings.localModelID = downloaded[0].id
            }
            settings.aiMode = .local
        case .apple:
            settings.aiMode = .apple
            if ai.chooser.knownAvailability == false {
                panelNotice = "当前设备或系统设置未启用 Apple 智能"
            }
        case .nova:
            guard NovaModel.resolved(preferenceID: settings.novaModelID).isReady else {
                panelNotice = "当前构建未内置可用的星语 Nova 模型"
                render()
                return
            }
            if settings.aiMode == .nova {
                let available = NovaModel.all.filter(\.isReady)
                if available.count > 1 {
                    let current = NovaModel.resolved(preferenceID: settings.novaModelID)
                    let idx = available.firstIndex(where: { $0.id == current.id }) ?? 0
                    settings.novaModelID = available[(idx + 1) % available.count].id
                }
            }
            settings.aiMode = .nova
        case .off:
            settings.aiMode = .off
        }
        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        input.apply(settings)
        input.ensureEngine()
        ai.apply(settings)
        render()
    }

    private func applyKeyboardLayout(_ layout: IMESettings.KeyboardLayoutMode) {
        panelNotice = nil
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        guard settings.keyboardLayout != layout else { return }
        settings.keyboardLayout = layout
        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        input.apply(settings)
        if layout == .nineKey && !traits.startsInEnglish && !input.isChineseMode {
            input.toggleLanguage()
        }
        page = .letters
        shift.reset()
        panelNotice = layout == .nineKey ? "已切换为九宫格拼音" : "已切换为 26 键全键盘"
        render()
    }

    private func cycleInputScheme() {
        panelNotice = nil
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        // 方案有九个，逐个轮换太累：这里在「全拼 ↔ 上次选过的双拼」之间切换，
        // 具体用哪个双拼在 App 设置或下面这个面板的说明里选。
        let scheme: IMESettings.ShuangpinScheme
        if settings.shuangpin == .none {
            scheme = settings.lastShuangpin == .none ? .xiaohe : settings.lastShuangpin
        } else {
            settings.lastShuangpin = settings.shuangpin
            scheme = .none
        }
        settings.shuangpin = scheme
        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        input.resetComposition()
        input.apply(settings)
        input.ensureEngine()
        panelNotice = "输入方案：\(scheme.title)"
        render()
    }

    private func cycleCandidateStyle() {
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        settings.candidateStyle = settings.candidateStyle == .nova ? .classic : .nova
        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        panelNotice = "候选样式：\(settings.candidateStyle.title)"
        render()
    }

    private func restartNovaShortcut() {
        panelNotice = nil
        guard ai.restartNova() else {
            panelNotice = "只有星语 Nova 模式需要重启模型"
            render()
            return
        }
        panelNotice = "正在重启星语 Nova 模型…"
        render()
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.9) { [weak self] in
            guard let self, self.panelNotice == "正在重启星语 Nova 模型…" else { return }
            self.panelNotice = nil
            self.render()
        }
    }

    private func cycleNovaTreeCap() {
        panelNotice = nil
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        guard settings.aiMode == .nova else {
            panelNotice = "只有星语 Nova 模式需要调树容量"
            render()
            return
        }
        let tiers = IMESettings.NovaTreeCap.allCases
        let current = tiers.firstIndex(of: settings.novaTreeCap) ?? 0
        let next = tiers[(current + 1) % tiers.count]
        settings.novaTreeCap = next
        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        input.apply(settings)
        input.ensureEngine()
        ai.apply(settings)
        panelNotice = "树容量 \(next.rawValue)，正在重载模型…"
        render()
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.9) { [weak self] in
            guard let self, self.panelNotice == "树容量 \(next.rawValue)，正在重载模型…" else { return }
            self.panelNotice = nil
            self.render()
        }
    }

    private func toggleSyllableDisplayShortcut() {
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        guard settings.shuangpin != .none else {
            panelNotice = "全拼不需要切换音节编码"
            render()
            return
        }
        settings.syllableDisplay = settings.syllableDisplay == .pinyin ? .keys : .pinyin
        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        panelNotice = settings.syllableDisplay == .pinyin ? "音节栏：拼音编码" : "音节栏：输入编码"
        render()
    }

    private func openAppSettingsFromShortcut() {
        panelNotice = nil
        guard hasFullAccess else {
            panelNotice = "跳转需开启「允许完全访问」，请从主屏幕打开 AI 拼音"
            render()
            return
        }
        let url = URL(string: "aipinyin://settings")!
        guard let context = extensionContext else {
            panelNotice = "当前宿主不允许跳转 App"
            render()
            return
        }
        context.open(url, completionHandler: nil)
        render()
    }

    private func clearMemoryFromShortcut() {
        let now = CACurrentMediaTime()
        if clearMemoryActionArmedAt == 0 || now - clearMemoryActionArmedAt > 3 {
            clearMemoryActionArmedAt = now
            panelNotice = "再滑一次确认清空个人记忆"
            render()
            return
        }
        clearMemoryActionArmedAt = 0
        input.clearUserMemory()
        panelNotice = "已清空个人记忆（系统词库不受影响）"
        render()
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) { [weak self] in
            guard let self, self.panelNotice == "已清空个人记忆（系统词库不受影响）" else { return }
            self.panelNotice = nil
            self.render()
        }
    }

    private func enterLetterSwipeConfigMode() {
        panelNotice = nil
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        if input.isComposing { _ = input.clearComposition() }
        setSettingsExpanded(false)
        page = .letters
        shift.reset()
        rootView.isLetterSwipeConfigMode = true
        rootView.letterSwipeConfig.configure(map: settings.letterSwipeMap, letter: "q")
        render()
    }


    // MARK: - 工具面板（剪贴板 / 常用语）

    private func toggleToolPanel(_ panel: KeyboardToolPanel) {
        setSettingsExpanded(false)
        if rootView.toolPanel == panel {
            rootView.toolPanel = nil
            render()
            return
        }
        rootView.toolPanel = panel
        switch panel {
        case .clipboard:
            refreshClipboardPanel()
            triggerSyncOnPanelOpen()
        case .phrase:
            refreshPhrasePanel()
            triggerSyncOnPanelOpen()
        case .userWords:
            refreshUserWordPanel()
        }
        render()
    }

    /// 打开面板时读一次系统剪贴板（iOS 不允许键盘后台监听，读一次弹一次「允许粘贴」）
    private func refreshClipboardPanel() {
        var hint: String?
        let ingest = clipboardStore.ingestPasteboard()
        if ingest == .read { markAutoSyncDirty() }
        if ingest == .empty {
            hint = "剪贴板里没有文字\n若刚才点了「不允许粘贴」，重新打开面板再允许一次"
        }
        rootView.clipboardPanel.apply(.init(
            entries: clipboardStore.entries,
            landscape: rootView.landscape,
            hint: hint
        ))
    }

    private func refreshPhrasePanel() {
        rootView.phrasePanel.apply(.init(
            phrases: PhraseStore.loadForKeyboard(overrideURL: EngineFactory.phrasesOverrideURL),
            landscape: rootView.landscape
        ))
    }

    /// 面板里点了一条文字：原样上屏（不走标点全半角转换）
    private func insertPanelText(_ text: String) {
        guard !text.isEmpty else { return }
        input.typeLiteral(text)
        render()
    }

    // MARK: - 划动动作：全选 / 复制 / 剪切 / 粘贴

    /// 复制或剪切输入框里选中的内容。
    /// 宿主给不出选区时，用「全选」记下的全文顶替——用前先比对正文还是不是缓存那一份，改过就不算数。
    /// 组字中不剪切，先把字选上屏。
    private func copySelection(cutting: Bool) {
        let selected = input.selectedText ?? ""
        let buffered = fullSelectionBuffer == documentTextAroundCursor() ? (fullSelectionBuffer ?? "") : ""
        let target = selected.isEmpty ? buffered : selected
        guard !target.isEmpty else {
            showTransientNotice("先在输入框里选中要\(cutting ? "剪切" : "复制")的文字，或先划「全选」")
            return
        }
        guard effectiveHasFullAccess else {
            showTransientNotice("请在系统键盘设置里开启「允许完全访问」")
            return
        }
        if cutting, input.isComposing {
            showTransientNotice("组字时不能剪切，先把字选上屏")
            return
        }
        UIPasteboard.general.string = target
        if cutting {
            // 有真选区时 deleteBackward 删的就是选区；走全选缓存时选区为空，得删整段
            if selected.isEmpty {
                guard deleteWholeDocument() else {
                    showTransientNotice("整段没删干净，文字已放进剪贴板")
                    return
                }
            } else {
                input.output?.deleteBackward()
            }
            input.hostTextDidChange()
            fullSelectionBuffer = nil
        }
        // 剪切动了正文，组字全选态结束；否则随后的 textDidChange 会把刚删掉的内容误当丢弃恢复回来
        if cutting { remarkedSelectionText = nil }
        feedback.keyDown()
        showTransientNotice(cutting ? "已剪切" : "已复制 \(target.count) 个字")
        render()
    }

    /// 全选输入框里的文字。`UITextDocumentProxy` 没有设置选区的公开接口，按四档走，哪档真成了就停：
    /// 1. 代理对象实际实现了 UITextInput 时直接写选区；2. 转发宿主的 selectAll: 编辑动作；
    /// 3. 短文本且光标在末尾时做组字重绘，让宿主画出高亮；4. 都不成时只把全文记进缓存，让紧接的复制/剪切仍能工作。
    private func selectAllDocumentText() {
        // 预编辑是自绘的、不进宿主正文，先落地才选得到正在打的这段字
        if input.commitCompositionIfNeeded() { render() }
        let text = documentTextAroundCursor()
        guard !text.isEmpty else {
            fullSelectionBuffer = nil
            showTransientNotice("输入框里没有可全选的文字")
            return
        }
        if selectWholeDocumentViaTextInput() { return }
        if forwardSelectAllAction() { return }
        fullSelectionBuffer = text
        if remarkDocumentAsSelection(text) { return }
        feedback.keyDown()
        showTransientNotice("已选中全文 \(text.count) 字，可接着划「复制」或「剪切」")
    }

    /// 光标前后的整段文字。宿主只给插入点附近的上下文，长文可能被截断，这里拿到的是「能看到的全部」。
    private func documentTextAroundCursor() -> String {
        (textDocumentProxy.documentContextBeforeInput ?? "")
            + (textDocumentProxy.selectedText ?? "")
            + (textDocumentProxy.documentContextAfterInput ?? "")
    }

    /// 部分编辑器把代理对象做成真的 UITextInput（iOS 18 的富文本那一层），这时可以像普通输入框一样写选区。
    /// 写完读一次 selectedText 验证，读不回来就当没选上，不假装成功。
    private func selectWholeDocumentViaTextInput() -> Bool {
        guard let input = textDocumentProxy as? UITextInput,
              input.responds(to: NSSelectorFromString("setSelectedTextRange:")),
              let range = input.textRange(from: input.beginningOfDocument, to: input.endOfDocument),
              !range.isEmpty else { return false }
        input.selectedTextRange = range
        guard !(textDocumentProxy.selectedText ?? "").isEmpty else { return false }
        feedback.keyDown()
        UIAccessibility.post(notification: .announcement,
                             argument: "已全选 \((textDocumentProxy.selectedText ?? "").count) 个字")
        return true
    }

    /// 把宿主的 selectAll: 标准编辑动作转过去。多数 App 不实现。转完读一次 selectedText 确认。
    private func forwardSelectAllAction() -> Bool {
        let selector = #selector(UIResponderStandardEditActions.selectAll(_:))
        if let object = textDocumentProxy as? NSObject, object.responds(to: selector) {
            _ = object.perform(selector, with: nil)
            if !(textDocumentProxy.selectedText ?? "").isEmpty {
                feedback.keyDown()
                return true
            }
        }
        if let responder = textDocumentProxy as? UIResponder,
           responder.canPerformAction(selector, withSender: nil) {
            _ = responder.perform(selector, with: nil)
            if !(textDocumentProxy.selectedText ?? "").isEmpty {
                feedback.keyDown()
                return true
            }
        }
        return false
    }

    /// 组字重绘：删掉正文，再以组字状态把全文写回去并全选组字区，宿主把组字区画成选中态。
    /// 逐字删除只适合短文本，范围由 SelectAllPolicy 卡住；写回去后读一遍确认，没写成就补回原文。
    private func remarkDocumentAsSelection(_ text: String) -> Bool {
        let caretAtEnd = (textDocumentProxy.documentContextAfterInput ?? "").isEmpty
        guard SelectAllPolicy.canRemark(documentLength: text.count, caretAtEnd: caretAtEnd) else { return false }
        guard deleteWholeDocument() else { return false }
        textDocumentProxy.setMarkedText(text, selectedRange: NSRange(location: 0, length: (text as NSString).length))
        let restored = documentTextAroundCursor()
        guard restored == text else {
            // 宿主不吃组字：取消标记，把手上这份正文原样写回去，不留空白
            textDocumentProxy.unmarkText()
            if restored.isEmpty { textDocumentProxy.insertText(text) }
            return false
        }
        // 键盘自己的后续输入会经 proxyOutput.onWrite 清掉这个标志，不会误判成丢弃
        remarkedSelectionText = text
        input.hostTextDidChange()
        feedback.keyDown()
        UIAccessibility.post(notification: .announcement, argument: "已全选 \(text.count) 个字")
        return true
    }

    /// 宿主在组字全选后丢弃 marked text 时，把全文作为普通正文写回去，避免点击文本令内容消失。
    private func restoreRemarkedSelectionIfDiscarded() {
        guard let marked = remarkedSelectionText else { return }
        remarkedSelectionText = nil
        guard SelectAllPolicy.shouldRestoreDiscardedSelection(
            marked: marked,
            currentText: documentTextAroundCursor()
        ) else { return }
        fullSelectionBuffer = nil
        textDocumentProxy.insertText(marked)
        input.hostTextDidChange()
        render()
        UIAccessibility.post(notification: .announcement, argument: "已恢复全选的文字")
    }

    /// 删掉整段正文：先把插入点挪到光标后内容的末尾，再逐字删除。删完还读得到文字就算失败。
    private func deleteWholeDocument() -> Bool {
        let after = (textDocumentProxy.documentContextAfterInput ?? "").count
        if after > 0 { textDocumentProxy.adjustTextPosition(byCharacterOffset: after) }
        var deleted = 0
        while let before = textDocumentProxy.documentContextBeforeInput, !before.isEmpty, deleted < 20_000 {
            textDocumentProxy.deleteBackward()
            deleted += 1
        }
        return documentTextAroundCursor().isEmpty
    }

    private func pasteFromPasteboard() {
        guard effectiveHasFullAccess else {
            showTransientNotice("请在系统键盘设置里开启「允许完全访问」")
            return
        }
        guard let text = UIPasteboard.general.string, !text.isEmpty else {
            showTransientNotice("剪贴板里没有文字")
            return
        }
        input.commitExternalText(text)
        render()
    }

    /// 键盘上方浮一行提示，1.6 秒后自己淡出。键盘扩展里弹不出 UIAlertController，只能这样回话。
    private func showTransientNotice(_ text: String) {
        let label: UILabel
        if let existing = noticeLabel {
            label = existing
        } else {
            label = UILabel()
            label.backgroundColor = UIColor.black.withAlphaComponent(0.78)
            label.textColor = .white
            label.font = .systemFont(ofSize: 13, weight: .medium)
            label.textAlignment = .center
            label.numberOfLines = 2
            label.layer.cornerRadius = 10
            label.layer.cornerCurve = .continuous
            label.clipsToBounds = true
            label.isUserInteractionEnabled = false
            label.alpha = 0
            view.addSubview(label)
            noticeLabel = label
        }
        label.text = text
        label.sizeToFit()
        let maxWidth = max(120, view.bounds.width - 32)
        var size = label.bounds.size
        size.width = min(size.width + 28, maxWidth)
        size.height = max(32, size.height + 14)
        label.bounds = CGRect(origin: .zero, size: size)
        label.center = CGPoint(x: view.bounds.midX, y: max(size.height / 2 + 8, view.bounds.height * 0.3))
        view.bringSubviewToFront(label)
        UIView.animate(withDuration: 0.15) { label.alpha = 1 }
        noticeHideWork?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self, let label = self.noticeLabel else { return }
            UIView.animate(withDuration: 0.25, animations: { label.alpha = 0 })
        }
        noticeHideWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.6, execute: work)
    }

    // MARK: - 空格弧滑扇形菜单

    func keyboardView(_ keyboardView: KeyboardView, didSelectArcFanAction action: IMESettings.SwipeAction) {
        ensureSettingsLoaded()
        feedback.keyDown()
        if let keyAction = action.keyAction {
            self.keyboardView(keyboardView, didTrigger: keyAction)
        }
    }

    func keyboardViewDidChangeArcFanCell(_ keyboardView: KeyboardView) {
        // 扇形菜单与整句备选浮层共用顶部空间：扇形一弹出就收起备选
        if novaStripMode != nil {
            dismissNovaVerticalStrip()
        }
        feedback.keyDown()
    }

    func keyboardViewDidTouchDownKey(_ keyboardView: KeyboardView) {
        ensureSettingsLoaded()
        feedback.keyDown()
    }

    func keyboardView(_ keyboardView: KeyboardView, didChangeTrackpadActive active: Bool) {
        ensureSettingsLoaded()
        if active {
            feedback.trackpadActivated()
        }
        render()
    }

    func keyboardView(_ keyboardView: KeyboardView, didMoveCursorBy offset: Int) {
        guard offset != 0 else { return }
        if input.moveCursor(byCharacterOffset: offset) {
            feedback.trackpadStep()
        }
    }

    // MARK: - 删除键滑动

    func keyboardView(_ keyboardView: KeyboardView, didSlideDelete steps: Int) {
        ensureSettingsLoaded()
        if input.slideDelete(steps) { feedback.deleteStep() }
    }

    func keyboardViewDidBeginDeleteSlide(_ keyboardView: KeyboardView) {
        ensureSettingsLoaded()
        feedback.deleteSlideBegan()
    }

    func keyboardViewDidRequestClearAll(_ keyboardView: KeyboardView) {
        ensureSettingsLoaded()
        if input.clearAll() { feedback.deleteBurst() }
    }

    func keyboardViewDidRequestUndoAll(_ keyboardView: KeyboardView) {
        ensureSettingsLoaded()
        if input.undoLastDeletion() { feedback.deleteBurst() }
    }

    func keyboardViewDidEndDeleteSession(_ keyboardView: KeyboardView) {
        input.sealDeleteBurst()
    }

    func keyboardView(_ keyboardView: KeyboardView, didSelectT9Punctuation symbol: String) {
        ensureSettingsLoaded()
        input.typeLiteral(symbol)
    }

    func keyboardView(_ keyboardView: KeyboardView, didSelectT9Syllable syllable: IMET9Syllable) {
        ensureSettingsLoaded()
        input.selectT9Syllable(syllable)
    }
}

// MARK: - 候选与音节

extension KeyboardViewController: CandidateBarDelegate, CandidateGridDelegate, CompositionStripDelegate,
                                  T9CandidatePanelDelegate, NovaCandidatePanelDelegate, NovaChoiceOverlayDelegate,
                                  NovaVerticalAltStripDelegate {
    func candidateBar(_ bar: CandidateBarView, didSelect index: Int) {
        pickCandidate(at: index)
    }

    /// 长按候选：震动一下，并判断这个词是不是个人记忆（只有个人记忆才弹删除按钮）
    func candidateBar(_ bar: CandidateBarView, didLongPress index: Int) -> Bool {
        feedback.keyDown()
        let canDelete = input.canForgetCandidate(at: index)
        if !canDelete {
            UIAccessibility.post(notification: .announcement, argument: "这个词来自系统词库，没有个人记忆可删")
        }
        return canDelete
    }

    /// 在删除按钮上点了确认：真正删掉个人记忆并播报
    func candidateBar(_ bar: CandidateBarView, didConfirmDelete index: Int) {
        if input.forgetCandidate(at: index) {
            feedback.keyDown()
            UIAccessibility.post(notification: .announcement, argument: "已删除这个词的个人记忆")
        }
    }

    func candidateBar(_ bar: CandidateBarView, isTouching: Bool) {
        input.isTouchingCandidate = isTouching
    }

    func candidateBarNeedsMore(_ bar: CandidateBarView) {
        input.loadMoreCandidates()
    }

    /// 短词常显备选：优先按候选下标取词块，列表过滤过不可显示候选时再按文字回退匹配。
    private func inlineAlternatives(for candidateIndex: Int) -> [IMECandidateAlternative] {
        // 快捷设置关掉后完全走原候选栏；候选只有 2-3 个时一屏放得下，才常显备选
        guard !input.pager.hasReplacement, settings.inlineAlternatives,
              (2...3).contains(input.pager.candidates.count),
              input.pager.candidates.indices.contains(candidateIndex) else { return [] }
        let candidate = input.pager.candidates[candidateIndex]
        let blocks = input.view.candidateBlocks
        let byIndex = blocks.indices.contains(candidateIndex) ? blocks[candidateIndex].first : nil
        let byText = blocks.first(where: { $0.first?.text == candidate.text })?.first
        for block in [byIndex, byText].compactMap({ $0 }) {
            let alts = block.alternatives
            if CandidateCell.showsInlineAlternatives(candidate: candidate, alternatives: alts) {
                return alts
            }
        }
        return []
    }

    func candidateBar(_ bar: CandidateBarView, didPickAlternative alternativeIndex: Int,
                      forCandidate candidateIndex: Int) {
        guard input.pager.candidates.indices.contains(candidateIndex),
              let engineIndex = input.pager.engineIndex(at: candidateIndex) else { return }
        let alts = inlineAlternatives(for: candidateIndex)
        guard alts.indices.contains(alternativeIndex) else { return }
        let alt = alts[alternativeIndex]
        let blocks = input.view.candidateBlocks
        let block = (blocks.indices.contains(candidateIndex) ? blocks[candidateIndex].first : nil)
            ?? blocks.first(where: { $0.first?.text == input.pager.candidates[candidateIndex].text })?.first
        guard let block else { return }
        feedback.keyDown()
        input.pickNovaChoiceAndCommit(
            visibleIndex: engineIndex, start: block.start, end: block.end,
            from: alt.from ?? block.start, text: alt.text)
        render()
    }

    func candidateBarDidToggleExpand(_ bar: CandidateBarView) {
        setGridExpanded(!rootView.isGridExpanded)
        render()
    }

    func candidateGrid(_ grid: CandidateGridView, didSelect index: Int) {
        pickCandidate(at: index)
    }

    func candidateGrid(_ grid: CandidateGridView, isTouching: Bool) {
        input.isTouchingCandidate = isTouching
    }

    func candidateGridNeedsMore(_ grid: CandidateGridView) {
        input.loadMoreCandidates()
    }

    func compositionStrip(_ strip: CompositionStripView, didTapSyllable index: Int, anchorX: CGFloat) {
        // 再点同一已展开竖条的音节 → 收起并回到整句
        if novaStripMode == .syllable(index) {
            dismissNovaVerticalStrip()
            return
        }
        // 星语样式：点编码 = 选中该音节对应的单字。候选栏保留整句词块行并把该单字高亮黄色，
        // 竖条展示该音节的单字备选（局部候选 pager）；点选后按单字替换，句子其余部分保持不变。
        let key = novaInputKey()
        var snapshot: NovaSyllableSentenceSnapshot?
        if settings.candidateStyle == .nova {
            if let existing = novaSyllableSnapshot,
               existing.inputKey == key,
               !existing.blocks.isEmpty {
                // 已在某个音节的单字编辑态：继续沿用最初的整句词块快照，
                // 不能拿此刻的局部候选表当整句（否则切到另一个编码会错位并退回横向候选表）。
                snapshot = NovaSyllableSentenceSnapshot(
                    syllableIndex: index,
                    inputKey: existing.inputKey,
                    blocks: existing.blocks)
            } else {
                let blocks = novaBlocks()
                if !blocks.isEmpty {
                    snapshot = NovaSyllableSentenceSnapshot(
                        syllableIndex: index,
                        inputKey: key,
                        blocks: blocks)
                }
            }
        }
        rootView.novaVerticalStripIfLoaded?.close()
        rootView.novaOverlayIfLoaded?.close()
        novaStripMode = nil
        novaLocalCandidateIndices = []
        novaSyllableSnapshot = snapshot
        input.tapSyllable(at: index)
        guard settings.candidateStyle == .nova,
              input.view.activeSyllableIndex == index else {
            novaSyllableSnapshot = nil
            novaStripMode = nil
            return
        }
        // 竖条备选：只取该音节的单字局部候选（pager 下标 1:1 映射到竖条下标）
        var pool: [IMECandidateAlternative] = []
        var indices: [Int] = []
        for (i, candidate) in input.pager.candidates.enumerated() {
            let text = candidate.text
            guard text.count == 1, let ch = text.first, !ch.isASCII else { continue }
            pool.append(IMECandidateAlternative(text: text, confidence: 0, from: nil))
            indices.append(i)
        }
        guard !pool.isEmpty else { return }
        feedback.keyDown()
        novaLocalCandidateIndices = indices
        novaStripMode = .syllable(index)
        let stripView = rootView.novaVerticalStrip
        stripView.delegate = self
        stripView.show(pool, anchor: rootView.strip.frame.minX + anchorX,
                       inset: rootView.strip.horizontalInset, hideConfidence: true)
    }

    /// 点编码时把整句词块按目标音节拆开：目标单字单独成块并置 focused（黄色高亮），
    /// 原词块的前后文字保留为普通块，候选栏继续显示整句而不切到局部候选表。
    private func novaSentenceBlocks(highlighting syllable: Int,
                                    from blocks: [IMECandidateBlock]) -> [IMECandidateBlock] {
        var result: [IMECandidateBlock] = []
        var didSplit = false
        for block in blocks {
            let covers = syllable >= block.start && syllable < block.end
            if !covers {
                result.append(IMECandidateBlock(text: block.text, start: block.start, end: block.end,
                                                confidence: block.confidence, pinned: block.pinned,
                                                focused: false, corrected: block.corrected,
                                                uncertain: block.uncertain, alternatives: block.alternatives))
                continue
            }
            let chars = Array(block.text)
            let offset = syllable - block.start
            guard chars.count == block.end - block.start, offset >= 0, offset < chars.count else {
                // 中英混输等文字数与音节数不一致的块无法安全拆字：整块高亮兜底
                result.append(IMECandidateBlock(text: block.text, start: block.start, end: block.end,
                                                confidence: block.confidence, pinned: block.pinned,
                                                focused: true, corrected: block.corrected,
                                                uncertain: block.uncertain, alternatives: block.alternatives))
                didSplit = true
                continue
            }
            if offset > 0 {
                result.append(IMECandidateBlock(text: String(chars[..<offset]),
                                                start: block.start, end: syllable,
                                                confidence: block.confidence, pinned: block.pinned,
                                                focused: false, corrected: block.corrected,
                                                uncertain: block.uncertain, alternatives: []))
            }
            result.append(IMECandidateBlock(text: String(chars[offset]),
                                            start: syllable, end: syllable + 1,
                                            confidence: block.confidence, pinned: block.pinned,
                                            focused: true, corrected: block.corrected,
                                            uncertain: block.uncertain, alternatives: []))
            if offset + 1 < chars.count {
                result.append(IMECandidateBlock(text: String(chars[(offset + 1)...]),
                                                start: syllable + 1, end: block.end,
                                                confidence: block.confidence, pinned: block.pinned,
                                                focused: false, corrected: block.corrected,
                                                uncertain: block.uncertain, alternatives: []))
            }
            didSplit = true
        }
        return didSplit ? result : blocks
    }

    /// 点编码时的整句快照键：原始按键串或音节数变化（改了拼音）后快照失效
    private func novaInputKey() -> String {
        "\(input.view.rawInput ?? "")|\(input.view.syllableSpans.count)"
    }

    func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectCandidateAt index: Int) {
        pickCandidate(at: index)
    }

    func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectIdleWord word: String) {
        ensureSettingsLoaded()
        input.commitIdlePrediction(word)
    }

    func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectSyllable syllable: IMET9Syllable) {
        ensureSettingsLoaded()
        input.selectT9Syllable(syllable)
    }

    func t9CandidatePanel(_ panel: T9CandidatePanelView, isTouchingCandidate: Bool) {
        input.isTouchingCandidate = isTouchingCandidate
    }

    func t9CandidatePanelNeedsMoreCandidates(_ panel: T9CandidatePanelView) {
        input.loadMoreCandidates()
    }

    func t9CandidatePanelDidTouchDown(_ panel: T9CandidatePanelView) {
        ensureSettingsLoaded()
        feedback.keyDown()
    }

    // MARK: 星语整句候选

    /// 当前首选整句的词块。引擎没给词块时退化成一个整句块，面板不至于空白。
    private func novaBlocks() -> [IMECandidateBlock] {
        let blocks = input.view.candidateBlocks.first ?? []
        if !blocks.isEmpty { return blocks }
        let text = input.view.composedFullSentence
        guard !text.isEmpty else { return [] }
        return [IMECandidateBlock(text: text, start: 0, end: text.count, confidence: 0,
                                  pinned: false, focused: false, corrected: false,
                                  uncertain: false, alternatives: [])]
    }

    /// 星语整句模式下短词的内联备选：整句只有一个词块、1-4 字、至少 1 个备选就内联；
    /// 显示数量按词长封顶（合计默认单字 8、双字 7、三字 5、四字 4，即备选上限 7/6/4/3 个），
    /// 可在快捷设置「内联数量」页按词长调节。多词块整句仍需点词块展开，避免把整句挤成一屏。
    /// 备选优先取引擎给出的完整内联池 `novaInlineAlts`（浮层备选按 6 个/页切片，单字 7 个备选不够用）；
    /// 旧引擎没有该字段时回退到首选词块自带的 alternatives。经典候选栏不走这里，口径不变。
    private func novaInlineAlternatives(for blocks: [IMECandidateBlock]) -> [IMECandidateAlternative] {
        guard settings.inlineAlternatives, let first = blocks.first,
              NovaChipMetrics.showsInlineAlternatives(block: first, blockCount: blocks.count,
                                                      settings: settings) else {
            return []
        }
        let limit = NovaChipMetrics.inlineAlternativeLimit(forTextLength: first.text.count,
                                                           settings: settings)
        guard limit > 0 else { return [] }
        let pool = (input.view.novaInlineAlts?.isEmpty == false)
            ? (input.view.novaInlineAlts ?? [])
            : first.alternatives
        return Array(pool.prefix(limit))
    }

    /// 音节 ↔ 词块对齐数据：音节 chip 的实际宽度 + 词块覆盖关系
    private func novaAlignmentAndWidths() -> (NovaBlockAlignment, [CGFloat]) {
        let blocks = novaBlocks()
        let composition = CompositionModel(view: input.view, display: settings.syllableDisplay)
        return (NovaBlockAlignment(blocks: blocks, syllableCount: composition.syllables.count),
                rootView.strip.alignedChipWidths)
    }

    /// 编码行与词块行共用栅格、滚动联动；只绑一次，setScrollOffset 内部挡回环
    private func bindNovaScrollSyncIfNeeded() {
        guard !novaScrollSyncBound else { return }
        novaScrollSyncBound = true
        let strip = rootView.strip
        let panel = rootView.novaBar
        // 候选栏按内容补足出的列宽回写编码行，两行逐列对齐
        panel.onSyllableWidthsChanged = { [weak self] widths in
            self?.rootView.strip.applySyllableWidths(widths)
        }
        // 拖动任一行，另一行跟随
        panel.onScroll = { [weak self] x in
            self?.rootView.strip.setScrollOffset(x)
        }
        strip.onScroll = { [weak self] x in
            self?.rootView.novaBarIfLoaded?.setScrollOffset(x)
        }
    }

    /// 点词块 / 在词块下滑：展开竖条备选栏；再次点已展开的同块则收起
    func novaPanel(_ panel: NovaCandidatePanelView, didTapBlock index: Int, anchorX: CGFloat) {
        // 点编码的单字编辑态下候选栏显示的是整句快照（目标单字被拆成独立块）：
        // 点其它块先退出单字编辑回到整句，再把点击位置换算回原始词块下标展开备选。
        if let active = input.view.activeSyllableIndex {
            let snap = novaSyllableSnapshot
            let shown = snap.map { novaSentenceBlocks(highlighting: active, from: $0.blocks) }
                ?? novaBlocks()
            let targetSyllable = shown.indices.contains(index) ? shown[index].start : active
            let originalIndex = snap?.blocks.firstIndex(where: {
                targetSyllable >= $0.start && targetSyllable < $0.end
            })
            dismissNovaVerticalStrip()
            if input.view.activeSyllableIndex == active {
                input.tapSyllable(at: active)
            }
            if let originalIndex {
                openNovaVerticalStrip(for: originalIndex, anchorX: anchorX)
            }
            return
        }
        if novaStripMode == .block(index) {
            dismissNovaVerticalStrip()
            return
        }
        openNovaVerticalStrip(for: index, anchorX: anchorX)
    }

    /// 长按星语词块：震动一下，并判断该词是不是个人记忆（只有个人记忆才弹删除按钮）
    func novaPanel(_ panel: NovaCandidatePanelView, didLongPressBlock index: Int) -> Bool {
        guard input.view.activeSyllableIndex == nil else { return false }
        let blocks = novaBlocks()
        guard blocks.indices.contains(index) else { return false }
        let block = blocks[index]
        // 竖条备选栏展开时覆盖按键区，先收起，避免遮挡弹出的删除按钮
        if novaStripMode != nil { dismissNovaVerticalStrip() }
        feedback.keyDown()
        let canDelete = input.canForgetNovaBlock(start: block.start, end: block.end, text: block.text)
        if !canDelete {
            UIAccessibility.post(notification: .announcement, argument: "这个词来自系统词库，没有个人记忆可删")
        }
        return canDelete
    }

    /// 在删除按钮上点了确认：真正删掉该词块的个人记忆并播报
    func novaPanel(_ panel: NovaCandidatePanelView, didConfirmDeleteBlock index: Int) {
        let blocks = novaBlocks()
        guard blocks.indices.contains(index) else { return }
        let block = blocks[index]
        if input.forgetNovaBlock(start: block.start, end: block.end, text: block.text) {
            feedback.keyDown()
            UIAccessibility.post(notification: .announcement, argument: "已删除这个词的个人记忆")
        }
    }

    /// 点短词内联备选：直接上屏该备选（和经典候选栏 didPickAlternative 同一路径）。
    /// 内联只在单块短词时出现，候选下标即首选整句下标 0。
    /// 下标对应 `novaInlineAlternatives(for:)` 截断后的列表（可能来自完整内联池，超过词块自带的 6 个备选）。
    func novaPanel(_ panel: NovaCandidatePanelView, didPickInlineAlternative index: Int) {
        let blocks = novaBlocks()
        guard blocks.count == 1, let block = blocks.first else { return }
        let inlineAlts = novaInlineAlternatives(for: blocks)
        guard inlineAlts.indices.contains(index) else { return }
        let alt = inlineAlts[index]
        guard let engineIndex = input.pager.engineIndex(at: 0) else { return }
        feedback.keyDown()
        input.pickNovaChoiceAndCommit(
            visibleIndex: engineIndex, start: block.start, end: block.end,
            from: alt.from ?? block.start, text: alt.text)
        render()
    }

    /// 展开某个词块的竖条备选栏（点词块 / 下滑手动触发）。短词备选已内联常显，不再自动弹。
    /// 备选数据一律按该块覆盖的音节区间向引擎现算完整备选池（对齐星语 all_alternatives）：
    /// 不依赖 focused 标记或生成候选时挂在该块上的静态切片，因此手动改词（如「妈妈」→「麻麻」）
    /// 后再次点开，备选栏会刷新且包含被替换掉的原词，可随时换回去。
    private func openNovaVerticalStrip(for index: Int, anchorX: CGFloat) {
        guard settings.candidateStyle == .nova else { return }
        let blocks = novaBlocks()
        guard blocks.indices.contains(index) else { return }
        let block = blocks[index]
        let pool = input.engine?.novaBlockAltPool(start: block.start, end: block.end) ?? []
        guard !pool.isEmpty else { return }
        feedback.keyDown()
        novaSyllableSnapshot = nil
        novaStripMode = .block(index)
        let panel = rootView.novaBar
        let (alignment, widths) = novaAlignmentAndWidths()
        panel.show(blocks, landscape: rootView.landscape, openedBlock: index,
                   alignment: alignment, syllableWidths: widths)
        if let range = panel.coveredSyllables(forBlock: index), let first = range.min() {
            // 目标词块高亮黄色（与 PC 候选栏一致），其它块保持原色；编码行同步高亮覆盖音节
            panel.highlightBlock(forSyllable: first)
            rootView.strip.highlightSyllables(range)
            rootView.strip.ensureVisibleSyllable(first)
        } else {
            panel.highlightBlock(forSyllable: nil)
        }
        let strip = rootView.novaVerticalStrip
        strip.delegate = self
        strip.show(pool, anchor: rootView.novaBar.frame.minX + anchorX,
                   inset: rootView.novaBar.horizontalInset)
    }

    /// 收起竖条备选栏，恢复内联备选并清除音节 / 词块高亮
    private func dismissNovaVerticalStrip() {
        let mode = novaStripMode
        novaStripMode = nil
        novaSyllableSnapshot = nil
        rootView.novaVerticalStripIfLoaded?.close()
        rootView.strip.highlightSyllables(nil)
        if case .syllable(let index) = mode {
            // 点编码展开的竖条收起时，若引擎仍停在该音节的局部候选态，再点同音节回到整句；
            // render() 会恢复整句词块行并清除黄色高亮
            if input.view.activeSyllableIndex == index {
                input.tapSyllable(at: index)
                return
            }
            let (alignment, widths) = novaAlignmentAndWidths()
            let blocks = novaBlocks()
            let panel = rootView.novaBarIfLoaded
            panel?.show(blocks, landscape: rootView.landscape, openedBlock: nil,
                        alignment: alignment, syllableWidths: widths,
                        inlineAlts: novaInlineAlternatives(for: blocks))
            panel?.highlightBlock(forSyllable: nil)
            return
        }
        let (alignment, widths) = novaAlignmentAndWidths()
        let blocks = novaBlocks()
        let panel = rootView.novaBarIfLoaded
        panel?.show(blocks, landscape: rootView.landscape,
                    openedBlock: nil, alignment: alignment,
                    syllableWidths: widths,
                    inlineAlts: novaInlineAlternatives(for: blocks))
        panel?.highlightBlock(forSyllable: nil)
    }

    /// 点音节局部候选：面板此时画的是候选表，下标直接交给 pager 选词
    func novaPanel(_ panel: NovaCandidatePanelView, didSelectLocalCandidate index: Int) {
        guard settings.candidateStyle == .nova, input.view.activeSyllableIndex != nil,
              novaLocalCandidateIndices.indices.contains(index) else { return }
        feedback.keyDown()
        input.selectCandidate(at: novaLocalCandidateIndices[index])
    }

    func novaChoiceOverlayDidDismiss(_ overlay: NovaChoiceOverlayView) {
        novaShortAlternativesAutoOpened = false
        overlay.close()
        dismissNovaVerticalStrip()
    }

    // MARK: - 竖条备选栏（NovaVerticalAltStripDelegate）

    func novaVerticalAltStripDidDismiss(_ strip: NovaVerticalAltStripView) {
        dismissNovaVerticalStrip()
    }

    func novaVerticalAltStrip(_ strip: NovaVerticalAltStripView, didPick alt: IMECandidateAlternative,
                              alternativeIndex: Int) {
        switch novaStripMode {
        case .syllable:
            // 点编码展开的单字备选：竖条第 alternativeIndex 项对应本轮 pager 的局部候选表，
            // 选中的是该音节的单字，锁定后回到整句并保留句子其余部分。
            guard novaLocalCandidateIndices.indices.contains(alternativeIndex) else {
                dismissNovaVerticalStrip()
                return
            }
            feedback.keyDown()
            input.selectCandidate(at: novaLocalCandidateIndices[alternativeIndex])
            dismissNovaVerticalStrip()
            render()
        case .block(let blockIndex):
            let blocks = novaBlocks()
            guard blocks.indices.contains(blockIndex) else {
                dismissNovaVerticalStrip()
                return
            }
            feedback.keyDown()
            let block = blocks[blockIndex]
            guard let engineIndex = input.pager.engineIndex(at: 0) else {
                dismissNovaVerticalStrip()
                return
            }
            input.pickNovaChoice(visibleIndex: engineIndex, start: block.start, end: block.end,
                                 from: alt.from ?? block.start, text: alt.text)
            dismissNovaVerticalStrip()
            render()
        case .none:
            return
        }
    }

    func novaChoiceOverlay(_ overlay: NovaChoiceOverlayView, didPick alternativeIndex: Int,
                           candidateIndex: Int, blockIndex: Int) {
        let blocks = novaBlocks()
        guard blocks.indices.contains(blockIndex),
              blocks[blockIndex].alternatives.indices.contains(alternativeIndex) else {
            novaChoiceOverlayDidDismiss(overlay)
            return
        }
        feedback.keyDown()
        let block = blocks[blockIndex]
        let alternative = block.alternatives[alternativeIndex]
        if novaShortAlternativesAutoOpened {
            input.pickNovaChoiceAndCommit(visibleIndex: candidateIndex,
                                          start: block.start, end: block.end,
                                          from: alternative.from ?? block.start, text: alternative.text)
        } else {
            input.pickNovaChoice(visibleIndex: candidateIndex,
                                 start: block.start, end: block.end,
                                 from: alternative.from ?? block.start, text: alternative.text)
        }
        novaStripMode = nil
        novaShortAlternativesAutoOpened = false
        overlay.close()
    }
}

// MARK: - 快捷设置面板

extension KeyboardViewController: QuickSettingsPanelDelegate, LetterSwipeConfigDelegate {
    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didSelectAIMode mode: IMESettings.AIMode) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        applyAIMode(mode)
    }

    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didSelectKeyboardLayout layout: IMESettings.KeyboardLayoutMode) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        applyKeyboardLayout(layout)
    }

    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didToggle item: QuickSettingsToggle) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        applyQuickSettingToggle(item)
    }

    /// 快捷设置开关的共享实现：面板点击和上下滑 / 扇形菜单走同一条路径。
    private func applyQuickSettingToggle(_ item: QuickSettingsToggle) {
        panelNotice = nil
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        switch item {
        case .splitKeyboard:
            if settings.keyboardLayout == .nineKey {
                settings.nineKeyRightHanded.toggle()
            } else if isUnfoldedDisplay {
                settings.splitUnfoldedKeyboard.toggle()
            } else {
                // 直板机横屏（含竖屏预设）切横屏分离开关
                settings.splitLandscapeKeyboard.toggle()
            }
        case .cloudRerank:
            if !settings.cloudRerankEnabled && (!hasFullAccess || !AppGroup.hasSharedContainer || CloudChat(settings) == nil) {
                panelNotice = "请开启完全访问并在 App 配置云端模型，检查共享权限"
                render()
                return
            }
            settings.cloudRerankEnabled.toggle()
        case .idlePrediction:
            settings.portraitIdleNextWordBar.toggle()
        case .emoji:
            settings.emojiCandidates.toggle()
        case .typoCorrection:
            guard settings.keyboardLayout != .nineKey else { return }
            settings.fuzzy.typoCorrection.toggle()
        case .keyClickSound:
            settings.keyClickSound.toggle()
            if settings.keyClickSound && !hasFullAccess {
                panelNotice = "按键音需开启「允许完全访问」后生效"
            }
        case .haptics:
            settings.haptics.toggle()
            if settings.haptics && !hasFullAccess {
                panelNotice = "触感反馈需开启「允许完全访问」后生效"
            }
        case .keyPreview:
            settings.keyPreview.toggle()
            if !settings.keyPreview { rootView.preview.hide() }
        case .candidateStyle:
            settings.candidateStyle = settings.candidateStyle == .nova ? .classic : .nova
            panelNotice = "候选样式：\(settings.candidateStyle.title)"
        case .inlineAlternatives:
            settings.inlineAlternatives.toggle()
            panelNotice = settings.inlineAlternatives ? "短词备选：常显" : "短词备选：关闭"
        case .candidateProbability:
            settings.showCandidateProbability.toggle()
            panelNotice = settings.showCandidateProbability ? "候选概率：显示" : "候选概率：隐藏"
        case .pairedSymbols:
            settings.pairedSymbols.toggle()
            panelNotice = settings.pairedSymbols ? "成对符号：开启" : "成对符号：关闭"
        case .syllablePinyin:
            settings.syllableDisplay = settings.syllableDisplay == .pinyin ? .keys : .pinyin
            panelNotice = settings.syllableDisplay == .pinyin
                ? "音节栏：拼音编码"
                : "音节栏：输入编码"
        case .spaceArcFan:
            settings.spaceArcFanEnabled.toggle()
        case .toolbarQuickSettings:
            settings.toolbarQuickSettings.toggle()
        case .toolbarClipboard:
            settings.toolbarClipboard.toggle()
        case .toolbarPhrase:
            settings.toolbarPhrase.toggle()
        case .toolbarVoice:
            settings.voiceInput.toggle()
        case .memoryReadout:
            settings.showsMemoryUsage.toggle()
            syncMemoryTicker()
        }
        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        markAutoSyncDirty()
        input.apply(settings)
        feedback.configure(settings: settings, hasFullAccess: hasFullAccess)
        render()
    }

    private func toggleQuickSetting(_ item: QuickSettingsToggle) {
        feedback.keyDown()
        applyQuickSettingToggle(item)
    }

    func quickSettingsPanelDidTapOpenApp(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        // 已开启完全访问时由面板上的原生 SwiftUI Link 直接跳转 aipinyin://settings；未开启时原位提示
        panelNotice = "跳转需开启「允许完全访问」，请从主屏幕打开 AI 拼音"
        render()
    }

    func quickSettingsPanelDidTouchDownLink(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
    }

    func quickSettingsPanelDidTapAddUserWord(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        startUserWordEditing(fromSettings: true)
    }

    func quickSettingsPanelDidTapManageUserWords(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        setSettingsExpanded(false)
        endPhraseEditing()
        endUserWordEditing()
        rootView.toolPanel = .userWords
        refreshUserWordPanel()
        render()
    }

    /// 快捷面板里直接切换输入方案。先读最新设置再改这一项，避免用键盘里的旧副本盖掉 App 端改过的其它设置。
    func quickSettingsPanelDidTapScheme(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        cycleInputScheme()
    }

    func quickSettingsPanelDidTapRestartModel(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        restartNovaShortcut()
    }

    // MARK: - 字母滑动设置模式

    func quickSettingsPanelDidTapLetterSwipe(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        enterLetterSwipeConfigMode()
    }

    func letterSwipeConfigDidChangeLetter(_ letter: String) {
        // 只更新提示（面板自己已刷新 header），无需整盘 render
        _ = letter
    }

    func letterSwipeConfig(_ view: LetterSwipeConfigView, didApply map: [String: IMESettings.LetterSwipe]) {
        feedback.keyDown()
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        settings.letterSwipeMap = map
        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        markAutoSyncDirty()
        // render 会把新的 letterSwipeMap 传给键盘，字母键上滑/下滑即时生效
        render()
    }

    func letterSwipeConfigDidFinish(_ view: LetterSwipeConfigView) {
        feedback.keyDown()
        exitLetterSwipeConfigMode()
    }

    private func exitLetterSwipeConfigMode() {
        rootView.isLetterSwipeConfigMode = false
        render()
    }

    func quickSettingsPanelDidTapNovaTreeCap(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        cycleNovaTreeCap()
    }

    func quickSettingsPanelDidTapClearMemory(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        input.clearUserMemory()
        feedback.keyDown()
        panelNotice = "已清空个人记忆（系统词库不受影响）"
        render()
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) { [weak self] in
            guard let self, self.panelNotice == "已清空个人记忆（系统词库不受影响）" else { return }
            self.panelNotice = nil
            self.render()
        }
    }

    func quickSettingsPanelDidTapSync(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        enterSyncConfigMode()
    }

    // MARK: - 候选设置（候选词 / 编码字号）

    func quickSettingsPanelDidOpenCandidateSettings(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
    }

    func quickSettingsPanelDidFinishCandidateSettings(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
    }

    /// 候选设置页里调字号：即时保存并刷新键盘（键盘整体向上长高，不压缩按键高度）
    func quickSettingsPanel(_ panel: QuickSettingsPanelView,
                            didChangeCandidateFontSize candidateFontSize: Int,
                            syllableFontSize: Int) {
        panelNotice = nil
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        let candidate = IMESettings.candidateFontSizeRange.clamped(candidateFontSize)
        let syllable = IMESettings.syllableFontSizeRange.clamped(syllableFontSize)
        guard settings.candidateFontSize != candidate || settings.syllableFontSize != syllable else { return }
        settings.candidateFontSize = candidate
        settings.syllableFontSize = syllable
        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        markAutoSyncDirty()
        input.apply(settings)
        render()
        rootView.updateHeight(landscape: rootView.landscape,
                              unfolded: rootView.unfolded,
                              width: view.bounds.width)
    }

    // MARK: - 星语内联显示数量

    func quickSettingsPanelDidOpenNovaInlineSettings(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
    }

    func quickSettingsPanelDidFinishNovaInlineSettings(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
    }

    /// 星语内联数量页调整数量：即时保存；下次组字 render 即按新数量截断内联备选
    func quickSettingsPanel(_ panel: QuickSettingsPanelView,
                            didChangeNovaInlineSingle single: Int,
                            double: Int,
                            triple: Int,
                            quad: Int) {
        panelNotice = nil
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        let range = IMESettings.novaInlineTotalRange
        let s = range.clamped(single)
        let d = range.clamped(double)
        let t = range.clamped(triple)
        let q = range.clamped(quad)
        guard settings.novaInlineSingleTotal != s || settings.novaInlineDoubleTotal != d
                || settings.novaInlineTripleTotal != t || settings.novaInlineQuadTotal != q else { return }
        settings.novaInlineSingleTotal = s
        settings.novaInlineDoubleTotal = d
        settings.novaInlineTripleTotal = t
        settings.novaInlineQuadTotal = q
        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        markAutoSyncDirty()
        input.apply(settings)
        render()
    }

    // MARK: - 扇形菜单设置

    func quickSettingsPanelDidOpenSpaceArcFanSettings(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
    }

    func quickSettingsPanelDidFinishSpaceArcFanSettings(_ panel: QuickSettingsPanelView) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
    }

    /// 扇形菜单页改了十格动作或底色：即时保存；render 会把新动作表 / 不透明度下发键盘视图
    func quickSettingsPanel(_ panel: QuickSettingsPanelView,
                            didChangeSpaceArcFanActions actions: [IMESettings.SwipeAction],
                            backgroundPercent: Int) {
        panelNotice = nil
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        let fan: [IMESettings.SwipeAction]
        if actions.count == IMESettings.SwipeAction.defaultFanActions.count,
           actions.allSatisfy({ IMESettings.SwipeAction.fanOptions.contains($0) }) {
            fan = actions
        } else {
            fan = IMESettings.SwipeAction.defaultFanActions
        }
        let percent = IMESettings.spaceArcFanBackgroundRange.clamped(backgroundPercent)
        guard settings.spaceArcFanActions != fan
                || settings.spaceArcFanBackgroundPercent != percent else { return }
        settings.spaceArcFanActions = fan
        settings.spaceArcFanBackgroundPercent = percent
        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        markAutoSyncDirty()
        input.apply(settings)
        render()
    }
}

// MARK: - 分类符号面板

extension KeyboardViewController: SymbolPanelDelegate {
    func symbolPanel(_ panel: SymbolPanelView, didSelectSymbol text: String) {
        input.typeLiteral(text)
        if !isSymbolPanelLocked {
            page = traits.startPage
        }
        render()
    }

    func symbolPanel(_ panel: SymbolPanelView, didSelectCategory category: SymbolCategory) {
        symbolCategory = category
        render()
    }

    func symbolPanelDidToggleLock(_ panel: SymbolPanelView) {
        isSymbolPanelLocked.toggle()
        render()
    }

    func symbolPanelDidTapBack(_ panel: SymbolPanelView) {
        page = traits.startPage
        isSymbolPanelLocked = false
        render()
    }

    func symbolPanelDidTriggerBackspace(_ panel: SymbolPanelView) {
        input.backspace()
    }

    func symbolPanelDidTouchDown(_ panel: SymbolPanelView) {
        ensureSettingsLoaded()
        feedback.keyDown()
    }
}

// MARK: - 剪贴板面板

extension KeyboardViewController: ClipboardPanelDelegate {
    func clipboardPanel(_ panel: ClipboardPanelView, didSelect text: String) {
        // 面板只占按键区，上屏后不收起：连续粘贴几条更顺手
        insertPanelText(text)
    }

    func clipboardPanel(_ panel: ClipboardPanelView, didDelete id: UUID) {
        guard clipboardStore.remove(id: id) else { return }
        markAutoSyncDirty()
        refreshClipboardPanel()
    }

    func clipboardPanel(_ panel: ClipboardPanelView, didTogglePin id: UUID) {
        clipboardStore.togglePin(id: id)
        markAutoSyncDirty()
        refreshClipboardPanel()
    }

    func clipboardPanelDidTapClear(_ panel: ClipboardPanelView) {
        guard clipboardStore.removeAll() else { return }
        markAutoSyncDirty()
        refreshClipboardPanel()
    }

    func clipboardPanelDidRequestDismiss(_ panel: ClipboardPanelView) {
        // 页脚上滑：和再点一次工具栏剪贴板键等效，收起面板
        guard rootView.toolPanel == .clipboard else { return }
        rootView.toolPanel = nil
        render()
    }

    func clipboardPanelDidTouchDown(_ panel: ClipboardPanelView) {
        feedback.keyDown()
    }
}

// MARK: - 常用语面板

extension KeyboardViewController: PhrasePanelDelegate {
    func phrasePanel(_ panel: PhrasePanelView, didSelect phrase: Phrase) {
        // 隐私别名只影响显示，上屏仍用正文
        insertPanelText(phrase.text)
    }

    func phrasePanel(_ panel: PhrasePanelView, didDelete phrase: Phrase) {
        let phrases = PhraseStore.loadForKeyboard(overrideURL: EngineFactory.phrasesOverrideURL)
        let remaining = phrases.filter { $0.id != phrase.id }
        _ = PhraseStore.saveFromKeyboard(remaining, overrideURL: EngineFactory.phrasesOverrideURL)
        markAutoSyncDirty()
        refreshPhrasePanel()
    }

    func phrasePanel(_ panel: PhrasePanelView, didTapEdit phrase: Phrase) {
        startPhraseEditing(phrase)
    }

    func phrasePanelDidTapAdd(_ panel: PhrasePanelView) {
        startPhraseEditing(nil)
    }

    func phrasePanelDidRequestDismiss(_ panel: PhrasePanelView) {
        // 页脚上滑：和再点一次工具栏常用语键等效，收起面板
        guard rootView.toolPanel == .phrase else { return }
        rootView.toolPanel = nil
        render()
    }

    func phrasePanelDidTouchDown(_ panel: PhrasePanelView) {
        feedback.keyDown()
    }
}

// MARK: - 词条管理

extension KeyboardViewController: UserWordPanelDelegate {
    func userWordPanel(_ panel: UserWordPanelView, didSelect word: IMEUserWord) {
        // 面板不收起来，一次可以连着插几条（与常用语、剪贴板一致）
        input.commitExternalText(word.text)
        render()
    }

    func userWordPanel(_ panel: UserWordPanelView, didDelete word: IMEUserWord) {
        deleteUserWord(word)
    }

    func userWordPanelDidTapAdd(_ panel: UserWordPanelView) {
        startUserWordEditing(fromSettings: false)
    }

    func userWordPanelDidTapClose(_ panel: UserWordPanelView) {
        rootView.toolPanel = nil
        render()
    }

    func userWordPanelDidRequestDismiss(_ panel: UserWordPanelView) {
        // 页脚上滑：和点「完成」等效，收起面板
        guard rootView.toolPanel == .userWords else { return }
        rootView.toolPanel = nil
        render()
    }

    func userWordPanelDidTouchDown(_ panel: UserWordPanelView) {
        feedback.keyDown()
    }
}

// MARK: - 常用语编辑（键盘内复用自己这盘键输入）

extension KeyboardViewController {
    /// 进入编辑：把 input.output 换成假输入框，拼音解码/候选/退格/空格全走原路，只是文字落进缓冲
    private func startPhraseEditing(_ phrase: Phrase?) {
        // 宿主那边还挂着的半截拼音先落地上屏，再切通道；否则它会在切换后被写进编辑缓冲
        input.resetComposition()
        let capture = EditingBufferOutput()
        capture.onChange = { [weak self] in self?.refreshPhraseEditor() }
        phraseEditing = capture
        phraseDraftID = phrase?.id ?? UUID()
        phraseDraftText = phrase?.text ?? ""
        phraseDraftAlias = phrase?.trimmedAlias ?? ""
        phraseField = .text
        capture.replace(with: phraseDraftText)
        input.output = capture
        input.hostTextDidChange()
        rootView.isEditingPhrase = true
        // 编辑栏是 isEditingPhrase 置位时才懒加载的，这里先灌一次草稿，
        // 否则要等用户敲一下触发 onChange 才会显示已有内容
        refreshPhraseEditor()
        render()
    }

    /// 切换「编正文 / 编别名」：把当前栏写回草稿，再把另一栏装进缓冲
    private func switchPhraseField(to field: PhraseEditorBar.Field) {
        guard field != phraseField, phraseEditing != nil else { return }
        commitPhraseFieldBuffer()
        phraseField = field
        phraseEditing?.replace(with: field == .text ? phraseDraftText : phraseDraftAlias)
        input.hostTextDidChange()
        refreshPhraseEditor()
    }

    private func commitPhraseFieldBuffer() {
        guard let capture = phraseEditing else { return }
        if phraseField == .text {
            phraseDraftText = capture.text
        } else {
            phraseDraftAlias = capture.text
        }
    }

    private func refreshPhraseEditor() {
        guard rootView.isEditingPhrase, let capture = phraseEditing else { return }
        var text = phraseDraftText
        var alias = phraseDraftAlias
        if phraseField == .text {
            text = capture.text
        } else {
            alias = capture.text
        }
        rootView.phraseEditor.apply(.init(
            text: text,
            alias: alias,
            field: phraseField,
            landscape: rootView.landscape
        ))
    }

    private func savePhraseEditing() {
        guard phraseEditing != nil else { return }
        commitPhraseFieldBuffer()
        let text = phraseDraftText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        let alias = phraseDraftAlias.trimmingCharacters(in: .whitespacesAndNewlines)
        var phrases = PhraseStore.loadForKeyboard(overrideURL: EngineFactory.phrasesOverrideURL)
        let entry = Phrase(id: phraseDraftID, text: text, alias: alias.isEmpty ? nil : alias)
        if let index = phrases.firstIndex(where: { $0.id == phraseDraftID }) {
            let localOnly = phrases[index].localOnly
            phrases[index] = entry
            phrases[index].localOnly = localOnly
        } else {
            phrases.insert(entry, at: 0)
        }
        PhraseStore.saveFromKeyboard(phrases, overrideURL: EngineFactory.phrasesOverrideURL)
        markAutoSyncDirty()
        endPhraseEditing()
        refreshPhrasePanel()
        render()
    }

    private func cancelPhraseEditing() {
        guard phraseEditing != nil else { return }
        endPhraseEditing()
        refreshPhrasePanel()
        render()
    }

    /// 退出编辑：先把组合排空再换回宿主通道，否则排空时落地的在途字母会写进宿主输入框
    private func endPhraseEditing() {
        guard phraseEditing != nil else { return }
        input.resetComposition()
        phraseEditing?.onChange = nil
        phraseEditing = nil
        input.output = proxyOutput
        input.hostTextDidChange()
        rootView.isEditingPhrase = false
    }

    // MARK: - 添加词条 / 词条管理

    private func refreshUserWordPanel() {
        let engine = input.ensureEngine()
        rootView.userWordPanel.apply(.init(
            words: engine.listUserWords(),
            landscape: rootView.landscape
        ))
    }

    /// 进入「添加词条」录入。`fromSettings` 为 true 表示从快捷设置磁贴进来（结束后回快捷设置），
    /// false 表示从词条管理面板的「新增」进来（结束后回面板）。
    ///
    /// 录入期间把 `input.output` 换成编辑缓冲，复用自己这盘键输入：
    /// 编码栏走原样输入（`input.insertsRawText = true`，字母直接写进缓冲，不进中文解码）；
    /// 词栏走正常输入法（中文选候选、英文选原样候选，也可以切英文直通直接打大小写）。
    private func startUserWordEditing(fromSettings: Bool) {
        ensureSettingsLoaded()
        // 正在组合的拼音先记下来当编码预填（全拼 ni'hao → nihao；双拼按键串同样去掉分隔符），
        // 再清掉组合、切到编辑缓冲 —— 否则它会在切换后被写进编辑缓冲
        let prefill = UserWordDraft.normalizedCode(input.view.preeditText)
        input.resetComposition()
        setSettingsExpanded(false)
        endPhraseEditing()
        if fromSettings {
            rootView.toolPanel = nil
        }
        wordEditingFromSettings = fromSettings
        let capture = EditingBufferOutput()
        capture.onChange = { [weak self] in self?.handleUserWordBufferChange() }
        userWordEditing = capture
        wordDraftCode = prefill
        wordDraftWord = ""
        wordField = .code
        wordCaseMode = nil
        wordMessage = nil
        capture.replace(with: wordDraftCode)
        input.output = capture
        input.insertsRawText = true
        input.hostTextDidChange()
        rootView.isEditingUserWord = true
        // 录入栏是 isEditingUserWord 置位时才懒加载的，先灌一次预填编码，避免空白要点一下才出
        refreshUserWordEditor()
        render()
    }

    /// 切换「编编码 / 编词条」：把缓冲里那栏写回草稿，再把另一栏装进缓冲
    private func switchUserWordField(to field: UserWordEditorBar.Field) {
        guard field != wordField, userWordEditing != nil else { return }
        // 词栏里还有没选完的拼音：先按当前首选落地，别让刚敲的字母凭空消失
        if input.isComposing { _ = input.commitCompositionIfNeeded() }
        commitUserWordFieldBuffer()
        wordField = field
        userWordEditing?.replace(with: field == .code ? wordDraftCode : wordDraftWord)
        input.insertsRawText = field == .code
        wordMessage = nil
        // 换栏等于换了上文：引擎要按新的内容重排候选
        input.hostTextDidChange()
        refreshUserWordEditor()
    }

    /// 把编辑缓冲里的内容写回当前这一栏的草稿
    private func commitUserWordFieldBuffer() {
        guard let capture = userWordEditing else { return }
        if wordField == .code {
            wordDraftCode = capture.text
        } else {
            wordDraftWord = capture.text
        }
    }

    /// 编辑缓冲内容变了（打字 / 选候选 / 切栏 / 大小写转换）：按档位转换后重画录入栏
    private func handleUserWordBufferChange() {
        guard let capture = userWordEditing else { return }
        // 选了大小写档位时，新打进来的字母也按档位转换（先选 Aa 再打 github → Github）
        if wordField == .word, let mode = wordCaseMode {
            let converted = UserWordDraft.applying(mode, to: capture.text)
            if converted != capture.text {
                capture.replace(with: converted)
                return  // replace 会再触发一次 onChange，下一拍统一刷新
            }
        }
        refreshUserWordEditor()
    }

    private func refreshUserWordEditor() {
        guard rootView.isEditingUserWord, let capture = userWordEditing else { return }
        var code = wordDraftCode
        var word = wordDraftWord
        if wordField == .code {
            code = capture.text
        } else {
            word = capture.text
        }
        rootView.userWordEditor.apply(.init(
            code: code,
            word: word,
            field: wordField,
            caseMode: wordCaseMode,
            message: wordMessage,
            landscape: rootView.landscape
        ))
    }

    /// 段控件切大小写档位：整词按档位转换；之后打进来的字母也按这个档位走
    private func applyUserWordCaseMode(_ mode: UserWordDraft.CaseMode) {
        guard userWordEditing != nil else { return }
        if input.isComposing { _ = input.commitCompositionIfNeeded() }
        commitUserWordFieldBuffer()
        wordDraftWord = UserWordDraft.applying(mode, to: wordDraftWord)
        wordCaseMode = mode
        wordMessage = nil
        if wordField == .word { userWordEditing?.replace(with: wordDraftWord) }
        refreshUserWordEditor()
    }

    /// 点词条里的某个字母：只切换它自己的大小写（GitHub 这类驼峰词），段控件转为「自定义」
    private func toggleUserWordLetterCase(at index: Int) {
        guard userWordEditing != nil else { return }
        commitUserWordFieldBuffer()
        let toggled = UserWordDraft.togglingCase(wordDraftWord, at: index)
        guard toggled != wordDraftWord else { return }
        wordDraftWord = toggled
        wordCaseMode = nil
        wordMessage = nil
        if wordField == .word { userWordEditing?.replace(with: wordDraftWord) }
        refreshUserWordEditor()
    }

    private func saveUserWordEditing() {
        guard userWordEditing != nil else { return }
        // 词栏里还有没选完的拼音：先按当前首选落地再校验
        if input.isComposing { _ = input.commitCompositionIfNeeded() }
        commitUserWordFieldBuffer()
        let code = wordDraftCode.trimmingCharacters(in: .whitespacesAndNewlines)
        let word = wordDraftWord.trimmingCharacters(in: .whitespacesAndNewlines)
        if let error = UserWordDraft.validationError(code: code, word: word) {
            wordMessage = error
            refreshUserWordEditor()
            return
        }
        let engine = input.ensureEngine()
        guard engine.addUserWord(code: UserWordDraft.normalizedCode(code), text: word) else {
            wordMessage = "添加失败，请检查编码与词条"
            refreshUserWordEditor()
            return
        }
        markAutoSyncDirty()
        let fromSettings = wordEditingFromSettings
        endUserWordEditing()
        if rootView.toolPanel == .userWords {
            refreshUserWordPanel()
            render()
        } else if fromSettings {
            // 回到快捷设置，在状态行提示一句
            setSettingsExpanded(true)
            panelNotice = "已添加词条：\(word)"
            render()
        } else {
            render()
        }
    }

    private func cancelUserWordEditing() {
        guard userWordEditing != nil else { return }
        let fromSettings = wordEditingFromSettings
        endUserWordEditing()
        if rootView.toolPanel == .userWords {
            refreshUserWordPanel()
            render()
        } else if fromSettings {
            setSettingsExpanded(true)
            render()
        } else {
            render()
        }
    }

    /// 退出添加词条：**先**把组合排空再换回宿主通道，否则排空时落地的在途字母会写进宿主输入框
    private func endUserWordEditing() {
        guard userWordEditing != nil else { return }
        input.resetComposition()
        input.insertsRawText = false
        userWordEditing?.onChange = nil
        userWordEditing = nil
        wordMessage = nil
        wordEditingFromSettings = false
        input.output = proxyOutput
        // 上文重新按宿主输入框来
        input.hostTextDidChange()
        rootView.isEditingUserWord = false
    }

    private func deleteUserWord(_ word: IMEUserWord) {
        let engine = input.ensureEngine()
        guard engine.removeUserWord(code: word.code, text: word.text) else { return }
        markAutoSyncDirty()
        refreshUserWordPanel()
    }
}

// MARK: - WebDAV 同步（设置 / 常用语 / 剪贴板 / 用户词）

extension KeyboardViewController: SyncConfigViewDelegate {
    func syncConfigViewDidTapFinish(_ view: SyncConfigView, config: SyncConfig) {
        feedback.keyDown()
        saveSyncConfig(config)
        autoSyncFailureCount = 0
        autoSyncNextAllowedAt = nil
        autoSyncDirtyAt = config.autoSync ? Date() : nil
        exitSyncConfigMode()
    }

    func syncConfigView(_ view: SyncConfigView, didRequestTest config: SyncConfig) {
        feedback.keyDown()
        runSyncTest(config)
    }

    func syncConfigView(_ view: SyncConfigView, didRequestSync config: SyncConfig) {
        feedback.keyDown()
        runSyncNow(config)
    }

    // MARK: - 同步数据页：输入框编辑动作（长按菜单 / 键盘划动共用）

    private func handleSyncEditAction(_ action: SyncConfigView.EditMenuAction) {
        let panel = rootView.syncConfig
        switch action {
        case .selectAll:
            guard panel.hasActiveField else { return }
            if panel.selectAllText() {
                feedback.keyDown()
                showTransientNotice("已选中全文 \(panel.activeFieldText().count) 字，可直接输入或粘贴覆盖")
            } else {
                showTransientNotice("输入框里没有可全选的文字")
            }
        case .paste:
            guard panel.hasActiveField else { return }
            guard effectiveHasFullAccess else {
                showTransientNotice("请在系统键盘设置里开启「允许完全访问」")
                return
            }
            guard let text = UIPasteboard.general.string, !text.isEmpty else {
                showTransientNotice("剪贴板里没有文字")
                return
            }
            panel.pasteText(text)
            feedback.keyDown()
            showTransientNotice("已粘贴 \(text.count) 个字")
        case .copy:
            guard panel.hasActiveField else { return }
            guard let text = panel.copyText() else {
                showTransientNotice("输入框里没有可复制的文字")
                return
            }
            guard effectiveHasFullAccess else {
                showTransientNotice("请在系统键盘设置里开启「允许完全访问」")
                return
            }
            UIPasteboard.general.string = text
            feedback.keyDown()
            showTransientNotice("已复制 \(text.count) 个字")
        case .cut:
            guard panel.hasActiveField else { return }
            guard let text = panel.copyText() else {
                showTransientNotice("输入框里没有可剪切的文字")
                return
            }
            guard effectiveHasFullAccess else {
                showTransientNotice("请在系统键盘设置里开启「允许完全访问」")
                return
            }
            UIPasteboard.general.string = text
            _ = panel.cutText()
            feedback.keyDown()
            showTransientNotice("已剪切 \(text.count) 个字")
        }
    }

    private func enterSyncConfigMode() {
        panelNotice = nil
        ensureSettingsLoaded()
        if input.isComposing { _ = input.clearComposition() }
        setSettingsExpanded(false)
        endPhraseEditing()
        endUserWordEditing()
        rootView.toolPanel = nil
        page = .letters
        shift.reset()
        syncConfig = SyncConfig.load()
        syncBusy = false
        rootView.isSyncConfigMode = true
        rootView.syncConfig.configure(
            config: syncConfig,
            hasFullAccess: effectiveHasFullAccess,
            busy: false,
            status: syncStatusText(for: syncConfig)
        )
        rootView.updateHeight(landscape: rootView.landscape, unfolded: rootView.unfolded, width: view.bounds.width)
        render()
    }

    private func exitSyncConfigMode() {
        rootView.isSyncConfigMode = false
        rootView.updateHeight(landscape: rootView.landscape, unfolded: rootView.unfolded, width: view.bounds.width)
        render()
    }

    private func syncStatusText(for config: SyncConfig) -> String {
        if config.lastResult.isEmpty {
            return effectiveHasFullAccess
                ? "填写 https 地址、账号与同步加密口令，勾选数据后点「同步」"
                : "同步需开启「允许完全访问」；当前可先填写并保存配置"
        }
        if config.lastSyncAt > 0 {
            let formatter = DateFormatter()
            formatter.dateFormat = "MM-dd HH:mm"
            let date = Date(timeIntervalSince1970: config.lastSyncAt)
            return "上次同步 \(formatter.string(from: date)) · \(config.lastResult)"
        }
        return config.lastResult
    }

    private func saveSyncConfig(_ config: SyncConfig) {
        var value = config
        if value.lastSyncAt == 0 { value.lastSyncAt = syncConfig.lastSyncAt }
        if value.lastResult.isEmpty { value.lastResult = syncConfig.lastResult }
        value.save()
        syncConfig = value
    }

    private func updateSyncPanel(status: String, busy: Bool) {
        rootView.syncConfigIfLoaded?.setStatus(status, busy: busy)
    }

    // MARK: - 自动同步

    private func startAutoSyncTimer() {
        autoSyncTimer?.invalidate()
        autoSyncTimer = nil
        let timer = Timer(timeInterval: 5.0, repeats: true) { [weak self] _ in
            self?.autoSyncTick()
        }
        timer.tolerance = 1.0
        RunLoop.main.add(timer, forMode: .common)
        autoSyncTimer = timer
        // 呼出键盘后稍等首帧与设置加载完成，再检查一次是否需要同步
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.0) { [weak self] in
            self?.autoSyncTick()
        }
    }

    private func stopAutoSyncTimer() {
        autoSyncTimer?.invalidate()
        autoSyncTimer = nil
    }

    /// 本地常用语 / 剪贴板 / 用户词 / 设置发生变化：自动同步会在 5 秒防抖后静默执行
    private func markAutoSyncDirty() {
        guard !isApplyingSyncOutcome else { return }
        autoSyncDirtyAt = Date()
    }

    /// 打开剪贴板 / 常用语面板时立即同步一次：不等 5 秒防抖与 5 分钟周期，
    /// 面板内容会在同步完成后由 applySyncOutcome 刷新。
    private func triggerSyncOnPanelOpen() {
        guard isVisible, !appearSetupPending, !syncBusy, !autoSyncInFlight else { return }
        guard !rootView.isSyncConfigMode, !input.isComposing else { return }
        guard effectiveHasFullAccess else { return }
        let config = SyncConfig.load()
        syncConfig = config
        guard config.autoSync, config.isValid, config.hasAnyCategorySelected else { return }
        startAutoSync(config)
    }

    /// 定时检查：仅键盘可见、未在同步页、未组字、已开启完全访问且配置有效时执行。
    /// 触发条件：本地数据变化满 5 秒，或距上次成功同步满 5 分钟。
    private func autoSyncTick() {
        guard isVisible, !appearSetupPending, !syncBusy, !autoSyncInFlight else { return }
        guard !rootView.isSyncConfigMode, !input.isComposing else { return }
        guard effectiveHasFullAccess else { return }
        let config = SyncConfig.load()
        syncConfig = config
        guard config.autoSync, config.isValid, config.hasAnyCategorySelected else { return }
        let now = Date()
        if let next = autoSyncNextAllowedAt, now < next { return }
        let periodicDue: Bool
        if config.lastSyncAt <= 0 {
            periodicDue = true
        } else {
            periodicDue = now.timeIntervalSince(Date(timeIntervalSince1970: config.lastSyncAt)) >= 300
        }
        let dirtyDue: Bool
        if let dirtyAt = autoSyncDirtyAt {
            dirtyDue = now.timeIntervalSince(dirtyAt) >= 5
        } else {
            dirtyDue = false
        }
        guard periodicDue || dirtyDue else { return }
        startAutoSync(config)
    }

    private func startAutoSync(_ config: SyncConfig) {
        guard !syncBusy, !autoSyncInFlight, !input.isComposing else { return }
        ensureSettingsLoaded()
        let engine = input.ensureEngine()
        let snapshot = SyncLocalSnapshot(
            settings: settings,
            phrases: PhraseStore.loadForKeyboard(overrideURL: EngineFactory.phrasesOverrideURL),
            clipboard: clipboardStore.entries,
            userWords: engine.listUserWords()
        )
        let state = SyncState.load()
        autoSyncInFlight = true
        autoSyncDirtyAt = nil
        DispatchQueue.global(qos: .utility).async {
            let result = SyncEngine.sync(config: config, snapshot: snapshot, state: state)
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.autoSyncInFlight = false
                switch result {
                case .success(let outcome):
                    self.applySyncOutcome(outcome)
                    outcome.state.save()
                    var updated = SyncConfig.load()
                    updated.lastSyncAt = Date().timeIntervalSince1970
                    updated.lastResult = outcome.summary
                    updated.save()
                    self.syncConfig = updated
                    self.autoSyncFailureCount = 0
                    self.autoSyncNextAllowedAt = nil
                    self.rootView.syncConfigIfLoaded?.setStatus(outcome.summary, busy: false)
                    self.render()
                case .failure(let error):
                    var updated = SyncConfig.load()
                    updated.lastResult = "同步失败：\(error.message)"
                    updated.save()
                    self.syncConfig = updated
                    self.autoSyncFailureCount += 1
                    let delays: [TimeInterval] = [60, 120, 300, 600]
                    let delay = delays[min(self.autoSyncFailureCount, delays.count) - 1]
                    self.autoSyncNextAllowedAt = Date().addingTimeInterval(delay)
                    self.rootView.syncConfigIfLoaded?.setStatus(error.message, busy: false)
                }
            }
        }
    }

    private func runSyncTest(_ config: SyncConfig) {
        let value = config
        guard value.isValid else {
            updateSyncPanel(status: "请填写 https WebDAV 地址、账号和同步加密口令", busy: false)
            return
        }
        guard effectiveHasFullAccess else {
            updateSyncPanel(status: "同步需开启「允许完全访问」", busy: false)
            return
        }
        guard !syncBusy, !autoSyncInFlight else { return }
        saveSyncConfig(value)
        syncBusy = true
        updateSyncPanel(status: "正在测试连接…", busy: true)
        DispatchQueue.global(qos: .userInitiated).async {
            let result = SyncEngine.testConnection(value)
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.syncBusy = false
                switch result {
                case .success:
                    self.updateSyncPanel(status: "连接成功，可以开始同步", busy: false)
                case .failure(let error):
                    self.updateSyncPanel(status: error.message, busy: false)
                }
            }
        }
    }

    private func runSyncNow(_ config: SyncConfig) {
        let value = config
        guard value.isValid else {
            updateSyncPanel(status: "请填写 https WebDAV 地址、账号和同步加密口令", busy: false)
            return
        }
        guard effectiveHasFullAccess else {
            updateSyncPanel(status: "同步需开启「允许完全访问」", busy: false)
            return
        }
        guard value.hasAnyCategorySelected else {
            updateSyncPanel(status: "请至少勾选一项要同步的数据", busy: false)
            return
        }
        guard !syncBusy, !autoSyncInFlight else { return }
        saveSyncConfig(value)
        ensureSettingsLoaded()
        if input.isComposing { _ = input.clearComposition() }
        let engine = input.ensureEngine()
        let snapshot = SyncLocalSnapshot(
            settings: settings,
            phrases: PhraseStore.loadForKeyboard(overrideURL: EngineFactory.phrasesOverrideURL),
            clipboard: clipboardStore.entries,
            userWords: engine.listUserWords()
        )
        let state = SyncState.load()
        syncBusy = true
        updateSyncPanel(status: "正在同步…", busy: true)
        DispatchQueue.global(qos: .userInitiated).async {
            let result = SyncEngine.sync(config: value, snapshot: snapshot, state: state)
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.syncBusy = false
                switch result {
                case .success(let outcome):
                    self.applySyncOutcome(outcome)
                    outcome.state.save()
                    var updated = value
                    updated.lastSyncAt = Date().timeIntervalSince1970
                    updated.lastResult = outcome.summary
                    updated.save()
                    self.syncConfig = updated
                    self.autoSyncDirtyAt = nil
                    self.autoSyncFailureCount = 0
                    self.autoSyncNextAllowedAt = nil
                    self.updateSyncPanel(status: outcome.summary, busy: false)
                    self.render()
                case .failure(let error):
                    var updated = value
                    updated.lastResult = "同步失败：\(error.message)"
                    updated.save()
                    self.syncConfig = updated
                    self.autoSyncFailureCount += 1
                    let delays: [TimeInterval] = [60, 120, 300, 600]
                    let delay = delays[min(self.autoSyncFailureCount, delays.count) - 1]
                    self.autoSyncNextAllowedAt = Date().addingTimeInterval(delay)
                    self.updateSyncPanel(status: error.message, busy: false)
                }
            }
        }
    }

    private func applySyncOutcome(_ outcome: SyncOutcome) {
        isApplyingSyncOutcome = true
        defer { isApplyingSyncOutcome = false }
        if let newSettings = outcome.settings {
            settings = newSettings
            settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
            input.apply(settings)
            input.ensureEngine()
            ai.apply(settings)
            feedback.configure(settings: settings, hasFullAccess: hasFullAccess)
        }
        if let phrases = outcome.phrases {
            _ = PhraseStore.saveFromKeyboard(phrases, overrideURL: EngineFactory.phrasesOverrideURL)
            if rootView.toolPanel == .phrase { refreshPhrasePanel() }
        }
        if let clipboard = outcome.clipboard {
            clipboardStore.replaceEntries(clipboard)
            if rootView.toolPanel == .clipboard { refreshClipboardPanel() }
        }
        if !outcome.userWordsToAdd.isEmpty || !outcome.userWordsToRemove.isEmpty {
            let engine = input.ensureEngine()
            for word in outcome.userWordsToRemove {
                _ = engine.removeUserWord(code: word.code, text: word.text)
            }
            for word in outcome.userWordsToAdd {
                _ = engine.addUserWord(code: word.code, text: word.text)
            }
            if rootView.toolPanel == .userWords { refreshUserWordPanel() }
        }
    }
}
