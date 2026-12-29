import UIKit

/// 键盘的根视图。用普通 UIView 而不是 UIInputView：iOS 18.4–27 上 UIInputView 有引用环，
/// 每次显示 / 收起都会泄漏整棵视图树。
///
/// 从上到下：音节栏 + 候选栏（输入中）或工具条（空闲），下面是按键区；展开候选时网格盖住按键区。
/// 子视图全部手动排布，首帧快；只有决定键盘高度的那个隐形视图用 Auto Layout（见 updateHeight）。
/// 工具栏上可切换的工具面板
enum KeyboardToolPanel: Equatable {
    case clipboard
    case phrase
    case userWords
}

final class KeyboardRootView: UIView, UIInputViewAudioFeedback {
    let toolbar = IdleToolbarView()
    let keyboard = KeyboardView()
    let preview = KeyPreviewView()
    /// 扇形菜单顶部状态胶囊：浮在根视图最上层。组合态的音节栏 / 候选栏在键盘之上，
    /// 胶囊放这里才能像扇形菜单一样悬浮在键盘顶部中央、不被候选文字盖住
    private let arcFanStatus = SpaceArcFanStatusView()
    private var arcFanStatusContent: SpaceArcFanStatusView.Content?

    /// 音节栏、候选栏、展开候选网格、符号面板、快捷设置面板均按需懒加载：
    /// 冷启动唤起键盘时固定处于空闲态（只显示工具栏 + 字母按键区），首帧不创建任何 UIScrollView / UICollectionView / SwiftUI 视图树。
    private(set) var stripIfLoaded: CompositionStripView?
    private(set) var barIfLoaded: CandidateBarView?
    /// 星语整句词块行与备选浮层（候选样式 = nova 时替代经典候选栏）
    private(set) var novaBarIfLoaded: NovaCandidatePanelView?
    private(set) var novaOverlayIfLoaded: NovaChoiceOverlayView?
    /// 星语词块向下展开的竖条备选栏（覆盖按键区，点空白收起）
    private(set) var novaVerticalStripIfLoaded: NovaVerticalAltStripView?
    /// 当前是否处于星语候选样式（决定组字态加载哪条候选视图）
    private var novaStyleActive = false
    /// 候选词 / 编码字号设置（竖屏 pt）：决定候选栏、音节栏高度与视图字号
    private(set) var candidateFontSize = IMESettings.defaultCandidateFontSize
    private(set) var syllableFontSize = IMESettings.defaultSyllableFontSize
    /// 星语词块 / 备选是否显示模型概率（置信度百分比）
    private(set) var showCandidateProbability = true
    private(set) var gridIfLoaded: CandidateGridView?
    private(set) var symbolPanelIfLoaded: SymbolPanelView?
    private(set) var settingsPanelIfLoaded: QuickSettingsPanelView?
    private(set) var voicePanelIfLoaded: VoiceInputPanelView?
    private(set) var t9CandidatePanelIfLoaded: T9CandidatePanelView?
    private(set) var clipboardPanelIfLoaded: ClipboardPanelView?
    private(set) var phrasePanelIfLoaded: PhrasePanelView?
    private(set) var userWordPanelIfLoaded: UserWordPanelView?
    /// 字母滑动设置面板：设置模式下盖在候选栏位置，header 之下透明穿透让键区字母可点
    private(set) var letterSwipeConfigIfLoaded: LetterSwipeConfigView?
    /// 同步数据页面：长在键盘上方（键盘整体长高一截），下方按键用于输入网址 / 账号 / 密码
    private(set) var syncConfigIfLoaded: SyncConfigView?
    /// 常用语编辑器：编辑时长在工具栏**上方**（键盘整体长高一截，按键区不缩）
    private(set) var phraseEditorIfLoaded: PhraseEditorBar?
    /// 添加词条录入栏：同样长在工具栏上方，键盘整体长高一截，按键区不缩
    private(set) var userWordEditorIfLoaded: UserWordEditorBar?

    var onCreateStrip: ((CompositionStripView) -> Void)?
    var onCreateBar: ((CandidateBarView) -> Void)?
    var onCreateGrid: ((CandidateGridView) -> Void)?
    var onCreateSymbolPanel: ((SymbolPanelView) -> Void)?
    var onCreateSettingsPanel: ((QuickSettingsPanelView) -> Void)?
    var onCreateVoicePanel: ((VoiceInputPanelView) -> Void)?
    var onCreateT9CandidatePanel: ((T9CandidatePanelView) -> Void)?
    var onCreateClipboardPanel: ((ClipboardPanelView) -> Void)?
    var onCreatePhrasePanel: ((PhrasePanelView) -> Void)?
    var onCreatePhraseEditor: ((PhraseEditorBar) -> Void)?
    var onCreateUserWordPanel: ((UserWordPanelView) -> Void)?
    var onCreateUserWordEditor: ((UserWordEditorBar) -> Void)?
    var onCreateLetterSwipeConfig: ((LetterSwipeConfigView) -> Void)?
    var onCreateSyncConfig: ((SyncConfigView) -> Void)?

    var strip: CompositionStripView {
        if let existing = stripIfLoaded { return existing }
        let created = CompositionStripView()
        created.setFontSize(syllableFontSize)
        stripIfLoaded = created
        insertSubview(created, belowSubview: preview)
        onCreateStrip?(created)
        setNeedsLayout()
        return created
    }

