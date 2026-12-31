import UIKit
import os

/// 键盘扩展的入口。
///
/// 启动顺序：loadView 只建轻量视图 → 第一次画键之前读设置（见 render），首帧就按设置画 →
/// viewWillAppear 重读设置、按输入框类型定模式；
/// 引擎已存在时，词库换了（App 刚下完完整词库）就丢掉旧引擎，否则重新读入被别的进程改过的个人词库 →
/// viewDidAppear 之后的下一拍才创建引擎、接 AI（Apple 模型预热或本地模型加载）。
/// 加载慢的键盘会被宿主杀掉，所以 viewDidLoad 里不做任何重活。
final class KeyboardViewController: UIInputViewController {
    private let input = InputController(makeEngine: { EngineFactory.makeEngine(source: $0) },
                                        currentLexicon: { EngineFactory.lexiconSource() },
                                        currentTrigramLM: { EngineFactory.trigramLMURL() })
    /// AI 控制器与暂存快照均按需懒创建：控制器 `init` / `loadView` / 冷启动 `viewWillAppear` 阶段不为它们触碰
    /// `LocalModelCoordinator.shared`、`AppleChoiceModel` 或磁盘路径
    private var aiStorage: AIController?
    private var ai: AIController {
        if let existing = aiStorage { return existing }
        let created = AIController()
        created.onStatusChange = { [weak self, weak created] status in
            guard let self, let created else { return }
            let loadedNow = created.localLoader.state == .loaded
            let loadedChanged = loadedNow != self.localModelWasLoaded
            self.localModelWasLoaded = loadedNow
            self.aiStatus = status
            if loadedChanged {
                if self.input.isComposing, loadedNow {
                    self.input.requestAIRefresh()
                } else if !self.input.isComposing {
                    self.input.invalidateIdlePredictions()
                }
            }
            self.render()
        }
        aiStorage = created
        return created
    }

