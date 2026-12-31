import UIKit

protocol KeyboardViewDelegate: AnyObject {
    /// 键被触发（字母、字符、空格等在抬手时；上档、删除在按下时）
    func keyboardView(_ keyboardView: KeyboardView, didTrigger action: KeyAction)
    /// 按住删除键，每隔一小段时间来一次；tick 是第几次，从 0 数起
    func keyboardView(_ keyboardView: KeyboardView, didRepeatBackspace tick: Int)
    /// 按着删除键横着滑：count 为正再删几个字，为负放回几个
    func keyboardView(_ keyboardView: KeyboardView, didSlideBackspaceBy count: Int)
    /// 按着删除键上滑、下滑过了线，松开就做。现在没有可做的返回 false，就不出提示
    func keyboardView(_ keyboardView: KeyboardView, willPerform gesture: DeleteGesture) -> Bool
    /// 过了线以后松开了。旁白的「撤销删除」也走这两步，那时没有按着删除键
    func keyboardView(_ keyboardView: KeyboardView, didPerform gesture: DeleteGesture)
    /// 删除键抬起，或者触摸被取消了
    func keyboardViewDidEndBackspace(_ keyboardView: KeyboardView)
    /// 有键被按下（用于按键音、触感）
    func keyboardViewDidTouchDownKey(_ keyboardView: KeyboardView)
    /// 手指按到字母键上，抬起就会打出一个字母（true）；抬起了、改成上划或者触摸被取消了（false）。
    /// 总在同一次触摸打出的键（`didTrigger`）之后通知；有键打出而手指还按在字母键上时会再通知一次 true
    func keyboardView(_ keyboardView: KeyboardView, isLetterComing: Bool)
    /// 长按空格进入 / 退出触控板光标控制模式
    func keyboardView(_ keyboardView: KeyboardView, didChangeTrackpadActive active: Bool)
    /// 触控板滑动产生的光标步进（负值向左，正值向右）
    func keyboardView(_ keyboardView: KeyboardView, didMoveCursorBy offset: Int)
    /// 九宫格左侧标点竖栏点选标点/符号
    func keyboardView(_ keyboardView: KeyboardView, didSelectT9Punctuation symbol: String)
    /// 九宫格左侧音节筛选竖栏点选音节
    func keyboardView(_ keyboardView: KeyboardView, didSelectT9Syllable syllable: IMET9Syllable)
    /// 九宫格数字键触发且携带手指边缘落点邻键提示（未实现时自动回退 `didTrigger`）
    func keyboardView(_ keyboardView: KeyboardView, didTriggerT9Key digit: Character, altDigit: Character?, altPenalty: Float)
}

extension KeyboardViewDelegate {
    func keyboardView(_ keyboardView: KeyboardView, didRepeatBackspace tick: Int) {}
    func keyboardView(_ keyboardView: KeyboardView, didSlideBackspaceBy count: Int) {}
    func keyboardView(_ keyboardView: KeyboardView, willPerform gesture: DeleteGesture) -> Bool { false }
    func keyboardView(_ keyboardView: KeyboardView, didPerform gesture: DeleteGesture) {}
    func keyboardViewDidEndBackspace(_ keyboardView: KeyboardView) {}
    func keyboardView(_ keyboardView: KeyboardView, isLetterComing: Bool) {}
    func keyboardView(_ keyboardView: KeyboardView, didChangeTrackpadActive active: Bool) {}
    func keyboardView(_ keyboardView: KeyboardView, didMoveCursorBy offset: Int) {}
    func keyboardView(_ keyboardView: KeyboardView, didSelectT9Punctuation symbol: String) {}
    func keyboardView(_ keyboardView: KeyboardView, didSelectT9Syllable syllable: IMET9Syllable) {}
    func keyboardView(_ keyboardView: KeyboardView, didTriggerT9Key digit: Character, altDigit: Character?, altPenalty: Float) {
        self.keyboardView(keyboardView, didTrigger: .t9Key(digit: digit, letters: ""))
    }
}

/// 按住删除键时的节奏：先等一会儿，再每隔一小段时间报一次
final class BackspaceRepeater {
    static let delay: TimeInterval = 0.45
    static let interval: TimeInterval = 0.08

    private var timer: Timer?
    private let onRepeat: (Int) -> Void