    var bar: CandidateBarView {
        if let existing = barIfLoaded { return existing }
        let created = CandidateBarView()
        created.setFontSize(candidateFontSize)
        barIfLoaded = created
        created.setExpanded(isGridExpanded)
        insertSubview(created, belowSubview: preview)
        onCreateBar?(created)
        setNeedsLayout()
        return created
    }

    var novaBar: NovaCandidatePanelView {
        if let existing = novaBarIfLoaded { return existing }
        let created = NovaCandidatePanelView()
        created.setFontScale(NovaCandidatePanelView.fontScale(forCandidateFontSize: candidateFontSize))
        created.setShowsConfidence(showCandidateProbability)
        novaBarIfLoaded = created
        insertSubview(created, belowSubview: preview)
        setNeedsLayout()
        return created
    }

    var novaOverlay: NovaChoiceOverlayView {
        if let existing = novaOverlayIfLoaded { return existing }
        let created = NovaChoiceOverlayView()
        created.setFontScale(NovaCandidatePanelView.fontScale(forCandidateFontSize: candidateFontSize))
        created.setShowsConfidence(showCandidateProbability)
        novaOverlayIfLoaded = created
        insertSubview(created, belowSubview: preview)
        setNeedsLayout()
        return created
    }

    var novaVerticalStrip: NovaVerticalAltStripView {
        if let existing = novaVerticalStripIfLoaded { return existing }
        let created = NovaVerticalAltStripView()
        created.landscape = landscape
        created.setFontScale(NovaCandidatePanelView.fontScale(forCandidateFontSize: candidateFontSize))
        created.setShowsConfidence(showCandidateProbability)
        novaVerticalStripIfLoaded = created
        insertSubview(created, belowSubview: preview)
        setNeedsLayout()
        return created
    }

    /// 候选词 / 编码字号变更：下发到已加载的各候选视图，并按新字号重算键盘高度
    func setFontSizes(candidate: Int, encoding: Int) {
        let newCandidate = IMESettings.candidateFontSizeRange.clamped(candidate)
        let newEncoding = IMESettings.syllableFontSizeRange.clamped(encoding)
        guard newCandidate != candidateFontSize || newEncoding != syllableFontSize else { return }
        candidateFontSize = newCandidate
        syllableFontSize = newEncoding
        let scale = NovaCandidatePanelView.fontScale(forCandidateFontSize: newCandidate)
        stripIfLoaded?.setFontSize(newEncoding)
        barIfLoaded?.setFontSize(newCandidate)
        gridIfLoaded?.setFontSize(newCandidate)
        t9CandidatePanelIfLoaded?.setFontSize(newCandidate)
        novaBarIfLoaded?.setFontScale(scale)
        novaOverlayIfLoaded?.setFontScale(scale)
        novaVerticalStripIfLoaded?.setFontScale(scale)
        updateHeightIfNeeded()
        setNeedsLayout()
    }

    /// 候选概率显示开关：下发到已加载的星语词块行与备选浮层。
    /// 开启时候选行加高一行容纳百分比，键盘整体高度随之增长，按键区不被压缩。
    func setShowsCandidateProbability(_ shows: Bool) {
        guard shows != showCandidateProbability else { return }
        showCandidateProbability = shows
        novaBarIfLoaded?.setShowsConfidence(shows)
        novaOverlayIfLoaded?.setShowsConfidence(shows)
        novaVerticalStripIfLoaded?.setShowsConfidence(shows)
        updateHeightIfNeeded()
        setNeedsLayout()
    }

    /// 候选样式切换：经典候选栏与星语词块行互斥。
    /// 这里只记样式，显隐统一交给 `updateVisibility()`：空闲态 `isComposing` 值没变时其 didSet 不跑，
    /// 直接改 isHidden 会让另一条候选栏残留在工具栏上叠加。
    func setCandidateStyle(_ style: IMESettings.CandidateStyle) {
        let changed = novaStyleActive != (style == .nova)
        novaStyleActive = style == .nova
        if changed {
            updateVisibility()
            setNeedsLayout()
        }
    }

    var grid: CandidateGridView {
        if let existing = gridIfLoaded { return existing }
        let created = CandidateGridView()
        created.setFontSize(candidateFontSize)
        gridIfLoaded = created
        insertSubview(created, belowSubview: preview)
        onCreateGrid?(created)
        setNeedsLayout()
        return created
    }

    var symbolPanel: SymbolPanelView {
        if let existing = symbolPanelIfLoaded { return existing }
        let created = SymbolPanelView()
        symbolPanelIfLoaded = created
        insertSubview(created, belowSubview: preview)
        onCreateSymbolPanel?(created)
        setNeedsLayout()
        return created
    }

    var settingsPanel: QuickSettingsPanelView {
        if let existing = settingsPanelIfLoaded { return existing }
        let created = QuickSettingsPanelView()
        settingsPanelIfLoaded = created
        insertSubview(created, belowSubview: preview)
        onCreateSettingsPanel?(created)
        setNeedsLayout()
        return created
    }

    var voicePanel: VoiceInputPanelView {
        if let existing = voicePanelIfLoaded { return existing }
        let created = VoiceInputPanelView()
        voicePanelIfLoaded = created
        insertSubview(created, belowSubview: preview)
        onCreateVoicePanel?(created)
        setNeedsLayout()
        return created
    }