    private var voiceStorage: VoiceInputController?
    private lazy var voicePolisher: VoicePolishing = FallbackVoicePolisher(
        apple: AppleVoicePolisher(),
        local: LocalLLMVoicePolisher(
            preferredModelID: { [weak self] in self?.settings.localModelID },
            recognizerInProcess: { [weak self] in self?.settings.voiceASRMode != .apple }
        )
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
            canKeepModel: { [weak self] in
                self?.aiStorage?.localLoader.hasRoomWhileSpeaking() ?? true
            },
            vocabulary: { [weak self] in
                guard let self else { return [] }
                let engine = self.input.ensureEngine()
                _ = engine.reloadUserDictionaryIfChanged()
                return engine.voiceVocabulary(limit: 100)
            },
            correct: { [weak self] text in
                guard let self else { return text }
                let engine = self.input.ensureEngine()
                return engine.correctVoiceTranscript(text)
            },
            polisher: voicePolisher,
            polishEnabled: { [weak self] in
                self?.settings.voicePolish ?? false
            },
            asrMode: { [weak self] in
                self?.settings.voiceASRMode ?? .apple
            }
        )
        created.onChange = { [weak self] in
            guard let self else { return }
            self.render()
            if self.voiceStorage?.isActive == false && self.isVisible {
                self.aiStorage?.restoreLocalModelIfYielded()
            }
        }
        created.onLevel = { [weak self] level in self?.rootView.voicePanelIfLoaded?.setLevel(level) }
        created.onCommit = { [weak self] text, original in
            guard let self else { return }
            if let original, !original.isEmpty, original != text {
                self.pendingVoiceOriginal = (committed: text, original: original)
            } else {
                self.pendingVoiceOriginal = nil
            }
            // 新说的一段写进了这个输入框：开始说话时这里认得出的、还留着的那些不再给（它们只由「恢复语音」接回）。
            // 从「恢复语音」接回来的一段上屏时这个集合是空的：用户刚用过按钮，别的留着的照常给
            self.declinedHeldVoice.formUnion(self.declinesOnCommit)
            self.declinesOnCommit = []
            self.input.commitVoiceTranscript(text)
            if self.isVisible {
                self.aiStorage?.restoreLocalModelIfYielded()
            }
            self.render()
        }
        created.onNotice = { [weak self] note in
            self?.showTemporaryNotice(note)
        }
        voiceStorage = created
        return created
    }

    /// 词库没装好、词库或本地模型有新版时的提示。要看磁盘，所以不在 render() 里算，只在 refreshNotice() 里更新
    private var notice: KeyboardNotice?
    private var noticeLinkTask: Task<Void, Never>?

    private var temporaryNotice: String?
    private var temporaryNoticeClearTask: Task<Void, Never>?
    /// 刚刚通过语音整理上屏的文本与整理前原文；仅在下一次输入/切换输入框/点击还原前保留，供工具栏一键还原
    private var pendingVoiceOriginal: (committed: String, original: String)? {
        didSet {
            voiceOriginalDisturbed = false
            voiceOriginalSetAt = ProcessInfo.processInfo.systemUptime
        }
    }
    /// 上屏以后宿主那边动过文字或光标，而且当时光标前读不到完整的那段上屏文字。
    /// 长文只读得到末尾一段，前半段有没有被改过看不出来，所以这之后不再只凭末尾还原
    private var voiceOriginalDisturbed = false
    private var voiceOriginalSetAt: TimeInterval = 0
    /// 有的宿主会把键盘自己写的字也报一遍，而且先报一次旧的上下文：刚上屏的这段时间里的通知不算
    private static let voiceOriginalEchoWindow: TimeInterval = 0.5

    /// 宿主报告同一个输入框里文字或光标变了
    private func noteHostChangeForVoiceOriginal() {
        guard let pending = pendingVoiceOriginal, !voiceOriginalDisturbed,
              ProcessInfo.processInfo.systemUptime - voiceOriginalSetAt > Self.voiceOriginalEchoWindow else { return }
        // 这里不认「只对得上末尾」：看不见的前半段可能就是这次改的
        if VoiceOriginalRestore.deletionCount(
            committed: pending.committed,
            contextBefore: textDocumentProxy.documentContextBeforeInput,
            allowPartial: false
        ) == nil {
            voiceOriginalDisturbed = true
        }
    }

    private func restorePendingVoiceOriginal() {
        guard let pending = pendingVoiceOriginal else { return }
        let disturbed = voiceOriginalDisturbed
        pendingVoiceOriginal = nil
        feedback.keyDown()
        let proxy = textDocumentProxy
        guard let deletions = VoiceOriginalRestore.deletionCount(
            committed: pending.committed,
            contextBefore: proxy.documentContextBeforeInput,
            allowPartial: !disturbed
        ) else {
            showTemporaryNotice("内容已变化，无法还原原文")
            return
        }
        for _ in 0..<deletions {
            proxy.deleteBackward()
        }
        proxy.insertText(pending.original)
        input.hostTextDidChange()
        showTemporaryNotice("已还原语音原文")
    }

    /// 这次语音开始时输入框的样子：收起或换输入框时，文字记在它名下
    private var voiceAnchor: HeldDictations.Anchor?
    /// 现在这个输入框认得出的、留着没上屏的语音（render 时更新）
    private var matchingHeldVoice: UUID?
    /// 给过「恢复语音」，用户却在这个输入框里另外写了字或重新说了一段：换输入框之前不再给。
    /// 文字不删：空输入框之间分不清，这里未必是当初说话的那个；留到过期，回到原来的输入框还能恢复
    private var declinedHeldVoice: Set<UUID> = []

    private func currentAnchor() -> HeldDictations.Anchor {
        HeldDictations.Anchor(documentID: documentID ?? currentDocumentID, traits: currentTraits(),
                              contextBefore: textDocumentProxy.documentContextBeforeInput)
    }

    /// 新说的一段开始时，这个输入框里认得出的那些留着的语音；这一段上屏以后它们在这里不再给。
    /// 开始时就记下：说话途中光标可能移走，到上屏时已经认不出来了
    private var declinesOnCommit: Set<UUID> = []

    private func beginVoice() {
        let anchor = currentAnchor()
        voiceAnchor = anchor
        declinesOnCommit = HeldDictations.shared.isEmpty ? [] : Set(HeldDictations.shared.matches(anchor))
        // 按钮上正给着的那一条也算：用户看见了它，却另说一段
        if let id = matchingHeldVoice { declinesOnCommit.insert(id) }
        voice.begin(hasFullAccess: effectiveHasFullAccess)
    }

    /// 结束语音，没上屏的文字记在开始说话的那个输入框名下。还没识别完的在后台收完再记，下一段语音另建控制器
    private func holdVoice() {
        guard let voice = voiceStorage else { return }
        let anchor = voiceAnchor
        voiceAnchor = nil
        guard voice.isActive else {
            voice.cancel()
            return
        }
        let place = anchor ?? currentAnchor()
        if voice.handOver({ HeldDictations.shared.hold($0, at: place) }) { voiceStorage = nil }
    }

    /// 刚留下一段语音：这里认得出就给「恢复语音」，认不出（多半是说着话换了输入框）就告诉用户它还在
    private func dictationWasHeld(_ id: UUID) {
        guard isVisible, !appearSetupPending, voiceStorage?.isActive != true else { return }
        render()
        if matchingHeldVoice != id { showTemporaryNotice("语音已保留，回到原输入框可恢复") }
    }

    /// 打开语音面板，放回留着的文字，不录音
    private func restoreHeldVoice() {
        guard let id = matchingHeldVoice, let held = HeldDictations.shared.take(id) else {
            matchingHeldVoice = nil
            showTemporaryNotice("语音内容已过期")
            return
        }
        matchingHeldVoice = nil
        pendingVoiceOriginal = nil
        temporaryNotice = nil
        temporaryNoticeClearTask?.cancel()
        setSettingsExpanded(false)
        declinesOnCommit = []
        // 这里未必是当初说话的输入框（只是看上去一样）。光标前的文字仍按原来那段记：
        // 用户看了一眼、没点完成就去了别的输入框的话，回到原来的输入框还认得出来
        let anchor = held.anchor.carried(to: currentAnchor())
        voiceAnchor = anchor
        voice.restore(held.text)
    }

    /// 这个输入框里认得出的、还留着的语音，换输入框或收起键盘之前不再给
    private func declineHeldVoiceHere() {
        guard !HeldDictations.shared.isEmpty else { return }
        declinedHeldVoice.formUnion(HeldDictations.shared.matches(currentAnchor()))
    }

    /// 用户在给出「恢复语音」的输入框里另外写了字：这个输入框里不再给了
    private func declineHeldVoice() {
        guard let id = matchingHeldVoice else { return }
        // 给出的这一条本身先记上：写字之前键盘可能已经改了光标前的字（句号改成点），那时按文字已经认不出它
        declinedHeldVoice.insert(id)
        declineHeldVoiceHere()
        matchingHeldVoice = nil
        // 英文字母和标点上屏后不会刷新界面：等这个字写进去再刷新一次，把按钮和「有语音未上屏」收掉
        DispatchQueue.main.async { [weak self] in
            guard let self, self.isViewLoaded else { return }
            self.render()
        }
    }

    private func showTemporaryNotice(_ note: String) {
        temporaryNotice = note
        temporaryNoticeClearTask?.cancel()
        temporaryNoticeClearTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(3.5))
            guard let self, !Task.isCancelled else { return }
            self.temporaryNotice = nil
            self.render()
        }
        render()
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
    private var panelNotice: String?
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
        rootView.onCreateSettingsPanel = { [weak self] panel in
            guard let self else { return }
            panel.delegate = self
            panel.installLinkHosts(in: self)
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
                self.pendingVoiceOriginal = nil
                self.temporaryNotice = nil
                self.temporaryNoticeClearTask?.cancel()
                self.beginVoice()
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
        rootView.toolbar.onRestoreOriginal = { [weak self] in
            self?.restorePendingVoiceOriginal()
        }
        rootView.toolbar.onUndoDeletion = { [weak self] in
            guard let self else { return }
            self.ensureSettingsLoaded()
            self.feedback.keyDown()
            self.input.acceptUndoOffer()
            self.render()
        }
        rootView.toolbar.onRestoreHeldVoice = { [weak self] in
            guard let self else { return }
            self.ensureSettingsLoaded()
            self.feedback.keyDown()
            self.restoreHeldVoice()
            self.render()
        }
        rootView.toolbar.onToggleVoice = { [weak self] in
            guard let self else { return }
            self.ensureSettingsLoaded()
            self.feedback.keyDown()
            if self.voiceStorage?.isActive == true {
                self.voiceStorage?.finish()
            } else {
                self.pendingVoiceOriginal = nil
                self.setSettingsExpanded(false)
                self.temporaryNotice = nil
                self.temporaryNoticeClearTask?.cancel()
                // 留着的语音只由「恢复语音」按钮接回：这里未必是当初说话的输入框，不能把它并进新说的话里。
                // 这里也不收掉按钮：新的这段没说成（启动失败、没说话、取消）的话，按钮还在；说成了，上屏时才收
                self.beginVoice()
            }
            self.render()
        }
        rootView.toolbar.onToggleSplit = { [weak self] in
            guard let self else { return }
            self.ensureSettingsLoaded()
            self.feedback.keyDown()
            self.settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
            if self.input.isT9ModeActive {
                self.settings.nineKeyRightHanded.toggle()
            } else {
                self.settings.splitUnfoldedKeyboard.toggle()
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
            self.pendingVoiceOriginal = nil
            self.input.commitIdlePrediction(word)
        }
        rootView.toolbar.onIdlePredictionTouchChanged = { [weak self] touching in
            if touching {
                self?.input.beginIdlePredictionTouch()
            } else {
                self?.input.endIdlePredictionTouch()
            }
        }
        rootView.toolbar.onCreateNoticeBar = { [weak self] bar in
            bar.onTouchDown = { self?.feedback.keyDown() }
            bar.onTap = { self?.showTemporaryNotice("请从主屏幕打开「AI 拼音」") }
            bar.onClose = {
                guard let self else { return }
                self.feedback.keyDown()
                self.notice?.dismiss(at: EngineFactory.dismissedUpdatesURL)
                self.refreshNotice()
                self.render()
            }
        }

        rootView.registerForTraitChanges([UITraitUserInterfaceStyle.self]) { [weak self] (_: KeyboardRootView, _: UITraitCollection) in
            guard let self else { return }
            KeyboardTrace.event("style.changed", "\(self.styleSummary) visible=\(self.isVisible)")
        }
        registerForTraitChanges([UITraitHorizontalSizeClass.self, UITraitVerticalSizeClass.self]) { (self: Self, _) in
            guard self.isViewLoaded else { return }
            let landscape = self.traitCollection.verticalSizeClass == .compact
            let unfolded = self.isUnfoldedDisplay
            self.rootView.landscape = landscape
            self.rootView.unfolded = unfolded
            self.rootView.updateHeight(landscape: landscape, unfolded: unfolded, width: self.view.bounds.width)
            self.render()
        }

        let output = ProxyTextOutput(controller: self)
        output.willInsert = { [weak self] in self?.declineHeldVoice() }
        input.output = output
        input.onChange = { [weak self] in self?.render() }
        input.onNotice = { [weak self] in self?.showTemporaryNotice($0) }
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
                    // 停止录音、留下文字
                    self.voiceStorage?.hostWillResignActive()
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
            },
            center.addObserver(forName: HeldDictations.didHold, object: nil, queue: .main) { [weak self] note in
                guard let id = note.object as? UUID else { return }
                MainActor.assumeIsolated { self?.dictationWasHeld(id) }
            }
        ]

        // 键盘高度由根视图里的内容约束决定；键位等第一次排布（viewWillLayoutSubviews）时再建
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

    private func reloadSettings() {
        let oldAIMode = settings.aiMode
        let oldLocalModelID = settings.localModelID
        let start = KeyboardTrace.now
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL, hasFullAccess: effectiveHasFullAccess)
        KeyboardTrace.event("settings.read", "\(KeyboardTrace.ms(since: start))ms")
        #if DEBUG && targetEnvironment(simulator)
        if let marker = AppGroup.debugSimulateUnfoldedURL {
            simulatedUnfolded = FileManager.default.fileExists(atPath: marker.path)
        } else {
            simulatedUnfolded = false
        }
        #endif
        hasLoadedSettings = true
        input.apply(settings)
        if oldAIMode != settings.aiMode || oldLocalModelID != settings.localModelID {
            input.invalidateIdlePredictions()
        }
        feedback.configure(settings: settings, hasFullAccess: hasFullAccess)
    }

    private func ensureSettingsLoaded() {
        if !hasLoadedSettings {
            reloadSettings()
        }
    }

    private func hostDidBecomeActive() {
        guard isViewLoaded else { return }
        if currentDocumentID != nil, currentDocumentID != documentID {
            syncField(policy: appearSetupPending ? .deferAll : (isVisible ? .immediate : .deferAll))
        } else {
            // 下拉控制中心等回到同一个输入框：这次中断已经结束，之后从 A 直接点到 B 时仍要排除 A
            hostInterrupted = false
        }
        // 只有「键盘原本可见、经历过 willResignActive 且未重走 viewWillAppear」时才在这里补做设置与模型恢复；
        // 正常呼出滑入动画尾声迟到的 DidBecomeActive 不重复读盘或重置冷加载倒计时
        guard isVisible, !appearSetupPending else { return }
        guard resignedWhileVisible else {
            // 有留着的语音：宿主恢复以后再认一次输入框，不用等按键才出现「恢复语音」
            if !HeldDictations.shared.isEmpty { render() }
            return
        }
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
        refreshNotice()
        ai.apply(settings, deferColdLocalLoad: deferColdLocalLoad)
        input.ensureEngine()
        if settings.aiMode != .off {
            if input.isComposing {
                input.requestAIRefresh()
            } else {
                input.invalidateIdlePredictions()
            }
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
            refreshNotice()
            input.keyboardWillAppear()
            syncField(policy: .exactOnlyDeferFallback)
        } else {
            // 冷呼出（引擎还没建）：首帧前不建引擎、不向宿主要文字，没打完的拼音等首帧之后再恢复。
            // 设置要重读：同一个控制器可能是收起以后又出现，这期间 App 里可能改过
            reloadSettings()
            syncField(policy: .deferAll)
        }
        KeyboardTrace.event("appear.willDone",
                            "\(KeyboardTrace.ms(since: appearStartedAt))ms sinceSpawn=\(KeyboardTrace.sinceProcessSpawnMs)ms")
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        isVisible = true
        didRegisterWithCoordinator = true
        KeyboardTrace.event("appear.did",
                            "+\(KeyboardTrace.ms(since: appearStartedAt))ms sinceSpawn=\(KeyboardTrace.sinceProcessSpawnMs)ms \(styleSummary)")
        LocalModelCoordinator.shared.controllerWillAppear(ObjectIdentifier(self))

        if currentDocumentID != nil, currentDocumentID != documentID {
            syncField(policy: input.engine != nil ? .exactOnlyDeferFallback : .deferAll)
        }
        // 屏幕底边的系统手势会推迟最下一行键的 touchesBegan
        view.window?.gestureRecognizers?.forEach { $0.delaysTouchesBegan = false }
        DispatchQueue.main.async { [weak self] in
            guard let self, self.isVisible else { return }
            self.appearSetupPending = false
            let postureChanged = self.rootView.unfolded != self.isUnfoldedDisplay
            if postureChanged {
                self.rootView.unfolded = self.isUnfoldedDisplay
            }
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
                || self.settings.portraitIdleNextWordBar
                || self.notice != nil
                || !HeldDictations.shared.isEmpty {
                self.render()
            }
            if self.pendingCompositions.mayHaveEntries {
                self.pendingCompositions.purgeExpired()
            }
            let loaderState = self.aiStorage?.localLoader.state ?? .idle
            KeyboardTrace.event(
                "appear.ready",
                "+\(KeyboardTrace.ms(since: self.appearStartedAt))ms engine=\(engineMs)ms ai=\(self.settings.aiMode.rawValue) model=\(loaderState)"
            )
        }
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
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
                    aiRoute: diagnosticsAIRouteLabel,
                    memory: KeyboardTrace.memory
                )
            )
        }
        isVisible = false
        appearSetupPending = false
        resignedWhileVisible = false
        hostInterrupted = true
        pendingVoiceOriginal = nil
        holdVoice()
        declinedHeldVoice = []
        rootView.keyboard.cancelActiveTouches()
        saveCurrentComposition()
        pendingDeferredRestore = nil
        documentID = nil
        hadActiveComposition = false
        input.resetComposition()
        input.forgetDeletions()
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
        let nineKey = input.isT9ModeActive
        let unfoldedNineKey = unfolded && !landscape && nineKey
        let split = unfolded && !nineKey && settings.splitUnfoldedKeyboard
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
        // 面板开着时不能放：releaseSession() 会取消语音，丢掉还没上屏的文字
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
            hostInterrupted = true
            saveCurrentComposition()
            return
        }
        if newID != documentID || currentTraits() != traits {
            // 换了输入框（或同一输入框在消失后重新获得焦点）：首帧前或异步收尾未完时不抢做磁盘/XPC
            let policy: RestorePolicy = (!isVisible || appearSetupPending) ? .deferAll : .immediate
            syncField(policy: policy)
        } else if input.isLookingBack {
            // 键盘自己为了看前面还有什么字移了一下光标，马上移回来：别的都不用跟着变
            input.hostTextDidChange()
        } else {
            hostInterrupted = false
            // 说话时用户移动了光标或改了字：留下文字时按新的位置记。
            // 光标前还是以原来记下的那段结尾的不动：宿主只是又报了一遍，或者这段文字是从「恢复语音」接回来的、
            // 原本记在看上去一样的另一个输入框名下（见 restoreHeldVoice）
            if isVisible, !resignedWhileVisible, let origin = voiceAnchor, voiceStorage?.isActive == true {
                let now = origin.carried(to: currentAnchor())
                if now != origin {
                    voiceAnchor = now
                }
            }
            noteHostChangeForVoiceOriginal()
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

    /// 诊断用：键盘现在是深是浅，以及输入框自己报的要求。两者会不一致，以前者为准（原因见 `KeyboardTheme`）
    private var styleSummary: String {
        let shown = rootView.traitCollection.userInterfaceStyle == .dark ? "dark" : "light"
        let field = textDocumentProxy.keyboardAppearance == .dark ? "dark" : "light"
        return "style=\(shown) field=\(field)"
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

    private func syncField(policy: RestorePolicy = .immediate) {
        pendingVoiceOriginal = nil
        let newID = currentDocumentID
        // 只有确实换了输入框才结束语音；同一个输入框只是属性变了，或之前还不知道标识，接着说
        if documentID != nil, newID != documentID { holdVoice() }
        if newID != documentID { declinedHeldVoice = [] }
        // 语音面板开着时不恢复拼音，否则面板被盖住而麦克风还开着；留到下一次按字母键
        let policy = voiceStorage?.isActive == true ? RestorePolicy.deferAll : policy
        pendingDeferredRestore = nil
        let previousDocID = documentID
        let wasInterrupted = hostInterrupted
        hostInterrupted = false
        saveCurrentComposition()

        let newTraits = currentTraits()
        traits = newTraits
        // 语音还在继续：以后要认回的是属性变了以后的这个输入框
        voiceAnchor?.documentID = newID
        voiceAnchor?.traits = newTraits
        // 先把 documentID 置空，避免 beginField 内部 resetComposition 触发 render 时误删即将接管的记录
        documentID = nil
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
        // 画什么键由设置决定（九宫格、双拼、上划小字、分离键盘），所以先读好再画：手机上多为 1 毫秒。
        // 先按默认设置画、读完再换的话，键帽会闪一下，换键时正按着的那一下也会作废
        ensureSettingsLoaded()
        let composing = input.isComposing
        let chinese = input.isChineseMode
        let landscape = rootView.landscape
        let unfolded = rootView.unfolded
        let nineKey = input.isT9ModeActive
        let unfoldedNineKey = unfolded && !landscape && nineKey
        let split = unfolded && !nineKey && settings.splitUnfoldedKeyboard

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

        // 展开态的九宫格只占半边：切中英时按键区要换位置，而位置要到下一次布局才生效
        let keypadMoves = rootView.unfoldedNineKey != unfoldedNineKey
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
        config.shuangpin = chinese && settings.shuangpinHints ? settings.activeShuangpinScheme : nil
        config.swipeUpSymbols = settings.swipeUpSymbols
        config.deleteGestures = settings.deleteKeyGestures
        config.isComposing = composing
        rootView.keyboard.apply(config)
        // 新的键面先按旧位置排了一遍：当场布局，免得这一拍里落下的手指按错键
        if keypadMoves { rootView.layoutIfNeeded() }

        rootView.isComposing = composing
        if composing {
            hadActiveComposition = true
            if rootView.isSettingsExpanded {
                setSettingsExpanded(false)
            }
            let pager = input.pager
            rootView.strip.show(CompositionModel(view: input.view), landscape: landscape, prominent: unfoldedNineKey)
            if !unfoldedNineKey {
                rootView.bar.show(pager.candidates, batch: input.candidateBatch, hasMore: pager.hasMore, landscape: landscape)
                if rootView.isGridExpanded {
                    rootView.grid.show(pager.candidates, batch: input.candidateBatch, hasMore: pager.hasMore, landscape: landscape)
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
        var status = aiStatus.isEmpty ? mode : "\(mode) · \(aiStatus)"
        if let vNote = temporaryNotice, !composing { status = vNote }
        if rootView.keyboard.isTrackpadActive {
            status = "左右滑动移动光标"
        }
        // 要向宿主读光标前的文字：没有留着的语音时不读，键盘出现的首帧之前也不读
        matchingHeldVoice = voiceStorage?.isActive == true || HeldDictations.shared.isEmpty || !isVisible || appearSetupPending
            ? nil
            : HeldDictations.shared.match(currentAnchor(), excluding: declinedHeldVoice)
        let voiceActive = voiceStorage?.isActive == true && !composing
        rootView.isVoiceActive = voiceActive
        if voiceActive, let vc = voiceStorage {
            status = "语音输入中"
            let panel = rootView.voicePanel
            panel.apply(.init(
                phase: vc.phase,
                transcript: vc.transcript,
                landscape: landscape,
                asrMode: vc.activeASRMode,
                elapsedSeconds: vc.elapsedSeconds,
                secondsLeft: vc.secondsLeft
            ))
            if let cap = vc.captureView, cap.superview !== panel.captureContainer {
                cap.removeFromSuperview()
                cap.frame = panel.captureContainer.bounds
                panel.captureContainer.addSubview(cap)
                rootView.layoutIfNeeded()
            }
        }
        let showSettings = !composing && !voiceActive && rootView.isSettingsExpanded
        let showSymbols = page == .symbols
        let canOfferPill = !composing
            && !voiceActive
            && !showSettings
            && !showSymbols
            && !rootView.keyboard.isTrackpadActive
        let canRestoreVoiceOriginal = canOfferPill && pendingVoiceOriginal != nil
        let undoOffer = canOfferPill && !canRestoreVoiceOriginal ? input.undoOffer : nil
        let canOfferHeldVoice = canOfferPill && !canRestoreVoiceOriginal && undoOffer == nil && matchingHeldVoice != nil
        if canRestoreVoiceOriginal && temporaryNotice == nil {
            status = settings.voicePolish ? "已整理语音" : "已按个人词库更正"
        } else if let undoOffer, temporaryNotice == nil {
            switch undoOffer {
            case .clearedPinyin: status = "已清空拼音"
            case .clearedText: status = "已清空"
            case .deleted(let count): status = "已删除 \(count) 字"
            }
        } else if canOfferHeldVoice && temporaryNotice == nil {
            status = "有语音未上屏"
        }
        #if DEBUG
        status += Self.memoryStatus
        #endif
        rootView.toolbar.setStatus(status)
        rootView.toolbar.setRestoreOriginalVisible(canRestoreVoiceOriginal)
        rootView.toolbar.setUndoDeletionVisible(undoOffer != nil)
        rootView.toolbar.setHeldVoiceVisible(canOfferHeldVoice)
        rootView.toolbar.setVoiceControl(visible: settings.voiceInput && !composing, active: voiceActive)
        let unfoldedAccessory: IdleToolbarView.UnfoldedAccessory
        if !unfolded {
            unfoldedAccessory = .hidden
        } else if nineKey {
            unfoldedAccessory = .nineKeyHandedness(rightHanded: settings.nineKeyRightHanded)
        } else {
            unfoldedAccessory = .splitKeyboard(isSplit: split)
        }
        rootView.toolbar.setUnfoldedAccessory(unfoldedAccessory)
        rootView.toolbar.setPanelOpen(showSettings, notice: panelNotice)
        if showSettings {
            rootView.settingsPanel.apply(makeSettingsPanelState(landscape: landscape, isUnfolded: unfolded))
        }
        // 顶栏中间一次只放一样：临时消息、提示、下一词联想、状态文字，前面的优先
        let isIdle = !composing
            && !voiceActive
            && !showSettings
            && !showSymbols
            && !rootView.keyboard.isTrackpadActive
            && temporaryNotice == nil
            && !canRestoreVoiceOriginal
        // 有「恢复语音」「撤销删除」时先不显示提示：状态文字要说明这个按钮是做什么的
        let showsNotice = isIdle && !canOfferHeldVoice && undoOffer == nil
        rootView.toolbar.setNotice(showsNotice ? notice : nil)
        if showsNotice, notice != nil { prepareNoticeLink() }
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
                        batch: input.candidateBatch,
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
            // 引擎还没建（冷启动首帧）时先不显示：那时只有固定的几个词，马上又会换成按上文联想的
            let showPortraitIdlePredictions = settings.portraitIdleNextWordBar
                && isIdle
                && chinese
                && notice == nil
                && input.engine != nil
            if showPortraitIdlePredictions {
                input.refreshIdlePredictions(limit: 16)
                rootView.toolbar.setIdlePredictions(input.idlePredictions)
            } else {
                input.deactivateIdlePredictions()
                rootView.toolbar.setIdlePredictions([])
            }
        }
    }

    /// 键盘出现（首帧之后，或引擎已在时）、换 AI 选词方式、关掉提示后更新
    private func refreshNotice() {
        notice = KeyboardNotice.current(
            lexicon: EngineFactory.lexiconSource(),
            trigramLM: EngineFactory.trigramLMURL(),
            // 别的方式下，App 的「AI 选词」页里没有更新模型的地方
            model: settings.aiMode == .local ? ModelCatalog.find(settings.localModelID) : nil,
            dismissed: KeyboardNotice.dismissed(at: EngineFactory.dismissedUpdatesURL)
        )
        if notice == nil { rootView.toolbar.noticeBar?.removeLink() }
    }

    /// 开了「允许完全访问」时，给提示条装上直接打开 App 的跳转层。它要加载 SwiftUI：等键盘滑入、模型开始加载以后再装，
    /// 动态库先在后台读好，主线程只建视图
    private func prepareNoticeLink() {
        guard noticeLinkTask == nil, isVisible, rootView.toolbar.noticeBar?.hasLink == false,
              effectiveHasFullAccess else { return }
        noticeLinkTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(0.6))
            await Task.detached(priority: .utility) { _ = AuxBridgeLoader.shared() }.value
            guard let self else { return }
            self.noticeLinkTask = nil
            if self.isVisible, let bar = self.rootView.toolbar.noticeBar, !bar.isHidden {
                let start = KeyboardTrace.now
                bar.installLink(in: self)
                KeyboardTrace.event("notice.linkReady", "\(KeyboardTrace.ms(since: start))ms")
            }
        }
    }

    private var diagnosticsLexiconLabel: String {
        switch input.engineLexicon {
        case .downloaded(let url):
            if LexiconCatalog.isOlderThanCurrent(url) {
                return "完整词库（旧版，待更新）"
            }
            return input.engineTrigramLM != nil ? "完整词库 + 三元模型（已下载）" : "完整词库（已下载）"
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
            let title = model?.title
            switch aiStorage?.localLoader.state ?? .idle {
            case .loaded:
                return title.map { "本地模型（\($0)）" } ?? "本地模型"
            case .loading:
                return title.map { "本地模型（\($0) · 加载中）" } ?? "本地模型（加载中）"
            case .failed:
                return title.map { "本地模型（\($0) · 加载失败）" } ?? "本地模型（加载失败）"
            case .skippedLowMemory:
                return title.map { "本地模型（\($0) · 内存不足未加载）" } ?? "本地模型（内存不足未加载）"
            case .unloadedForMemory:
                return title.map { "本地模型（\($0) · 内存紧张已暂停）" } ?? "本地模型（内存紧张已暂停）"
            case .missing:
                return "本地模型（未下载）"
            case .idle:
                if let model, model.isDownloaded {
                    return "本地模型（\(model.title) · 未加载）"
                }
                return "本地模型（未下载）"
            }
        }
    }

    #if DEBUG
    /// 调试构建在状态栏末尾显示「已用 / 上限」（MB）。已用就是系统判定键盘扩展是否超限的 phys_footprint，
    /// 上限 = 已用 + os_proc_available_memory()。真机上一眼能看出离被系统杀掉还有多远；模拟器没有上限，只显示已用
    private static var memoryStatus: String {
        let megabyte = 1024.0 * 1024.0
        let used = Double(RustEngine.memoryFootprint) / megabyte
        let available = Double(max(0, os_proc_available_memory())) / megabyte
        return available > 0
            ? String(format: " · %.0f/%.0fMB", used, used + available)
            : String(format: " · %.0fMB", used)
    }
    #endif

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
            let generation = settingsOpenGeneration
            DispatchQueue.main.asyncAfter(deadline: .now() + Self.panelTouchLockout) { [weak self] in
                guard let self,
                      self.settingsOpenGeneration == generation,
                      self.rootView.isSettingsExpanded else { return }
                self.rootView.settingsPanel.setLinksInteractive(true)
            }
        } else if !expanded {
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
            isUnfolded: isUnfolded
        )
    }

    private func pickCandidate(at index: Int) {
        // 界面先收起，InputController 等选完词再知道：收起会放出压着的 AI 刷新，不能抢在选词之前改掉下标
        rootView.isGridExpanded = false
        input.selectCandidate(at: index)
        input.isGridExpanded = false
        if !input.isComposing {
            rootView.toolbar.ignoreTouchesAfterPick()
            rootView.t9CandidatePanelIfLoaded?.ignoreTouchesAfterPick()
        }
    }
}