    init(onRepeat: @escaping (Int) -> Void) { self.onRepeat = onRepeat }

    deinit { timer?.invalidate() }

    func start() {
        stop()
        timer = Timer.scheduledTimer(withTimeInterval: Self.delay, repeats: false) { [weak self] _ in
            guard let self else { return }
            var tick = 0
            self.timer = Timer.scheduledTimer(withTimeInterval: Self.interval, repeats: true) { [weak self] _ in
                defer { tick += 1 }
                self?.onRepeat(tick)
            }
        }
    }

    func stop() {
        timer?.invalidate()
        timer = nil
    }
}

/// 按键区。所有键是一组复用的 KeyView，排布由 KeyboardGeometry 计算，触摸在这里统一处理：
/// 支持多指连打（第二指按下时第一指的字立即生效）、在字母键间滑动换键、按住删除键连删和滑动、长按空格移动光标。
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
        /// 键帽上按这种双拼方案标声母和韵母；全拼、九宫格和英文是 nil
        var shuangpin: IMESettings.ShuangpinScheme?
        /// 字母键和九宫格键能上划输入数字和符号，键帽上方有小字
        var swipeUpSymbols = true
        /// 按着删除键可以滑动：左右逐字删、逐字放回，上滑清空，下滑撤销
        var deleteGestures = true
        var isComposing = false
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
            guard let self, !self.isCovered else { return }
            self.delegate?.keyboardView(self, didSelectT9Punctuation: symbol)
        }
        rail.onSelectSyllable = { [weak self] option in
            guard let self, !self.isCovered else { return }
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
    private lazy var backspaceRepeater = BackspaceRepeater { [weak self] tick in
        guard let self else { return }
        self.touchTracker.deleteDidRepeat()
        self.delegate?.keyboardView(self, didRepeatBackspace: tick)
    }
    /// 按下删除键通知过，还没有通知抬起
    private var isDeleting = false
    /// 旁白用不了滑动手势，在删除键上另给两个操作
    private lazy var deleteActions = [
        UIAccessibilityCustomAction(name: "清空") { [weak self] _ in
            guard let self, !self.isCovered, !self.isDeleting else { return false }
            self.delegate?.keyboardView(self, didTrigger: .backspace)
            self.delegate?.keyboardView(self, didPerform: .clear)
            self.delegate?.keyboardViewDidEndBackspace(self)
            return true
        },
        // 手指下滑时按下的那一下免不了先删一个字，这里不用
        UIAccessibilityCustomAction(name: "撤销删除") { [weak self] _ in
            guard let self, !self.isCovered, !self.isDeleting,
                  self.delegate?.keyboardView(self, willPerform: .undo) == true else { return false }
            self.delegate?.keyboardView(self, didPerform: .undo)
            return true
        },
    ]
    private var spaceTrackpadTimer: Timer?
    private(set) var isTrackpadActive = false
    private var isLetterComing = false

    static let spaceTrackpadDelay: TimeInterval = 0.35
    static let composingTrackpadStepWidth: CGFloat = 24

    override init(frame: CGRect) {
        super.init(frame: frame)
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
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func apply(_ newConfig: Config, force: Bool = false) {
        let forceBuild = force || !isConfigured
        guard forceBuild || newConfig != config else { return }
        let structuralRowsChanged = forceBuild
            || newConfig.page != config.page
            || newConfig.showsGlobe != config.showsGlobe
            || newConfig.split != config.split
            || newConfig.nineKey != config.nineKey
            || newConfig.swipeUpSymbols != config.swipeUpSymbols
            || (newConfig.page != .letters && newConfig.chineseMode != config.chineseMode)
        let nineKeyComposingChanged = !structuralRowsChanged
            && newConfig.nineKey
            && newConfig.isComposing != config.isComposing
        isConfigured = true
        config = newConfig
        touchTracker.deleteGestures = newConfig.deleteGestures
        touchTracker.trackpadStepWidth = newConfig.isComposing
            ? Self.composingTrackpadStepWidth
            : KeyboardTouchTracker.defaultTrackpadStepWidth
        if structuralRowsChanged {
            cancelAllTouches()
            if newConfig.nineKey {
                rows = []
                splitRows = []
                let sampleBounds = bounds.width > 0 && bounds.height > 0
                    ? bounds
                    : CGRect(x: 0, y: 0, width: 390, height: 216)
                installSpecs(KeyboardGeometry.layoutNineKey(
                    page: newConfig.page,
                    showsGlobe: newConfig.showsGlobe,
                    isComposing: newConfig.isComposing,
                    in: sampleBounds
                ).specs)
            } else if newConfig.split {
                rows = []
                splitRows = KeyboardLayout.splitRows(for: newConfig.page, chineseMode: newConfig.chineseMode,
                                                     showsGlobe: newConfig.showsGlobe)
                installSpecs(splitRows.flatMap { $0.left + $0.right })
            } else {
                splitRows = []
                rows = KeyboardLayout.rows(for: newConfig.page, chineseMode: newConfig.chineseMode,
                                           showsGlobe: newConfig.showsGlobe)
                installSpecs(rows.flatMap { $0 })
            }
        } else if nineKeyComposingChanged {
            // 九宫格空闲↔组合态切换时键位排布完全不变，仅「@#/分词」与「换行/重输」两键动作变化：
            // 就地更新规格与键面，保留在途数字键触摸，防止空闲起手双指重叠连打吞掉第二键。
            let sampleBounds = bounds.width > 0 && bounds.height > 0
                ? bounds
                : CGRect(x: 0, y: 0, width: 390, height: 216)
            let updatedSpecs = followingSwipeSetting(KeyboardGeometry.layoutNineKey(
                page: newConfig.page,
                showsGlobe: newConfig.showsGlobe,
                isComposing: newConfig.isComposing,
                in: sampleBounds
            ).specs)
            if updatedSpecs.count == specs.count {
                specs = updatedSpecs
                touchTracker.updateKeys(specs: updatedSpecs, frames: keyFrames)
                endLostDelete()
            } else {
                cancelAllTouches()
                installSpecs(updatedSpecs)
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
            keyViews[i].configure(face(for: spec),
                                  accessibilityLabel: accessibilityTitle(for: spec),
                                  accessibilityHint: accessibilityHint(for: spec),
                                  accessibilityValue: spec.action == .shift ? shiftAccessibilityValue : nil)
            // 地球键的无障碍与触摸统一由覆盖其上的原生 globeButton 承担，避免重复朗读/命中
            keyViews[i].isAccessibilityElement = (spec.action != .globe)
            keyViews[i].accessibilityCustomActions = spec.action == .backspace && newConfig.deleteGestures ? deleteActions : nil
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
        arrangeKeys()
    }

    /// 换一套键：键帽、排布和触摸状态机当场一起换好，不等下一次排布。
    /// 已经排着队的触摸会赶在排布之前派发，那时还用旧页面的排布就会按错键
    private func installSpecs(_ newSpecs: [KeySpec]) {
        specs = followingSwipeSetting(newSpecs)
        while keyViews.count < specs.count {
            let view = KeyView()
            addSubview(view)
            keyViews.append(view)
        }
        for (i, view) in keyViews.enumerated() { view.isHidden = i >= specs.count }
        arrangeKeys()
    }

    /// 键位表里的键按「上划输入数字和符号」的设置取舍。换键都经过这里，加了新键位也不会漏
    private func followingSwipeSetting(_ newSpecs: [KeySpec]) -> [KeySpec] {
        config.swipeUpSymbols ? newSpecs : newSpecs.map(\.withoutSwipeUpSymbol)
    }

    /// 按现在的键位和大小排布所有键，并同步给触摸状态机
    private func arrangeKeys() {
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
        touchTracker.updateKeys(specs: specs, frames: keyFrames)
        endLostDelete()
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

    private func subLabelTitle(for action: KeyAction) -> String? {
        switch action {
        case .letter(let c): return String(c)
        case .symbol(let s): return PunctuationMap.subLabel(for: s, chineseMode: config.chineseMode)
        case .literal(let s): return s
        default: return nil
        }
    }

    private func shuangpinKey(for letter: Character) -> ShuangpinKeymap.Key? {
        config.shuangpin.flatMap { ShuangpinKeymap.keymap(for: $0)?.keys[String(letter)] }
    }

    /// 键帽上只有一个字母时的字号，和系统拼音键盘一样大（在 iOS 27.3 上量的：竖屏小写 25、大写 22，横屏 22、19）
    private var plainLetterSize: CGFloat {
        let lowercase = config.shift == .off
        return config.landscape ? (lowercase ? 22 : 19) : (lowercase ? 25 : 22)
    }

    private func face(for spec: KeySpec) -> KeyView.Face {
        let small: CGFloat = config.landscape ? 13 : 16
        let large: CGFloat = config.landscape ? 18 : 23
        let sub: CGFloat = config.landscape ? 9 : 10.5
        let icon: CGFloat = config.landscape ? 15 : 18
        let subTitle = spec.swipeUpAction.flatMap { subLabelTitle(for: $0) }
        var face = KeyView.Face(title: nil, subTitle: subTitle, symbolName: nil,
                                fontSize: small, subFontSize: sub, isFunction: spec.isFunctionKey)
        switch spec.action {
        case .letter(let c):
            face.title = config.shift == .off ? String(c) : c.uppercased()
            face.shuangpin = shuangpinKey(for: c)
            if face.shuangpin != nil {
                face.fontSize = subTitle != nil ? (config.landscape ? 14 : 18) : (config.landscape ? 17 : 22)
                face.subFontSize = config.landscape ? 8.5 : 9.5
            } else {
                face.fontSize = subTitle != nil ? (config.landscape ? 16 : 22) : plainLetterSize
            }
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
        }
        return face
    }

    /// 上档键的图标变了，旁白要听得出来
    private var shiftAccessibilityValue: String {
        switch config.shift {
        case .off: return "小写"
        case .once: return "下一个字母大写"
        case .locked: return "大写锁定"
        }
    }

    private func accessibilityTitle(for spec: KeySpec) -> String {
        switch spec.action {
        case .letter(let c): return config.shift == .off ? String(c) : c.uppercased()
        case .t9Key(let digit, let letters): return spec.swipeUpAction == nil ? letters : "\(letters)，数字 \(digit)"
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
        }
    }

    private func accessibilityHint(for spec: KeySpec) -> String? {
        var hints: [String] = []
        if case .letter(let c) = spec.action, let key = shuangpinKey(for: c) {
            if let initial = key.initial { hints.append("声母 \(initial)") }
            hints.append("韵母 \(key.finals.joined(separator: "、"))")
        }
        if let swipeUp = spec.swipeUpAction, let text = actionTitle(for: swipeUp) {
            hints.append("上划输入 \(text)")
        }
        return hints.isEmpty ? nil : hints.joined(separator: "，")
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
        // 同一批到的几个按下，系统给的是没有先后的集合
        let begun = touches.map { (touch: $0, point: $0.location(in: self)) }
        let order = KeyboardTouchTracker.beginOrder(times: begun.map(\.touch.timestamp),
                                                    isSpace: begun.map { touchTracker.isSpaceKey(at: $0.point) })
        for index in order {
            beginTouch(id: ObjectIdentifier(begun[index].touch), at: begun[index].point, event: event)
        }
    }

    private func beginTouch(id: AnyHashable, at point: CGPoint, event: UIEvent?) {
        // 面板盖上来之前就排着队的按下，盖住以后才派发到这里
        guard !isCovered else { return }
        let held = touchTracker.commitHeldModeKey()
        if !held.triggered.isEmpty {
            applyOutcome(held, event: event)
            // 刚换到的是符号面板：按键区已经被盖住了
            guard !isCovered else { return }
        }
        applyOutcome(touchTracker.begin(id: id, at: point), event: event)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            applyOutcome(touchTracker.move(id: ObjectIdentifier(touch), to: touch.location(in: self)), event: event)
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
        beginTouch(id: id, at: point, event: nil)
    }

    func dispatchTouchMove(id: AnyHashable, to point: CGPoint) {
        applyOutcome(touchTracker.move(id: id, to: point), event: nil)
    }

    func dispatchTouchEnd(id: AnyHashable, trigger: Bool = true) {
        applyOutcome(touchTracker.end(id: id, trigger: trigger), event: nil)
    }

    private func applyOutcome(_ outcome: KeyboardTouchTracker.Outcome, event: UIEvent?) {
        if outcome.didTouchDown {
            delegate?.keyboardViewDidTouchDownKey(self)
        }
        if let gesture = outcome.firedDelete {
            delegate?.keyboardView(self, didPerform: gesture)
        }
        if outcome.deleteEnded {
            endDelete()
        }
        if outcome.startBackspaceRepeat {
            isDeleting = true
            backspaceRepeater.start()
        }
        if outcome.stopBackspaceRepeat {
            backspaceRepeater.stop()
        }
        if outcome.deleteSteps != 0 {
            delegate?.keyboardView(self, didSlideBackspaceBy: outcome.deleteSteps)
        }
        if let gesture = outcome.armedDelete, delegate?.keyboardView(self, willPerform: gesture) == true {
            showDeleteHint(gesture)
        }
        if outcome.disarmedDelete {
            preview?.hide()
        }
        // 先停后开：按下第二个空格时，一次结果里既要停掉前一个空格的计时，又要给这一个开始计时
        if outcome.cancelSpaceTrackpad {
            stopSpaceTrackpadTimer()
        }
        if outcome.startSpaceTrackpad {
            startSpaceTrackpadTimer()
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
        for (idx, action) in outcome.triggered.enumerated() {
            if case .t9Key(let digit, _) = action, let hint = outcome.triggeredT9Hints[idx] {
                delegate?.keyboardView(self, didTriggerT9Key: digit, altDigit: hint.altDigit, altPenalty: hint.penalty)
            } else {
                delegate?.keyboardView(self, didTrigger: action)
            }
        }
        notifyLetterComing(again: !outcome.triggered.isEmpty)
        syncPressedStates()
        if let p = outcome.preview, touchTracker.isHolding(p) {
            showPreview(for: p.keyIndex, action: p.action)
        } else if outcome.preview != nil || outcome.hidePreview {
            preview?.hide()
        }
    }

    private func syncPressedStates() {
        let pressed = touchTracker.pressedKeyIndices
        for i in 0..<min(specs.count, keyViews.count) {
            keyViews[i].isPressed = pressed.contains(i)
        }
    }

    private func notifyLetterComing(again: Bool = false) {
        let coming = touchTracker.isLetterComing
        guard coming != isLetterComing || (coming && again) else { return }
        isLetterComing = coming
        delegate?.keyboardView(self, isLetterComing: coming)
    }

    /// 供控制器在收起键盘时安全终止长按计时、触控板状态与高亮键帽
    func cancelActiveTouches() {
        cancelAllTouches()
    }

    private func cancelAllTouches() {
        stopSpaceTrackpadTimer()
        touchTracker.cancelAll()
        endLostDelete()
        notifyLetterComing()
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
        guard let preview, let container = preview.superview,
              specs.indices.contains(index), keyViews.indices.contains(index),
              specs[index].showsPreview || specs[index].swipeUpAction == action,
              let title = actionTitle(for: action) else {
            preview?.hide()
            return
        }
        preview.show(title: title, above: convert(keyViews[index].frame, to: container))
    }

    // MARK: - 删除键

    private func endDelete() {
        backspaceRepeater.stop()
        guard isDeleting else { return }
        isDeleting = false
        delegate?.keyboardViewDidEndBackspace(self)
    }

    /// 键位换掉、键盘被盖住时，触摸状态机会丢掉按着的手指，不会再有抬起
    private func endLostDelete() {
        if !touchTracker.isHoldingDelete { endDelete() }
    }

    private func showDeleteHint(_ gesture: DeleteGesture) {
        guard let preview, let container = preview.superview,
              let index = specs.firstIndex(where: { $0.action == .backspace }), keyViews.indices.contains(index) else { return }
        preview.show(title: gesture == .clear ? "松开清空" : "松开撤销",
                     above: convert(keyViews[index].frame, to: container), isHint: true)
    }

    // MARK: - 被面板盖住

    /// 按键区看不见或者关掉了交互（被设置、候选网格、符号、语音等面板盖住）
    private var isCovered: Bool { isHidden || !isUserInteractionEnabled }

    // 系统不会因为视图隐藏或关掉交互就取消已经按下的手指。在这里统一作废，以后加新面板也不会漏：
    // 不然按住退格时打开面板，连删会在用户看不见的地方一直删
    override var isHidden: Bool {
        didSet { if isHidden, !oldValue { cancelAllTouches() } }
    }

    override var isUserInteractionEnabled: Bool {
        didSet { if !isUserInteractionEnabled, oldValue { cancelAllTouches() } }
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window == nil { cancelAllTouches() }
    }
}