    var t9CandidatePanel: T9CandidatePanelView {
        if let existing = t9CandidatePanelIfLoaded { return existing }
        let created = T9CandidatePanelView()
        created.setFontSize(candidateFontSize)
        t9CandidatePanelIfLoaded = created
        insertSubview(created, belowSubview: preview)
        onCreateT9CandidatePanel?(created)
        setNeedsLayout()
        return created
    }

    var clipboardPanel: ClipboardPanelView {
        if let existing = clipboardPanelIfLoaded { return existing }
        let created = ClipboardPanelView()
        created.isHidden = true
        clipboardPanelIfLoaded = created
        insertSubview(created, belowSubview: preview)
        onCreateClipboardPanel?(created)
        setNeedsLayout()
        return created
    }

    var phrasePanel: PhrasePanelView {
        if let existing = phrasePanelIfLoaded { return existing }
        let created = PhrasePanelView()
        created.isHidden = true
        phrasePanelIfLoaded = created
        insertSubview(created, belowSubview: preview)
        onCreatePhrasePanel?(created)
        setNeedsLayout()
        return created
    }

    var phraseEditor: PhraseEditorBar {
        if let existing = phraseEditorIfLoaded { return existing }
        let created = PhraseEditorBar()
        phraseEditorIfLoaded = created
        insertSubview(created, belowSubview: preview)
        onCreatePhraseEditor?(created)
        setNeedsLayout()
        return created
    }

    var userWordPanel: UserWordPanelView {
        if let existing = userWordPanelIfLoaded { return existing }
        let created = UserWordPanelView()
        created.isHidden = true
        userWordPanelIfLoaded = created
        insertSubview(created, belowSubview: preview)
        onCreateUserWordPanel?(created)
        setNeedsLayout()
        return created
    }

    var userWordEditor: UserWordEditorBar {
        if let existing = userWordEditorIfLoaded { return existing }
        let created = UserWordEditorBar()
        userWordEditorIfLoaded = created
        insertSubview(created, belowSubview: preview)
        onCreateUserWordEditor?(created)
        setNeedsLayout()
        return created
    }

    var letterSwipeConfig: LetterSwipeConfigView {
        if let existing = letterSwipeConfigIfLoaded { return existing }
        let created = LetterSwipeConfigView()
        created.isHidden = true
        letterSwipeConfigIfLoaded = created
        insertSubview(created, belowSubview: preview)
        onCreateLetterSwipeConfig?(created)
        setNeedsLayout()
        return created
    }

    var syncConfig: SyncConfigView {
        if let existing = syncConfigIfLoaded { return existing }
        let created = SyncConfigView()
        created.isHidden = true
        syncConfigIfLoaded = created
        insertSubview(created, belowSubview: preview)
        onCreateSyncConfig?(created)
        setNeedsLayout()
        return created
    }

    /// 撑出键盘高度的隐形视图
    private let heightSpacer = UIView()
    private let heightConstraint: NSLayoutConstraint

    var isComposing = false {
        didSet {
            guard isComposing != oldValue else { return }
            updateVisibility()
            setNeedsLayout()
        }
    }

    var isGridExpanded = false {
        didSet {
            guard isGridExpanded != oldValue else { return }
            barIfLoaded?.setExpanded(isGridExpanded)
            updateVisibility()
        }
    }

    /// 当前打开的工具面板（剪贴板 / 常用语）；只占按键区，工具栏保留
    var toolPanel: KeyboardToolPanel? {
        didSet {
            guard toolPanel != oldValue else { return }
            // 面板显隐统一由 updateVisibility 决定（那里会按需懒加载面板并设 isHidden）。
            // 不能在这里直接写 xxxPanelIfLoaded?.isHidden：didSet 触发时面板往往还没加载（nil），
            // 而懒加载创建时 isHidden=true，之后就再没人把它设回 false，面板会一直空白。
            updateVisibility()
            updateHeightIfNeeded()
            setNeedsLayout()
        }
    }

    /// 工具面板/编辑态切换会改变键盘高度，同步给隐形高度视图
    private func updateHeightIfNeeded() {
        updateHeight(landscape: landscape, unfolded: unfolded, width: bounds.width)
    }

    /// 常用语正在编辑：工具栏上方多一条编辑栏，键盘整体长高，按键区保持原样
    var isEditingPhrase = false {
        didSet {
            guard isEditingPhrase != oldValue else { return }
            updateVisibility()
            updateHeightIfNeeded()
            setNeedsLayout()
        }
    }

    /// 正在「添加词条」录入栏里编辑：工具栏上方多一条录入栏，键盘整体长高，按键区保持原样
    var isEditingUserWord = false {
        didSet {
            guard isEditingUserWord != oldValue else { return }
            updateVisibility()
            updateHeightIfNeeded()
            setNeedsLayout()
        }
    }

    var isSettingsExpanded = false {
        didSet {
            guard isSettingsExpanded != oldValue else { return }
            updateVisibility()
        }
    }

    var isSymbolPanelVisible = false {
        didSet {
            guard isSymbolPanelVisible != oldValue else { return }
            updateVisibility()
            setNeedsLayout()
        }
    }

    var isVoiceActive = false {
        didSet {
            guard isVoiceActive != oldValue else { return }
            updateVisibility()
            setNeedsLayout()
        }
    }