// MARK: - 按键

extension KeyboardViewController: KeyboardViewDelegate {
    func keyboardView(_ keyboardView: KeyboardView, didTrigger action: KeyAction) {
        ensureSettingsLoaded()
        pendingVoiceOriginal = nil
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
        }
    }

    func keyboardView(_ keyboardView: KeyboardView, didRepeatBackspace tick: Int) {
        input.repeatBackspace(tick: tick)
    }

    func keyboardView(_ keyboardView: KeyboardView, didSlideBackspaceBy count: Int) {
        if input.slideDelete(by: count) { feedback.trackpadStep() }
    }

    func keyboardView(_ keyboardView: KeyboardView, willPerform gesture: DeleteGesture) -> Bool {
        let isPossible = gesture == .clear ? input.canClear : input.canUndoDeletion
        if isPossible { feedback.trackpadActivated() }
        return isPossible
    }

    func keyboardView(_ keyboardView: KeyboardView, didPerform gesture: DeleteGesture) {
        switch gesture {
        case .clear: input.clearBackward()
        case .undo: input.undoDeletion()
        }
    }

    func keyboardViewDidEndBackspace(_ keyboardView: KeyboardView) {
        input.endBackspace()
    }

    func keyboardViewDidTouchDownKey(_ keyboardView: KeyboardView) {
        ensureSettingsLoaded()
        feedback.keyDown()
    }

    func keyboardView(_ keyboardView: KeyboardView, isLetterComing: Bool) {
        input.holdAI(isLetterComing)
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

    func keyboardView(_ keyboardView: KeyboardView, didSelectT9Punctuation symbol: String) {
        ensureSettingsLoaded()
        pendingVoiceOriginal = nil
        input.typeLiteral(symbol)
    }

    func keyboardView(_ keyboardView: KeyboardView, didSelectT9Syllable syllable: IMET9Syllable) {
        ensureSettingsLoaded()
        input.selectT9Syllable(syllable)
    }

    func keyboardView(_ keyboardView: KeyboardView, didTriggerT9Key digit: Character, altDigit: Character?, altPenalty: Float) {
        ensureSettingsLoaded()
        pendingVoiceOriginal = nil
        restoreDeferredPendingCompositionIfNeeded()
        if isVisible { aiStorage?.restoreLocalModelIfYielded() }
        input.typeT9Key(digit, altDigit: altDigit, altPenalty: altPenalty)
    }
}

