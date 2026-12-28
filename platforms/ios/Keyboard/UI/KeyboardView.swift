import UIKit

protocol KeyboardViewDelegate: AnyObject {
    /// 键被触发（字母、字符、空格等在抬手时；上档、退格在按下时；退格按住会反复触发）
    func keyboardView(_ keyboardView: KeyboardView, didTrigger action: KeyAction)
    /// 空格弧滑扇形菜单：抬手落在某一格，执行该格绑定的动作
    func keyboardView(_ keyboardView: KeyboardView, didSelectArcFanAction action: IMESettings.SwipeAction)
    /// 扇形菜单高亮格变化（换格才振一次）
    func keyboardViewDidChangeArcFanCell(_ keyboardView: KeyboardView)
    /// 有键被按下（用于按键音、触感）
    func keyboardViewDidTouchDownKey(_ keyboardView: KeyboardView)
    /// 长按空格进入 / 退出触控板光标控制模式
    func keyboardView(_ keyboardView: KeyboardView, didChangeTrackpadActive active: Bool)
    /// 触控板滑动产生的光标步进（负值向左，正值向右）
    func keyboardView(_ keyboardView: KeyboardView, didMoveCursorBy offset: Int)
    /// 九宫格左侧标点竖栏点选标点/符号
    func keyboardView(_ keyboardView: KeyboardView, didSelectT9Punctuation symbol: String)
    /// 九宫格左侧音节筛选竖栏点选音节
    func keyboardView(_ keyboardView: KeyboardView, didSelectT9Syllable syllable: IMET9Syllable)
    /// 删除键按住横向滑动：正数还原（右滑）、负数删除（左滑），单位是字符
    func keyboardView(_ keyboardView: KeyboardView, didSlideDelete steps: Int)
    /// 刚进入横向滑动删除（触感提示用）
    func keyboardViewDidBeginDeleteSlide(_ keyboardView: KeyboardView)
    /// 删除键上滑：清空拼音组合与输入框内容
    func keyboardViewDidRequestClearAll(_ keyboardView: KeyboardView)
    /// 删除键下滑：撤销刚才删除 / 清空的内容
    func keyboardViewDidRequestUndoAll(_ keyboardView: KeyboardView)
    /// 删除手势结束（抬手），据此结束撤销批次
    func keyboardViewDidEndDeleteSession(_ keyboardView: KeyboardView)
}

extension KeyboardViewDelegate {
    func keyboardView(_ keyboardView: KeyboardView, didSelectArcFanAction action: IMESettings.SwipeAction) {}
    func keyboardViewDidChangeArcFanCell(_ keyboardView: KeyboardView) {}
    func keyboardView(_ keyboardView: KeyboardView, didChangeTrackpadActive active: Bool) {}
    func keyboardView(_ keyboardView: KeyboardView, didMoveCursorBy offset: Int) {}
    func keyboardView(_ keyboardView: KeyboardView, didSelectT9Punctuation symbol: String) {}
    func keyboardView(_ keyboardView: KeyboardView, didSelectT9Syllable syllable: IMET9Syllable) {}
    func keyboardView(_ keyboardView: KeyboardView, didSlideDelete steps: Int) {}
    func keyboardViewDidBeginDeleteSlide(_ keyboardView: KeyboardView) {}
    func keyboardViewDidRequestClearAll(_ keyboardView: KeyboardView) {}
    func keyboardViewDidRequestUndoAll(_ keyboardView: KeyboardView) {}
    func keyboardViewDidEndDeleteSession(_ keyboardView: KeyboardView) {}
}

/// 按键区。所有键是一组复用的 KeyView，排布由 KeyboardGeometry 计算，触摸在这里统一处理：
/// 支持多指连打（第二指按下时第一指的字立即生效）、在字母键间滑动换键、退格长按连删、长按空格移动光标。
final class KeyboardView: UIView {
    struct Config: Equatable {
        var page: KeyboardPage = .letters
        var chineseMode = true
        var shift: ShiftState.Mode = .off
        var returnTitle = "换行"
        var returnProminent = false
        var showsGlobe = false
        var landscape = false
        var split = false
        var nineKey = false
        var t9SideRailMode: T9SideRailView.Mode = .empty
        var isComposing = false
        /// 空格键右上角角标：当前输入方案短名（全拼 / 小鹤）
        var schemeBadge: String? = nil
        /// 空格键左上角角标：当前生效的 AI 模型短名（Qwen / GPT-2 / Lite）；AI 关闭或未加载成功时不显示
        var modelBadge: String? = nil
        /// 空格键右下角角标：键盘内存占用（86/177MB）；调试开关打开时才显示
        var memoryBadge: String? = nil
        /// 空格弧滑扇形菜单是否启用
        var arcFanEnabled = false
        /// 扇形两圈十格各绑什么动作（内圈五格在前）
        var arcFanActions: [IMESettings.SwipeAction] = []
        /// 扇形格子底色不透明度（0–100，由快捷设置「扇形设置」页调节）
        var arcFanBackgroundPercent = IMESettings.defaultSpaceArcFanBackgroundPercent
        /// 字母键上下滑自定义映射；nil / 空表用出厂动作
        var letterSwipeMap: [String: IMESettings.LetterSwipe]? = nil
        /// 按键放大气泡总开关（快捷设置「按键气泡」）
        var keyPreviewEnabled = true
    }