    /// 字母滑动设置模式：header 盖在候选栏处，键区照常显示供点字母
    var isLetterSwipeConfigMode = false {
        didSet {
            guard isLetterSwipeConfigMode != oldValue else { return }
            if isLetterSwipeConfigMode { _ = letterSwipeConfig }
            updateVisibility()
            setNeedsLayout()
        }
    }

    /// 同步数据页面：面板长在键盘上方，键盘整体长高一截，按键区保持原样供输入
    var isSyncConfigMode = false {
        didSet {
            guard isSyncConfigMode != oldValue else { return }
            if isSyncConfigMode { _ = syncConfig }
            updateVisibility()
            updateHeightIfNeeded()
            setNeedsLayout()
        }
    }

    private var showsSyncConfig: Bool { isSyncConfigMode }

    var landscape = false {
        didSet { if landscape != oldValue { setNeedsLayout() } }
    }

    var unfolded = false {
        didSet { if unfolded != oldValue { setNeedsLayout() } }
    }

    /// iPhone Duo 展开态双区九宫格：一侧常驻多行候选与联想面板，另一侧为标准九宫格按键区
    var unfoldedNineKey = false {
        didSet {
            guard unfoldedNineKey != oldValue else { return }
            updateVisibility()
            setNeedsLayout()
        }
    }

    var nineKeyRightHanded = true {
        didSet { if nineKeyRightHanded != oldValue { setNeedsLayout() } }
    }

    // MARK: - 尺寸

    /// 顶部（空闲时的工具栏，打字时的拼音条 + 候选栏）高度：随候选词 / 编码字号自动增高（默认 50 / 40）。
    /// 字号调小时不低于基准，避免默认外观变化。
    static func topHeight(landscape: Bool,
                          candidateFontSize: Int = IMESettings.defaultCandidateFontSize,
                          syllableFontSize: Int = IMESettings.defaultSyllableFontSize,
                          showsProbability: Bool = false) -> CGFloat {
        stripHeight(landscape: landscape, syllableFontSize: syllableFontSize) + 1
            + candidateRowHeight(landscape: landscape, candidateFontSize: candidateFontSize,
                                 showsProbability: showsProbability)
    }

    /// 音节栏高度：基准 18 / 15，编码字号增大时按「字号 + 上下留白」增高
    static func stripHeight(landscape: Bool,
                            syllableFontSize: Int = IMESettings.defaultSyllableFontSize) -> CGFloat {
        let base: CGFloat = landscape ? 15 : 18
        let fontSize = CGFloat(syllableFontSize) * (landscape ? 0.85 : 1)
        return max(base, ceil(fontSize + (landscape ? 3 : 4)))
    }

    /// 候选行高度：基准竖屏 31 / 横屏 24，随候选词字号等比增高（不压缩按键高度）。
    /// 星语整句开启概率显示时额外加高一行，把百分比放到词块文字下方，而不是横向占宽。
    static func candidateRowHeight(landscape: Bool,
                                   candidateFontSize: Int = IMESettings.defaultCandidateFontSize,
                                   showsProbability: Bool = false) -> CGFloat {
        let base: CGFloat = landscape ? 24 : 31
        let row = max(base, ceil(base * CGFloat(candidateFontSize) / CGFloat(IMESettings.defaultCandidateFontSize)))
        guard showsProbability else { return row }
        // 概率字号按候选字号等比缩放：竖屏基准 8pt / 横屏 7pt，紧贴文字（间距 0），行高只加约 +9pt
        let shareBase: CGFloat = landscape ? 7 : 8
        let scale = NovaCandidatePanelView.fontScale(forCandidateFontSize: candidateFontSize)
        return row + ceil(shareBase * scale) + 1
    }

    /// 当前字号下的顶部高度（不含编辑栏 / 同步页）
    private var currentTopHeight: CGFloat {
        Self.topHeight(landscape: landscape,
                       candidateFontSize: candidateFontSize,
                       syllableFontSize: syllableFontSize,
                       showsProbability: showCandidateProbability)
    }

    private var currentStripHeight: CGFloat {
        Self.stripHeight(landscape: landscape, syllableFontSize: syllableFontSize)
    }

    /// 一行键的高度（含上下行距），和系统键盘一样：竖屏 54，宽 414 以上的大屏手机（Plus、Max）56，横屏 40；
    /// iPhone Duo 展开内屏（951×669 / 669×951）取 52（键高 42pt，总高 258pt，兼顾双手敲击高度与内屏视野）。
    static func rowPitch(landscape: Bool, unfolded: Bool = false, width: CGFloat) -> CGFloat {
        if landscape { return 40 }
        if unfolded { return 52 }
        return width >= 414 ? 56 : 54
    }

    /// 键盘总高度：顶部加四行键。竖屏 266（大屏 274，展开内屏 258），比系统键盘高 8pt 左右，多出来的是拼音条；
    /// 候选词 / 编码字号调大时顶部条增高，键盘整体向上长高，按键行高度不变
    static func preferredHeight(landscape: Bool, unfolded: Bool = false, width: CGFloat,
                                editorHeight: CGFloat = 0,
                                candidateFontSize: Int = IMESettings.defaultCandidateFontSize,
                                syllableFontSize: Int = IMESettings.defaultSyllableFontSize,
                                showsProbability: Bool = false) -> CGFloat {
        editorHeight + topHeight(landscape: landscape,
                                 candidateFontSize: candidateFontSize,
                                 syllableFontSize: syllableFontSize,
                                 showsProbability: showsProbability)
            + 4 * rowPitch(landscape: landscape, unfolded: unfolded, width: width)
    }