// MARK: - 候选与音节

extension KeyboardViewController: CandidateBarDelegate, CandidateGridDelegate, CompositionStripDelegate, T9CandidatePanelDelegate {
    func candidateBar(_ bar: CandidateBarView, didSelect index: Int) {
        pickCandidate(at: index)
    }

    func candidateBar(_ bar: CandidateBarView, isTouching: Bool) {
        input.isTouchingCandidate = isTouching
    }

    func candidateBarNeedsMore(_ bar: CandidateBarView) {
        input.loadMoreCandidates()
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

    func compositionStrip(_ strip: CompositionStripView, didTapSyllable index: Int) {
        input.tapSyllable(at: index)
    }

    func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectCandidateAt index: Int) {
        pickCandidate(at: index)
    }

    func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectIdleWord word: String) {
        ensureSettingsLoaded()
        pendingVoiceOriginal = nil
        input.commitIdlePrediction(word)
    }

    func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectSyllable syllable: IMET9Syllable) {
        ensureSettingsLoaded()
        input.selectT9Syllable(syllable)
    }

    func t9CandidatePanel(_ panel: T9CandidatePanelView, isTouchingCandidate: Bool) {
        input.isTouchingCandidate = isTouchingCandidate
    }

    func t9CandidatePanel(_ panel: T9CandidatePanelView, isTouchingIdleWord: Bool) {
        if isTouchingIdleWord {
            input.beginIdlePredictionTouch()
        } else {
            input.endIdlePredictionTouch()
        }
    }

    func t9CandidatePanelNeedsMoreCandidates(_ panel: T9CandidatePanelView) {
        input.loadMoreCandidates()
    }

    func t9CandidatePanelDidTouchDown(_ panel: T9CandidatePanelView) {
        ensureSettingsLoaded()
        feedback.keyDown()
    }
}