    weak var delegate: KeyboardViewDelegate?
    /// 放大气泡，由外层视图持有（要画到候选栏上面去）
    weak var preview: KeyPreviewView?
    /// 横屏时左右让出安全区
    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }
    /// 折叠屏展开态支持左右不对称安全区（如单侧屏下镜头或侧栏）
    var leftSafeInset: CGFloat = 0 {
        didSet { if leftSafeInset != oldValue { setNeedsLayout() } }
    }
    var rightSafeInset: CGFloat = 0 {
        didSet { if rightSafeInset != oldValue { setNeedsLayout() } }
    }

    private(set) var config = Config()
    private(set) var isConfigured = false
    private var rows: [[KeySpec]] = []
    private var splitRows: [SplitRowSpec] = []
    private var specs: [KeySpec] = []
    private var keyViews: [KeyView] = []
    private var keyFrames: [KeyboardGeometry.KeyFrame] = []
    private let leftBankPlate = UIView()
    private let rightBankPlate = UIView()
    /// 九宫格左侧标点 / 音节筛选竖栏（仅在九宫格模式下按需创建，不影响全键盘冷启动）
    private var t9SideRailIfLoaded: T9SideRailView?
    private var t9SideRail: T9SideRailView {
        if let existing = t9SideRailIfLoaded { return existing }
        let rail = T9SideRailView()
        rail.onTouchDown = { [weak self] in
            guard let self else { return }
            self.delegate?.keyboardViewDidTouchDownKey(self)
        }
        rail.onSelectPunctuation = { [weak self] symbol in
            guard let self else { return }
            self.delegate?.keyboardView(self, didSelectT9Punctuation: symbol)
        }
        rail.onSelectSyllable = { [weak self] option in
            guard let self else { return }
            self.delegate?.keyboardView(self, didSelectT9Syllable: option)
        }
        addSubview(rail)
        t9SideRailIfLoaded = rail
        return rail
    }
    /// 覆盖在地球键上的原生透明 UIButton，直接绑定 `UIInputViewController.handleInputModeList(from:with:)`（`.allTouchEvents`）：
    /// UIKit 内部按 `event.touches(for: view)` 追踪按压并以该 view 的 frame 锚定输入法切换弹窗，
    /// 必须是实际接收触摸的控件（不能是 `isUserInteractionEnabled = false` 的 KeyView，也不能是整块 KeyboardView）。
    let globeButton: UIButton = {
        let button = UIButton(type: .custom)
        button.backgroundColor = .clear
        button.isHidden = true
        button.isExclusiveTouch = true
        button.accessibilityLabel = "切换输入法"
        button.accessibilityTraits = .keyboardKey
        return button
    }()

    private var touchTracker = KeyboardTouchTracker()
    private var repeatTimer: Timer?
    private var spaceTrackpadTimer: Timer?
    private(set) var isTrackpadActive = false

    /// 空格弧滑扇形菜单：遮罩与扇环都不吃触摸，铺到整个键盘。
    private let arcFanDim = SpaceArcFanMenuView.makeDimView()
    private lazy var arcFanMenu = SpaceArcFanMenuView()
    private var arcFanGeometry: SpaceArcFanGeometry?
    private var arcFanSide: SpaceArcFanSide?
    private var arcFanHighlight: SpaceArcFanCell?
    /// 扇形菜单顶部状态胶囊的内容变化（nil 隐藏）。由根视图接到最上层的浮层胶囊
    /// （组合态音节栏 / 候选栏排在键盘之上，胶囊不能放在 KeyboardView 里）
    var onArcFanStatusChange: ((SpaceArcFanStatusView.Content?) -> Void)?
    /// 按键区上方工具栏高度；扇形外半径扫到键盘顶边
    var overlayTopInset: CGFloat = 0 {
        didSet { if overlayTopInset != oldValue { setNeedsLayout() } }
    }

    static let repeatDelay: TimeInterval = 0.45
    static let repeatInterval: TimeInterval = 0.08
    static let spaceTrackpadDelay: TimeInterval = 0.35
    static let composingTrackpadStepWidth: CGFloat = 24

    override init(frame: CGRect) {
        super.init(frame: frame)
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (view: KeyboardView, _: UITraitCollection) in
            view.refreshColors()
        }
        isMultipleTouchEnabled = true
        for plate in [leftBankPlate, rightBankPlate] {
            plate.isUserInteractionEnabled = false
            plate.isHidden = true
            plate.backgroundColor = KeyboardTheme.splitBankPlate
            plate.layer.cornerRadius = 13
            plate.layer.cornerCurve = .continuous
            addSubview(plate)
        }
        globeButton.addTarget(self, action: #selector(globeButtonTouchDown), for: .touchDown)
        globeButton.addTarget(self, action: #selector(globeButtonTouchEnter), for: .touchDragEnter)
        globeButton.addTarget(self, action: #selector(globeButtonTouchEnd),
                              for: [.touchUpInside, .touchUpOutside, .touchCancel, .touchDragExit])
        addSubview(globeButton)
        for view in [arcFanDim, arcFanMenu] {
            view.isHidden = true
            addSubview(view)
        }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    /// 内存读数每秒都在变，只换空格键右下角那一个角标，不触发整盘键面重配
    func setMemoryBadge(_ text: String?) {
        guard config.memoryBadge != text else { return }
        config.memoryBadge = text
        var spaceOrdinal = 0
        for (i, spec) in specs.enumerated() where spec.action == .space {
            // 分离键盘有两个空格键，角标只挂左边那个
            if config.split && spaceOrdinal > 0 { break }
            spaceOrdinal += 1
            if i < keyViews.count {
                keyViews[i].setTrailingBottomBadge(text)
            }
        }
    }

    func apply(_ newConfig: Config, force: Bool = false) {
        let forceBuild = force || !isConfigured
        guard forceBuild || newConfig != config else { return }
        let structuralRowsChanged = forceBuild
            || newConfig.page != config.page
            || newConfig.showsGlobe != config.showsGlobe
            || newConfig.split != config.split
            || newConfig.nineKey != config.nineKey
            || newConfig.letterSwipeMap != config.letterSwipeMap
            || (newConfig.page != .letters && newConfig.chineseMode != config.chineseMode)
        let nineKeyComposingChanged = !structuralRowsChanged
            && newConfig.nineKey
            && newConfig.isComposing != config.isComposing
        isConfigured = true
        config = newConfig
        touchTracker.trackpadStepWidth = newConfig.isComposing
            ? Self.composingTrackpadStepWidth
            : KeyboardTouchTracker.defaultTrackpadStepWidth
        // 空格弧滑：满十格动作表才允许弹菜单；判向位移随键盘高度走
        touchTracker.arcFanEnabled = newConfig.arcFanEnabled && newConfig.arcFanActions.count == 10
        touchTracker.arcFanActivationDistance = max(20, bounds.height * 0.2)
        // 按键气泡开关：关闭时触摸状态机不再产出气泡，同时把已经显示的气泡收掉
        touchTracker.keyPreviewEnabled = newConfig.keyPreviewEnabled
        if !newConfig.keyPreviewEnabled { preview?.hide() }
        if structuralRowsChanged {
            cancelAllTouches()
            if newConfig.nineKey {
                rows = []
                splitRows = []
                let sampleBounds = bounds.width > 0 && bounds.height > 0
                    ? bounds
                    : CGRect(x: 0, y: 0, width: 390, height: 216)
                specs = KeyboardGeometry.layoutNineKey(
                    page: newConfig.page,
                    showsGlobe: newConfig.showsGlobe,
                    isComposing: newConfig.isComposing,
                    in: sampleBounds
                ).specs
            } else if newConfig.split {
                rows = []
                splitRows = KeyboardLayout.splitRows(for: newConfig.page, chineseMode: newConfig.chineseMode,
                                                     showsGlobe: newConfig.showsGlobe,
                                                     swipeMap: newConfig.letterSwipeMap)
                specs = splitRows.flatMap { $0.left + $0.right }
            } else {
                splitRows = []
                rows = KeyboardLayout.rows(for: newConfig.page, chineseMode: newConfig.chineseMode,
                                           showsGlobe: newConfig.showsGlobe,
                                           swipeMap: newConfig.letterSwipeMap)
                specs = rows.flatMap { $0 }
            }
            while keyViews.count < specs.count {
                let view = KeyView()
                addSubview(view)
                keyViews.append(view)
            }
            for (i, view) in keyViews.enumerated() { view.isHidden = i >= specs.count }
            setNeedsLayout()
        } else if nineKeyComposingChanged {
            // 九宫格空闲↔组合态切换时键位排布完全不变，仅「@#/分词」与「换行/重输」两键动作变化：
            // 就地更新规格与键面，保留在途数字键触摸，防止空闲起手双指重叠连打吞掉第二键。
            let sampleBounds = bounds.width > 0 && bounds.height > 0
                ? bounds
                : CGRect(x: 0, y: 0, width: 390, height: 216)
            let updatedSpecs = KeyboardGeometry.layoutNineKey(
                page: newConfig.page,
                showsGlobe: newConfig.showsGlobe,
                isComposing: newConfig.isComposing,
                in: sampleBounds
            ).specs
            if updatedSpecs.count == specs.count {
                specs = updatedSpecs
                touchTracker.updateSpecsPreservingUnchangedTouches(updatedSpecs)
            } else {
                cancelAllTouches()
                specs = updatedSpecs
                setNeedsLayout()
            }
        }
        if newConfig.nineKey {
            let rail = t9SideRail
            rail.isHidden = false
            rail.apply(newConfig.t9SideRailMode, landscape: newConfig.landscape)
        } else {
            t9SideRailIfLoaded?.isHidden = true
        }
        var spaceOrdinal = 0
        for (i, spec) in specs.enumerated() {
            var face = face(for: spec)
            if spec.action == .space, !newConfig.split || spaceOrdinal == 0 {
                // 分离键盘有两个空格键，角标只挂在左边那个
                face.cornerBadge = newConfig.schemeBadge
                face.topLeadingBadge = newConfig.modelBadge
                face.trailingBottomBadge = newConfig.memoryBadge
            }
            keyViews[i].configure(face,
                                  accessibilityLabel: accessibilityTitle(for: spec),
                                  accessibilityHint: accessibilityHint(for: spec))
            // 地球键的无障碍与触摸统一由覆盖其上的原生 globeButton 承担，避免重复朗读/命中
            keyViews[i].isAccessibilityElement = (spec.action != .globe)
            if newConfig.split, spec.action == .space {
                keyViews[i].accessibilityIdentifier = spaceOrdinal == 0 ? "spaceLeft" : "spaceRight"
                spaceOrdinal += 1
            } else {
                keyViews[i].accessibilityIdentifier = nil
            }
        }
        syncPressedStates()
        if !specs.contains(where: { $0.action == .globe }) {
            globeButton.isHidden = true
            globeButton.frame = .zero
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        if config.nineKey {
            leftBankPlate.isHidden = true
            rightBankPlate.isHidden = true
            var metrics = KeyboardGeometry.NineKeyMetrics()
            metrics.sideInset = (config.landscape ? 3 : 4) + horizontalInset
            metrics.gap = config.landscape ? 5 : 6
            metrics.rowGap = max(4, (bounds.height / 4.0 * 0.16).rounded())
            let result = KeyboardGeometry.layoutNineKey(
                page: config.page,
                showsGlobe: config.showsGlobe,
                isComposing: config.isComposing,
                in: bounds,
                metrics: metrics
            )
            keyFrames = result.frames
            let rail = t9SideRail
            rail.isHidden = false
            rail.frame = result.sideRailFrame
            bringSubviewToFront(rail)
        } else if config.split {
            t9SideRailIfLoaded?.isHidden = true
            let rowCount = max(1, splitRows.count)
            var metrics = KeyboardGeometry.SplitMetrics()
            metrics.leftSafeInset = max(horizontalInset, leftSafeInset)
            metrics.rightSafeInset = max(horizontalInset, rightSafeInset)
            metrics.rowGap = max(4, (bounds.height / CGFloat(rowCount) * 0.19).rounded())
            let result = KeyboardGeometry.layoutSplit(rows: splitRows, in: bounds, metrics: metrics)
            leftBankPlate.isHidden = false
            rightBankPlate.isHidden = false
            leftBankPlate.frame = result.leftBankFrame
            rightBankPlate.frame = result.rightBankFrame
            keyFrames = result.frames
        } else {
            t9SideRailIfLoaded?.isHidden = true
            leftBankPlate.isHidden = true
            rightBankPlate.isHidden = true
            var metrics: KeyboardGeometry.Metrics = config.landscape ? .landscape : .portrait
            metrics.sideInset += horizontalInset
            // 行距随系统给的高度走：键高约占行高的八成
            if !rows.isEmpty {
                metrics.rowGap = max(4, (bounds.height / CGFloat(rows.count) * 0.2).rounded())
            }
            keyFrames = KeyboardGeometry.layout(rows: rows, in: bounds, metrics: metrics)
        }
        // 扇形遮罩/扇环向上铺到顶部工具栏：bounds 顶部扩到 -overlayTopInset
        let overlayTop = max(0, overlayTopInset)
        let overlayWidth = bounds.width
        let overlayHeight = bounds.height + overlayTop
        for view in [arcFanDim, arcFanMenu] {
            view.bounds = CGRect(x: 0, y: -overlayTop, width: overlayWidth, height: overlayHeight)
            view.center = CGPoint(x: overlayWidth / 2, y: (bounds.height - overlayTop) / 2)
        }
        touchTracker.specs = specs
        touchTracker.frames = keyFrames
        for (i, frame) in keyFrames.enumerated() where i < keyViews.count {
            keyViews[i].frame = frame.frame
        }
        if let globeIndex = specs.firstIndex(where: { $0.action == .globe }),
           globeIndex < keyFrames.count {
            globeButton.isHidden = false
            globeButton.frame = keyFrames[globeIndex].touchFrame
            bringSubviewToFront(globeButton)
        } else {
            globeButton.isHidden = true
            globeButton.frame = .zero
        }
    }

    /// 返回当前地球键对应的原生按钮视图（供 `handleInputModeList(from:with:)` 接收触摸并锚定输入法切换弹窗）
    func globeKeyView() -> UIView? {
        globeButton.isHidden ? nil : globeButton
    }

    private func setGlobePressed(_ pressed: Bool) {
        if let globeIndex = specs.firstIndex(where: { $0.action == .globe }),
           globeIndex < keyViews.count {
            keyViews[globeIndex].isPressed = pressed
        }
    }

    @objc private func globeButtonTouchDown() {
        setGlobePressed(true)
        delegate?.keyboardViewDidTouchDownKey(self)
    }

    @objc private func globeButtonTouchEnter() {
        setGlobePressed(true)
    }

    @objc private func globeButtonTouchEnd() {
        setGlobePressed(false)
    }

    // MARK: - 键面

    /// 键帽空间有限：自定义长文本不原样塞进键帽，超过 2 个字统一显示「文本」。
    private func keyLabelTitle(forLiteral s: String) -> String {
        s.count > 2 ? "文本" : s
    }

    private func subLabelTitle(for action: KeyAction) -> String? {
        switch action {
        case .letter(let c): return String(c)
        case .symbol(let s): return PunctuationMap.subLabel(for: s, chineseMode: config.chineseMode)
        case .literal(let s): return keyLabelTitle(forLiteral: s)
        default: return nil
        }
    }

    /// 字母键底部「下滑动作」的 2 字短名。字符类原样显示，功能动作统一压成短名，
    /// 保证窄键帽上不换行、不和字母重叠。
    private func downLabelTitle(for action: KeyAction) -> String? {
        switch action {
        case .letter(let c): return String(c).uppercased()
        case .symbol(let s): return PunctuationMap.label(for: s, chineseMode: config.chineseMode)
        case .literal("\n"): return "换行"
        case .literal(let s): return keyLabelTitle(forLiteral: s)
        case .backspace: return "退格"
        case .newline: return "换行"
        case .returnKey: return "回车"
        case .space: return "空格"
        case .shift: return "上档"
        case .globe: return "切换"
        case .toggleLanguage: return "中/英"
        case .commitFirstCandidate: return "首选"
        case .clearComposition: return "清空"
        case .selectAll: return "全选"
        case .copy: return "复制"
        case .cut: return "剪切"
        case .paste: return "粘贴"
        case .voiceInput: return "语音"
        case .phrases: return "短语"
        case .clipboard: return "剪贴"
        case .quickSettings: return "设置"
        case .page(.letters): return "字母"
        case .page(.symbols): return "符号"
        case .page(.numbers): return "123"
        case .cycleInputScheme: return "方案"
        case .toggleKeyboardLayout: return "布局"
        case .cycleAIMode: return "AI"
        case .cycleCandidateStyle: return "候选"
        case .restartModel: return "重启"
        case .cycleNovaTreeCap: return "树容"
        case .toggleSyllableDisplay: return "音节"
        case .addUserWord: return "加词"
        case .manageUserWords: return "词条"
        case .letterSwipeSettings: return "滑动"
        case .openAppSettings: return "设置"
        case .clearMemory: return "清空"
        case .toggleQuickSetting(let item):
            switch item {
            case .splitKeyboard: return "分离"
            case .idlePrediction: return "联想"
            case .cloudRerank: return "云端重排"
            case .emoji: return "表情"
            case .typoCorrection: return "纠错"
            case .keyClickSound: return "按键"
            case .haptics: return "触感"
            case .keyPreview: return "气泡"
            case .candidateStyle: return "候选"
            case .inlineAlternatives: return "备选"
            case .candidateProbability: return "概率"
            case .pairedSymbols: return "成对"
            case .syllablePinyin: return "音节"
            case .spaceArcFan: return "扇形"
            case .memoryReadout: return "内存"
            case .toolbarQuickSettings: return "设置"
            case .toolbarClipboard: return "剪贴"
            case .toolbarPhrase: return "短语"
            case .toolbarVoice: return "语音"
            }
        default: return nil
        }
    }

    private func face(for spec: KeySpec) -> KeyView.Face {
        let small: CGFloat = config.landscape ? 13 : 16
        let large: CGFloat = config.landscape ? 18 : 23
        // 字母键字号对齐系统键盘（竖屏 26pt、横屏 24pt）；不再因为角标提示而缩小字母
        let letterFont: CGFloat = config.landscape ? 24 : 26
        let sub: CGFloat = config.landscape ? 9 : 10.5
        let icon: CGFloat = config.landscape ? 15 : 18
        let subTitle = spec.swipeUpAction.flatMap { subLabelTitle(for: $0) ?? downLabelTitle(for: $0) }
        var face = KeyView.Face(title: nil, subTitle: subTitle, symbolName: nil,
                                fontSize: small, subFontSize: sub, isFunction: spec.isFunctionKey)
        switch spec.action {
        case .letter(let c):
            face.letterKeyLayout = true
            face.title = config.shift == .off ? String(c) : c.uppercased()
            face.downTitle = spec.swipeDownAction.flatMap { downLabelTitle(for: $0) }
            let hasUp = subTitle != nil
            let hasDown = face.downTitle != nil
            if hasUp || hasDown {
                face.subFontSize = config.landscape ? 8.5 : 9.5
            }
            face.fontSize = letterFont
        case .t9Key(_, let letters):
            face.title = letters
            face.fontSize = config.landscape ? 14.5 : 17.5
            face.subFontSize = config.landscape ? 8.5 : 10
        case .t9Separator:
            face.title = config.isComposing ? "分词" : "@#"
            face.subTitle = config.isComposing ? nil : subTitle
            face.fontSize = config.landscape ? 13.5 : 16
            face.subFontSize = config.landscape ? 8.5 : 10
        case .t9Clear:
            face.title = "重输"
            face.fontSize = config.landscape ? 13 : 15.5
        case .symbol(let s):
            let text = PunctuationMap.label(for: s, chineseMode: config.chineseMode)
            face.title = text
            if text.count > 1 {
                face.fontSize = small + 2
            } else {
                face.fontSize = subTitle != nil ? (config.landscape ? 16 : 20) : large - 1
            }
        case .literal("\n"):
            face.title = "换行"
            face.fontSize = config.landscape ? 13 : 15.5
        case .literal(let s):
            face.title = s
            face.fontSize = s.count > 1 ? small + 2 : (config.nineKey ? (config.landscape ? 18 : 22) : large - 1)
        case .shift:
            switch config.shift {
            case .off: face.symbolName = "shift"
            case .once: face.symbolName = "shift.fill"
            case .locked: face.symbolName = "capslock.fill"
            }
            face.fontSize = icon
            face.isOn = config.shift != .off
        case .backspace:
            face.symbolName = "delete.left"
            face.fontSize = icon
        case .globe:
            face.symbolName = "globe"
            face.fontSize = icon
        case .space:
            if KeyboardSymbolCache.hasSpaceSymbol {
                face.symbolName = "space"
                face.fontSize = icon
            } else {
                face.title = config.chineseMode ? "空格" : "space"
            }
        case .returnKey:
            face.title = config.returnTitle
            face.isProminent = config.returnProminent
        case .toggleLanguage:
            face.title = config.chineseMode ? "中" : "En"
            face.badgeSuffix = config.chineseMode ? "/En" : "/中"
            face.fontSize = config.landscape ? 13 : 15
            face.subFontSize = config.landscape ? 8.5 : 9.5
        case .page(let page):
            switch page {
            case .letters: face.title = config.chineseMode ? "拼音" : "ABC"
            case .numbers: face.title = "123"
            case .symbols: face.title = config.chineseMode ? "符号" : "#+="
            }
        default:
            face.title = nil
        }
        return face
    }

    private func accessibilityTitle(for spec: KeySpec) -> String {
        switch spec.action {
        case .letter(let c): return String(c)
        case .t9Key(let digit, let letters): return "\(letters)，数字 \(digit)"
        case .t9Separator: return config.isComposing ? "分词" : "常用符号"
        case .t9Clear: return "重输"
        case .symbol(let s): return PunctuationMap.label(for: s, chineseMode: config.chineseMode)
        case .literal("\n"): return "换行"
        case .literal(let s): return s
        case .shift: return "上档"
        case .backspace: return "删除"
        case .globe: return "切换输入法"
        case .space: return "空格"
        case .returnKey: return config.returnTitle
        case .toggleLanguage: return config.chineseMode ? "中文，点按切换到英文" : "英文，点按切换到中文"
        case .page(let page):
            switch page {
            case .letters: return "字母"
            case .numbers: return "数字"
            case .symbols: return "符号"
            }
        default: return ""
        }
    }

    private func accessibilityHint(for spec: KeySpec) -> String? {
        guard let swipeUp = spec.swipeUpAction, let text = actionTitle(for: swipeUp) else { return nil }
        return "上划输入 \(text)"
    }

    /// 键面上或上划对应的显示文字（给放大气泡用）
    private func actionTitle(for action: KeyAction) -> String? {
        switch action {
        case .letter(let c): return config.shift == .off ? String(c) : c.uppercased()
        case .symbol(let s): return PunctuationMap.label(for: s, chineseMode: config.chineseMode)
        case .literal(let s): return s
        default: return nil
        }
    }

    // MARK: - 触摸

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            applyOutcome(touchTracker.begin(id: ObjectIdentifier(touch), at: touch.location(in: self)), event: event)
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            applyOutcome(
                touchTracker.move(id: ObjectIdentifier(touch), to: touch.location(in: self), at: touch.timestamp),
                event: event)
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            applyOutcome(touchTracker.end(id: ObjectIdentifier(touch), trigger: true), event: event)
        }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            applyOutcome(touchTracker.end(id: ObjectIdentifier(touch), trigger: false), event: event)
        }
    }

    /// 供单元测试按触摸标识直接驱动真实 `KeyboardView` 触摸与 `apply(_:)` 重入闭环（与 `touchesBegan/Moved/Ended` 共用同一条 `applyOutcome` 路径）
    func dispatchTouchBegin(id: AnyHashable, at point: CGPoint) {
        applyOutcome(touchTracker.begin(id: id, at: point), event: nil)
    }

    func dispatchTouchMove(id: AnyHashable, to point: CGPoint, at time: TimeInterval? = nil) {
        applyOutcome(touchTracker.move(id: id, to: point, at: time), event: nil)
    }

    func dispatchTouchEnd(id: AnyHashable, trigger: Bool = true) {
        applyOutcome(touchTracker.end(id: id, trigger: trigger), event: nil)
    }

    private func applyOutcome(_ outcome: KeyboardTouchTracker.Outcome, event: UIEvent?) {
        if outcome.didTouchDown {
            delegate?.keyboardViewDidTouchDownKey(self)
        }
        if outcome.startBackspaceRepeat {
            startRepeating()
        }
        if outcome.stopBackspaceRepeat {
            stopRepeating()
        }
        if outcome.startSpaceTrackpad {
            startSpaceTrackpadTimer()
        }
        if outcome.cancelSpaceTrackpad {
            stopSpaceTrackpadTimer()
        }
        if outcome.trackpadActivated {
            setTrackpadActive(true)
        }
        if outcome.trackpadCursorDelta != 0 {
            delegate?.keyboardView(self, didMoveCursorBy: outcome.trackpadCursorDelta)
        }
        if outcome.trackpadEnded {
            setTrackpadActive(false)
        }
        if outcome.deleteSlideBegan {
            delegate?.keyboardViewDidBeginDeleteSlide(self)
        }
        if outcome.deleteSteps != 0 {
            delegate?.keyboardView(self, didSlideDelete: outcome.deleteSteps)
        }
        if outcome.clearAll {
            delegate?.keyboardViewDidRequestClearAll(self)
        }
        if outcome.undoAll {
            delegate?.keyboardViewDidRequestUndoAll(self)
        }
        if outcome.deleteSessionEnded {
            delegate?.keyboardViewDidEndDeleteSession(self)
        }
        applyArcFan(outcome)
        for action in outcome.triggered {
            delegate?.keyboardView(self, didTrigger: action)
        }
        syncPressedStates()
        if let p = outcome.preview {
            showPreview(for: p.keyIndex, action: p.action)
        } else if outcome.hidePreview {
            preview?.hide()
        }
    }


    // MARK: - 空格弧滑扇形菜单

    /// 处理 TouchTracker 上报的弧滑事件：确认方向时弹菜单、移动时高亮命中格、抬手时执行动作。
    private func applyArcFan(_ outcome: KeyboardTouchTracker.Outcome) {
        let activated = outcome.arcFanActivatedSide != nil
        if let side = outcome.arcFanActivatedSide,
           let start = outcome.arcFanStart,
           let geometry = SpaceArcFanGeometry.make(
            viewWidth: bounds.width, viewHeight: bounds.height,
            topInset: overlayTopInset, start: start) {
            arcFanGeometry = geometry
            arcFanSide = side
            arcFanHighlight = nil
            arcFanDim.isHidden = false
            arcFanMenu.isHidden = false
            bringSubviewToFront(arcFanDim)
            bringSubviewToFront(arcFanMenu)
            redrawArcFan()
        }
        guard let side = outcome.arcFanActiveSide ?? outcome.arcFanEndedSide,
              let geometry = arcFanGeometry else {
            if outcome.arcFanEndedSide != nil {
                hideArcFan()
            } else if activated {
                // 菜单已弹出但落在空格 / 扇环外：提示「松手取消」
                notifyArcFanStatus()
            }
            return
        }
        let point = outcome.arcFanPoint ?? .zero
        let cell = SpaceArcFanLayout.cell(at: point, side: side, geometry: geometry)
        if outcome.arcFanEndedSide != nil {
            if let cell = cell {
                let slot = cell.ring * SpaceArcFanLayout.cellsPerRing + cell.index
                if slot < config.arcFanActions.count {
                    delegate?.keyboardView(self, didSelectArcFanAction: config.arcFanActions[slot])
                }
            }
            hideArcFan()
            return
        }
        // 换格才振一次：同一格内移动不重复反馈
        if cell != arcFanHighlight {
            arcFanHighlight = cell
            if cell != nil {
                delegate?.keyboardViewDidChangeArcFanCell(self)
            }
        }
        arcFanMenu.highlight(cell)
        notifyArcFanStatus()
    }

    /// 把当前高亮格同步给顶部状态胶囊：命中给动作短名（与扇面格内文字一致），
    /// 菜单已弹出但落在空格 / 扇环外时给「松手取消」。
    private func notifyArcFanStatus() {
        guard arcFanGeometry != nil, !arcFanMenu.isHidden else {
            onArcFanStatusChange?(nil)
            return
        }
        guard let cell = arcFanHighlight else {
            onArcFanStatusChange?(.cancel)
            return
        }
        let slot = cell.ring * SpaceArcFanLayout.cellsPerRing + cell.index
        guard slot < config.arcFanActions.count,
              let title = config.arcFanActions[slot].shortTitle, !title.isEmpty else {
            onArcFanStatusChange?(.cancel)
            return
        }
        onArcFanStatusChange?(.action(title))
    }

    private func redrawArcFan() {
        guard let geometry = arcFanGeometry, let side = arcFanSide else { return }
        let titles = config.arcFanActions.map { $0.shortTitle ?? "" }
        arcFanMenu.configure(side: side, geometry: geometry, titles: titles,
                             backgroundAlpha: CGFloat(config.arcFanBackgroundPercent) / 100,
                             highlighted: arcFanHighlight)
    }

    private func hideArcFan() {
        arcFanGeometry = nil
        arcFanSide = nil
        arcFanHighlight = nil
        arcFanDim.isHidden = true
        arcFanMenu.isHidden = true
        arcFanMenu.highlight(nil)
        onArcFanStatusChange?(nil)
    }

    private func syncPressedStates() {
        let pressed = touchTracker.pressedKeyIndices
        for i in 0..<min(specs.count, keyViews.count) {
            keyViews[i].isPressed = pressed.contains(i)
        }
    }

    /// 供控制器在收起键盘时安全终止长按计时、触控板状态与高亮键帽
    func cancelActiveTouches() {
        cancelAllTouches()
    }

    private func cancelAllTouches() {
        stopRepeating()
        stopSpaceTrackpadTimer()
        hideArcFan()
        touchTracker.cancelAll()
        setTrackpadActive(false)
        for i in 0..<keyViews.count {
            keyViews[i].isPressed = false
        }
        preview?.hide()
    }

    // MARK: - 空格触控板光标

    private func startSpaceTrackpadTimer() {
        stopSpaceTrackpadTimer()
        let timer = Timer(timeInterval: Self.spaceTrackpadDelay, repeats: false) { [weak self] _ in
            guard let self else { return }
            self.spaceTrackpadTimer = nil
            self.applyOutcome(self.touchTracker.activateSpaceTrackpad(), event: nil)
        }
        RunLoop.main.add(timer, forMode: .common)
        spaceTrackpadTimer = timer
    }

    private func stopSpaceTrackpadTimer() {
        spaceTrackpadTimer?.invalidate()
        spaceTrackpadTimer = nil
    }

    private func setTrackpadActive(_ active: Bool) {
        guard isTrackpadActive != active else { return }
        isTrackpadActive = active
        globeButton.isUserInteractionEnabled = !active
        let applyDimming = {
            for view in self.keyViews {
                view.isTrackpadDimmed = active
            }
            self.t9SideRailIfLoaded?.alpha = active ? 0 : 1
        }
        if window != nil {
            UIView.animate(withDuration: 0.14, delay: 0, options: [.beginFromCurrentState, .allowUserInteraction], animations: applyDimming)
        } else {
            applyDimming()
        }
        delegate?.keyboardView(self, didChangeTrackpadActive: active)
    }

    private func showPreview(for index: Int, action: KeyAction) {
        let allowsPreview = config.keyPreviewEnabled
            && (specs[index].showsPreview || specs[index].swipeUpAction == action)
        guard let preview, let container = preview.superview,
              allowsPreview, let title = actionTitle(for: action) else {
            preview?.hide()
            return
        }
        preview.show(title: title, above: convert(keyViews[index].frame, to: container))
    }

    // MARK: - 退格连删

    private func startRepeating() {
        stopRepeating()
        repeatTimer = Timer.scheduledTimer(withTimeInterval: Self.repeatDelay, repeats: false) { [weak self] _ in
            guard let self else { return }
            self.repeatTimer = Timer.scheduledTimer(withTimeInterval: Self.repeatInterval, repeats: true) { [weak self] _ in
                guard let self else { return }
                self.delegate?.keyboardView(self, didTrigger: .backspace)
            }
        }
    }

    private func stopRepeating() {
        repeatTimer?.invalidate()
        repeatTimer = nil
    }

    // 只刷新颜色，避免重建键位或打断多点触控。
    func refreshColors() {
        let plate = KeyboardTheme.splitBankPlate.resolvedColor(with: traitCollection)
        leftBankPlate.backgroundColor = plate
        rightBankPlate.backgroundColor = plate
        for key in keyViews { key.updateColors() }
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window == nil { cancelAllTouches() } else { refreshColors() }
    }
}