    /// 当前长在工具栏上方的编辑栏高度（常用语编辑栏 / 添加词条录入栏）
    private var activeEditorHeight: CGFloat {
        if showsSyncConfig { return 0 }
        if showsUserWordEditor { return UserWordEditorBar.height(landscape: landscape) }
        return showsPhraseEditor ? PhraseEditorBar.height(landscape: landscape) : 0
    }

    override init(frame: CGRect) {
        heightConstraint = heightSpacer.heightAnchor.constraint(
            equalToConstant: Self.preferredHeight(landscape: false, width: frame.width))
        super.init(frame: frame)
        // 接近透明（alpha 0.01）让按键浮在系统模糊背景上；不能设 .clear / alpha==0，
        // 否则 iOS 的命中测试穿透优化会让触摸落到宿主页面，键盘（尤其工具栏）点不动。
        backgroundColor = KeyboardTheme.keyboardBackdrop
        isOpaque = false
        // 多指互不影响：一指压着键/候选时另一指点工具栏也要立刻收到触摸
        isMultipleTouchEnabled = true
        for view in [toolbar, keyboard, preview] as [UIView] {
            addSubview(view)
        }
        keyboard.preview = preview
        // 状态胶囊加在 preview 之后，保证压在所有按键 / 候选层之上；自身不吃触摸
        arcFanStatus.isHidden = true
        addSubview(arcFanStatus)
        keyboard.onArcFanStatusChange = { [weak self] content in
            self?.setArcFanStatus(content)
        }
        addHeightSpacer()
        updateVisibility()
    }

    /// 键盘高度。iOS 27 不理会挂在根视图自己身上的高度约束（2026-11-12 试过 9 种：优先级 750 / 999 / required，
    /// 不同时机加或改，系统的 UIInputView 做根视图，allowsSelfSizing，高度都停在系统默认的 216 / 224，
    /// 比系统键盘矮约 45pt），却会按子视图的约束算出键盘该多高。仓输入法（和元书同一个开发者）就是让内容的约束
    /// 撑出高度。所以这里挂一个隐形子视图，上下贴住根视图，高度约束挂在它身上。
    /// 优先级 999：系统真要别的高度（比如转屏的过程中）时让系统说了算，不报约束冲突
    private func addHeightSpacer() {
        heightSpacer.isHidden = true
        heightSpacer.isUserInteractionEnabled = false
        heightSpacer.translatesAutoresizingMaskIntoConstraints = false
        addSubview(heightSpacer)
        heightConstraint.priority = UILayoutPriority(999)
        NSLayoutConstraint.activate([
            heightSpacer.topAnchor.constraint(equalTo: topAnchor),
            heightSpacer.bottomAnchor.constraint(equalTo: bottomAnchor),
            heightSpacer.leadingAnchor.constraint(equalTo: leadingAnchor),
            heightSpacer.widthAnchor.constraint(equalToConstant: 0),
            heightConstraint,
        ])
    }