// MARK: - 快捷设置面板

extension KeyboardViewController: QuickSettingsPanelDelegate {
    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didSelectAIMode mode: IMESettings.AIMode) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        panelNotice = nil
        // 先读最新的设置再改这一项：App 在前台改过的别的设置不能被键盘手里的旧副本覆盖
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        switch mode {
        case .local:
            let downloaded = ModelCatalog.all.filter(\.isDownloaded)
            guard !downloaded.isEmpty else {
                // 已开启完全访问时该卡片由原生 SwiftUI Link 直接跳转 aipinyin://ai；走到这里是未开启完全访问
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

        case .off:
            settings.aiMode = .off
        }

        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        input.apply(settings)
        input.ensureEngine()
        ai.apply(settings)
        refreshNotice()
        render()
    }

    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didSelectInputMode mode: IMESettings.PinyinInputMode) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        panelNotice = nil
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        guard settings.inputMode != mode else { return }
        settings.inputMode = mode
        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        input.apply(settings)
        // 九宫格和双拼的键面只在中文下才有
        if mode != .full && !traits.startsInEnglish && !input.isChineseMode {
            input.toggleLanguage()
        }
        page = .letters
        shift.reset()
        switch mode {
        case .full: panelNotice = "已切换为 26 键全拼"
        case .shuangpin: panelNotice = "已切换为\(settings.shuangpinScheme.title)"
        case .nineKey: panelNotice = "已切换为九宫格拼音"
        }
        render()
    }

    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didToggle item: QuickSettingsToggle) {
        guard panelAcceptsTouches else { return }
        feedback.keyDown()
        panelNotice = nil
        settings = IMESettings.loadForKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        switch item {
        case .splitKeyboard:
            if settings.keyboardLayout == .nineKey {
                settings.nineKeyRightHanded.toggle()
            } else {
                settings.splitUnfoldedKeyboard.toggle()
            }
        case .idlePrediction:
            settings.portraitIdleNextWordBar.toggle()
        case .emoji:
            settings.emojiCandidates.toggle()
        case .typoCorrection:
            guard settings.inputMode == .full else { return }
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
        }
        settings.saveFromKeyboard(overrideURL: EngineFactory.keyboardSettingsURL)
        input.apply(settings)
        feedback.configure(settings: settings, hasFullAccess: hasFullAccess)
        render()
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

    func symbolPanel(_ panel: SymbolPanelView, didRepeatBackspace tick: Int) {
        input.repeatBackspace(tick: tick)
    }

    func symbolPanelDidEndBackspace(_ panel: SymbolPanelView) {
        input.endBackspace()
    }

    func symbolPanelDidTouchDown(_ panel: SymbolPanelView) {
        ensureSettingsLoaded()
        feedback.keyDown()
    }
}