    /// 按横竖屏、折叠展开态和键盘宽度更新想要的高度（控制器在 viewWillLayoutSubviews 里调用）
    func updateHeight(landscape: Bool, unfolded: Bool = false, width: CGFloat) {
        let height: CGFloat
        if showsSyncConfig {
            // 同步页面长在键盘上方：同步面板高度 + 四行按键（不占顶部工具栏高度）
            height = SyncConfigView.height(landscape: landscape)
                + 4 * Self.rowPitch(landscape: landscape, unfolded: unfolded, width: width)
        } else {
            height = Self.preferredHeight(landscape: landscape, unfolded: unfolded, width: width,
                                          editorHeight: activeEditorHeight,
                                          candidateFontSize: candidateFontSize,
                                          syllableFontSize: syllableFontSize,
                                          showsProbability: showCandidateProbability)
        }
        if heightConstraint.constant != height { heightConstraint.constant = height }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    /// 打开按键音（UIDevice.playInputClick 需要）
    var enableInputClicksWhenVisible: Bool { true }

    override func layoutSubviews() {
        super.layoutSubviews()
        let barInset = (landscape || unfolded) ? max(safeAreaInsets.left, safeAreaInsets.right) : 0
        // 编辑栏长在工具栏上方：顶部条整体下移让位，按键区高度不变（键盘高度已跟着长高）
        let syncHeight = showsSyncConfig ? SyncConfigView.height(landscape: landscape) : 0
        let editorHeight = activeEditorHeight
        let top = syncHeight > 0 ? syncHeight : editorHeight + currentTopHeight
        let stripHeight = currentStripHeight
        let width = bounds.width

        if syncHeight > 0 {
            phraseEditorIfLoaded?.frame = .zero
            userWordEditorIfLoaded?.frame = .zero
        } else if editorHeight > 0 {
            let editorFrame = CGRect(x: 0, y: 0, width: width, height: editorHeight)
            phraseEditorIfLoaded?.frame = showsPhraseEditor ? editorFrame : .zero
            userWordEditorIfLoaded?.frame = showsUserWordEditor ? editorFrame : .zero
        } else {
            phraseEditorIfLoaded?.frame = .zero
            userWordEditorIfLoaded?.frame = .zero
        }

        if syncHeight > 0 {
            toolbar.frame = .zero
        } else {
            toolbar.frame = CGRect(x: 0, y: editorHeight, width: width, height: currentTopHeight)
        }
        if unfoldedNineKey {
            // 展开态双区九宫格下左侧常驻多行候选网格，顶栏专注展示宽敞的拼音音节条 + 实时整句预览
            stripIfLoaded?.frame = CGRect(x: 0, y: editorHeight, width: width, height: top - editorHeight)
            barIfLoaded?.frame = .zero
        } else {
            stripIfLoaded?.frame = CGRect(x: 0, y: editorHeight + 1, width: width, height: stripHeight)
            barIfLoaded?.frame = CGRect(x: 0, y: editorHeight + stripHeight + 1, width: width,
                                        height: max(0, top - editorHeight - stripHeight - 1))
            // 星语词块行与经典候选栏同框同高；备选浮层盖住音节行 + 候选行，但不改变键盘高度
            let candidateFrame = CGRect(x: 0, y: editorHeight + stripHeight + 1, width: width,
                                        height: max(0, top - editorHeight - stripHeight - 1))
            novaBarIfLoaded?.frame = candidateFrame
            novaOverlayIfLoaded?.frame = CGRect(x: 0, y: editorHeight, width: width,
                                                height: max(0, top - editorHeight))
            novaOverlayIfLoaded?.rowHeight = candidateFrame.height
            // 竖条备选栏从候选行下缘向下覆盖整个按键区（词块行仍可点，用于再次点同块收起）
            novaVerticalStripIfLoaded?.landscape = landscape
            novaVerticalStripIfLoaded?.frame = CGRect(x: 0, y: candidateFrame.maxY, width: width,
                                                      height: max(0, bounds.height - candidateFrame.maxY))
        }
        let keysFrame = CGRect(x: 0, y: top, width: width, height: max(0, bounds.height - top))
        // 扇形菜单的外半径 = 按键区高度 + 顶部工具栏高度，扇面扫到键盘顶边（含候选栏）。
        // 用不含编辑栏的 topHeight：编辑常用语时不会有扇形菜单，且编辑栏会额外长高键盘。
        keyboard.overlayTopInset = currentTopHeight
        if unfoldedNineKey {
            let splitFrames = KeyboardGeometry.layoutUnfoldedNineKey(
                in: keysFrame,
                rightHanded: nineKeyRightHanded,
                leftSafeInset: safeAreaInsets.left,
                rightSafeInset: safeAreaInsets.right
            )
            t9CandidatePanelIfLoaded?.frame = splitFrames.candidatePanelFrame
            keyboard.frame = splitFrames.keypadFrame
        } else {
            t9CandidatePanelIfLoaded?.frame = .zero
            keyboard.frame = keysFrame
        }
        gridIfLoaded?.frame = keysFrame
        symbolPanelIfLoaded?.frame = isComposing ? keysFrame : bounds
        settingsPanelIfLoaded?.frame = keysFrame
        // 剪贴板 / 常用语 / 词条管理页隐藏工具栏后占满整个键盘高度，内容区顶到键盘顶边
        let fullPanelFrame = CGRect(x: 0, y: 0, width: width, height: bounds.height)
        clipboardPanelIfLoaded?.frame = fullPanelFrame
        phrasePanelIfLoaded?.frame = fullPanelFrame
        userWordPanelIfLoaded?.frame = fullPanelFrame
        // 语音输入以整块毛玻璃悬浮层覆盖整个键盘区（含顶栏与键区），底层实时键盘透出柔和虚化背景
        voicePanelIfLoaded?.frame = bounds
        letterSwipeConfigIfLoaded?.frame = bounds
        syncConfigIfLoaded?.frame = CGRect(x: 0, y: 0, width: width, height: syncHeight)
        toolbar.horizontalInset = barInset
        stripIfLoaded?.horizontalInset = barInset
        barIfLoaded?.horizontalInset = barInset
        novaBarIfLoaded?.horizontalInset = barInset
        novaOverlayIfLoaded?.horizontalInset = barInset
        novaVerticalStripIfLoaded?.horizontalInset = barInset
        gridIfLoaded?.horizontalInset = barInset
        symbolPanelIfLoaded?.horizontalInset = barInset
        settingsPanelIfLoaded?.horizontalInset = barInset
        clipboardPanelIfLoaded?.horizontalInset = barInset
        phrasePanelIfLoaded?.horizontalInset = barInset
        userWordPanelIfLoaded?.horizontalInset = barInset
        userWordEditorIfLoaded?.horizontalInset = barInset
        voicePanelIfLoaded?.horizontalInset = barInset
        syncConfigIfLoaded?.horizontalInset = barInset
        if unfoldedNineKey {
            keyboard.horizontalInset = 0
            keyboard.leftSafeInset = 0
            keyboard.rightSafeInset = 0
        } else if unfolded && !landscape {
            keyboard.horizontalInset = 0
            keyboard.leftSafeInset = safeAreaInsets.left
            keyboard.rightSafeInset = safeAreaInsets.right
        } else {
            keyboard.horizontalInset = barInset
            keyboard.leftSafeInset = safeAreaInsets.left
            keyboard.rightSafeInset = safeAreaInsets.right
        }
        layoutArcFanStatus(editorHeight: editorHeight, width: width, barInset: barInset)
    }

    // MARK: - 扇形菜单状态胶囊

    /// 同步胶囊内容：nil 隐藏。空闲态顺便藏 / 恢复工具栏原本的状态文字，避免两层字叠在一起。
    private func setArcFanStatus(_ content: SpaceArcFanStatusView.Content?) {
        guard content != arcFanStatusContent else { return }
        arcFanStatusContent = content
        arcFanStatus.setContent(content)
        toolbar.setStatusSuppressed(content != nil)
        setNeedsLayout()
    }

    /// 胶囊悬浮位置：固定在键盘顶部条正中（x = 宽度一半，y 在顶部条内垂直居中）；
    /// 组合态下仍浮在音节栏 / 候选行之上，不被候选文字盖住。
    private func layoutArcFanStatus(editorHeight: CGFloat, width: CGFloat, barInset: CGFloat) {
        guard let content = arcFanStatusContent else { return }
        let band = currentTopHeight
        let centerX = width / 2
        let centerY = editorHeight + band / 2
        // 顶部条左侧是齿轮（42pt）、右侧是收起键盘（48pt），两侧各留一点安全边距；
        // 胶囊钉在正中，宽度取左右可用空间里较小的那个再对称，保证不压到两侧按钮。
        let sideReserve = barInset + 56
        let maxWidth = max(0, 2 * min(centerX - sideReserve, width - sideReserve - centerX))
        let size = SpaceArcFanStatusView.size(for: content, maxWidth: maxWidth)
        arcFanStatus.bounds = CGRect(origin: .zero, size: size)
        arcFanStatus.center = CGPoint(x: centerX, y: centerY)
    }

    /// 常用语编辑栏该不该显示：长在顶部条上方，不与设置/符号/语音面板同框
    private var showsPhraseEditor: Bool {
        isEditingPhrase && toolPanel == .phrase && !isSettingsExpanded && !isSymbolPanelVisible && !isVoiceActive
    }

    /// 添加词条录入栏该不该显示：长在顶部条上方，不与设置/符号/语音面板同框
    private var showsUserWordEditor: Bool {
        isEditingUserWord && !isSettingsExpanded && !isSymbolPanelVisible && !isVoiceActive
    }

    private func updateVisibility() {
        // 同步数据页面：面板长在键盘上方，按键区照常显示供输入网址 / 账号 / 密码
        if showsSyncConfig {
            toolbar.isHidden = true
            stripIfLoaded?.isHidden = true
            barIfLoaded?.isHidden = true
            novaBarIfLoaded?.isHidden = true
            novaOverlayIfLoaded?.close()
            novaVerticalStripIfLoaded?.close()
            gridIfLoaded?.isHidden = true
            symbolPanelIfLoaded?.isHidden = true
            settingsPanelIfLoaded?.isHidden = true
            clipboardPanelIfLoaded?.isHidden = true
            phrasePanelIfLoaded?.isHidden = true
            userWordPanelIfLoaded?.isHidden = true
            voicePanelIfLoaded?.isHidden = true
            phraseEditorIfLoaded?.isHidden = true
            userWordEditorIfLoaded?.isHidden = true
            letterSwipeConfigIfLoaded?.isHidden = true
            t9CandidatePanelIfLoaded?.isHidden = true
            syncConfigIfLoaded?.isHidden = false
            keyboard.isHidden = false
            keyboard.isUserInteractionEnabled = true
            setArcFanStatus(nil)
            return
        }
        syncConfigIfLoaded?.isHidden = true
        // 字母滑动设置模式：主键盘保持可见可点，只在候选栏位置盖配置 header；
        // 其余占键区/顶栏的面板全部让位，避免和配置面板互相盖住。
        if isLetterSwipeConfigMode {
            toolbar.isHidden = true
            stripIfLoaded?.isHidden = true
            barIfLoaded?.isHidden = true
            novaBarIfLoaded?.isHidden = true
            novaOverlayIfLoaded?.close()
            novaVerticalStripIfLoaded?.close()
            gridIfLoaded?.isHidden = true
            symbolPanelIfLoaded?.isHidden = true
            settingsPanelIfLoaded?.isHidden = true
            clipboardPanelIfLoaded?.isHidden = true
            phrasePanelIfLoaded?.isHidden = true
            userWordPanelIfLoaded?.isHidden = true
            voicePanelIfLoaded?.isHidden = true
            letterSwipeConfigIfLoaded?.isHidden = false
            keyboard.isHidden = false
            keyboard.isUserInteractionEnabled = true
            setArcFanStatus(nil)
            return
        }
        letterSwipeConfigIfLoaded?.isHidden = true

        let showGrid = isComposing && isGridExpanded && !unfoldedNineKey
        let showVoice = isVoiceActive && !isComposing
        let showSettings = !isComposing && isSettingsExpanded && !showVoice
        let showSymbols = isSymbolPanelVisible && !showSettings && !showGrid && !showVoice
        let showT9Panel = unfoldedNineKey && !showSettings && !showSymbols && !showGrid
        let showEditor = showsPhraseEditor
        let showUserWordEditor = showsUserWordEditor
        // 工具面板与符号/设置/语音/网格面板互斥：都占按键区，同时开只会互相盖住。
        // 编辑常用语时常用语面板让位给编辑栏（按键区照常用于打字）。
        let showClipboard = toolPanel == .clipboard && !isComposing && !showVoice && !showSettings
            && !showGrid && !showSymbols && !showUserWordEditor
        let showPhrase = toolPanel == .phrase && !isComposing && !isEditingPhrase && !showVoice
            && !showSettings && !showGrid && !showSymbols && !showEditor && !showUserWordEditor
        let showUserWords = toolPanel == .userWords && !isComposing && !showVoice
            && !showSettings && !showGrid && !showSymbols && !showUserWordEditor
        // 剪贴板 / 常用语 / 词条管理页占满整个键盘：隐藏工具栏，面板内容顶到键盘顶边显示更多内容
        toolbar.isHidden = isComposing || showSymbols || showClipboard || showPhrase || showUserWords
        if isComposing {
            _ = strip
            if !unfoldedNineKey {
                // 组字态按当前候选样式只加载用到的那条候选视图，另一条根本不建
                _ = novaStyleActive ? novaBar : bar
            }
        }
        stripIfLoaded?.isHidden = !isComposing
        // 经典候选栏与星语词块行同框互斥；显隐只在这里定，setCandidateStyle 不再插手
        barIfLoaded?.isHidden = !isComposing || unfoldedNineKey || novaStyleActive
        novaBarIfLoaded?.isHidden = !isComposing || unfoldedNineKey || !novaStyleActive
        if !isComposing || !novaStyleActive {
            novaOverlayIfLoaded?.close()
            novaVerticalStripIfLoaded?.close()
        }
        if showGrid { _ = grid }
        if showSymbols { _ = symbolPanel }
        if showSettings { _ = settingsPanel }
        if showVoice {
            let vp = voicePanel
            insertSubview(vp, belowSubview: preview)
        }
        if showT9Panel { _ = t9CandidatePanel }
        if showClipboard { _ = clipboardPanel }
        if showPhrase { _ = phrasePanel }
        if showUserWords { _ = userWordPanel }
        if showEditor { _ = phraseEditor }
        if showUserWordEditor { _ = userWordEditor }
        gridIfLoaded?.isHidden = !showGrid
        symbolPanelIfLoaded?.isHidden = !showSymbols
        settingsPanelIfLoaded?.isHidden = !showSettings
        voicePanelIfLoaded?.isHidden = !showVoice
        t9CandidatePanelIfLoaded?.isHidden = !showT9Panel
        clipboardPanelIfLoaded?.isHidden = !showClipboard
        phrasePanelIfLoaded?.isHidden = !showPhrase
        userWordPanelIfLoaded?.isHidden = !showUserWords
        phraseEditorIfLoaded?.isHidden = !showEditor
        userWordEditorIfLoaded?.isHidden = !showUserWordEditor
        // 语音态保留底层键盘与顶栏渲染供毛玻璃虚化透出，仅屏蔽底层交互
        keyboard.isHidden = showGrid || showSettings || showSymbols || showClipboard || showPhrase || showUserWords
        keyboard.isUserInteractionEnabled = !showVoice
        toolbar.isUserInteractionEnabled = !showVoice
        t9CandidatePanelIfLoaded?.isUserInteractionEnabled = !showVoice
        if keyboard.isHidden || showVoice { preview.hide() }
        // 键盘被面板盖住时别让扇形状态胶囊悬在面板上面
        if keyboard.isHidden { setArcFanStatus(nil) }
    }

    /// 内存紧张时释放当前不可见的重型面板（UICollectionView 与 SwiftUI 宿主），降低扩展常驻内存
    func releaseHiddenPanels() {
        if let existing = novaOverlayIfLoaded, existing.isHidden {
            existing.removeFromSuperview()
            novaOverlayIfLoaded = nil
            novaVerticalStripIfLoaded = nil
        }
        if let existing = novaBarIfLoaded, existing.isHidden {
            existing.removeFromSuperview()
            novaBarIfLoaded = nil
        }
        if let existing = gridIfLoaded, existing.isHidden {
            existing.removeFromSuperview()
            gridIfLoaded = nil
        }
        if let existing = t9CandidatePanelIfLoaded, existing.isHidden {
            existing.removeFromSuperview()
            t9CandidatePanelIfLoaded = nil
        }
        if let existing = symbolPanelIfLoaded, existing.isHidden {
            existing.removeFromSuperview()
            symbolPanelIfLoaded = nil
        }
        if let existing = settingsPanelIfLoaded, existing.isHidden {
            existing.removeLinkHosts()
            existing.removeFromSuperview()
            settingsPanelIfLoaded = nil
        }
        if let existing = voicePanelIfLoaded, existing.isHidden {
            existing.removeLinkHost()
            existing.removeFromSuperview()
            voicePanelIfLoaded = nil
        }
        if let existing = phraseEditorIfLoaded, existing.isHidden {
            existing.removeFromSuperview()
            phraseEditorIfLoaded = nil
        }
        if let existing = userWordPanelIfLoaded, existing.isHidden {
            existing.removeFromSuperview()
            userWordPanelIfLoaded = nil
        }
        if let existing = userWordEditorIfLoaded, existing.isHidden {
            existing.removeFromSuperview()
            userWordEditorIfLoaded = nil
        }
        if let existing = syncConfigIfLoaded, existing.isHidden {
            existing.removeFromSuperview()
            syncConfigIfLoaded = nil
        }
    }
}
