import UIKit

/// 没在输入时候选栏位置上的工具条：
/// - 默认：左边是快捷设置按钮 + 状态文字，右边是收起键盘；
/// - 快捷设置面板展开时：左边变为返回 `<`，中间显示面板标题或提示，右边变为关闭 `⊗`（同元输入法两级防误触交互）。
final class IdleToolbarView: UIView {
    /// 折叠屏展开态右上角形态快捷切换按钮
    enum UnfoldedAccessory: Equatable {
        case hidden
        case splitKeyboard(isSplit: Bool)
        case nineKeyHandedness(rightHanded: Bool)
    }

    private let settingsButton = SafeHitButton(type: .system)
    private let clipboardButton = SafeHitButton(type: .system)
    private let phraseButton = SafeHitButton(type: .system)
    private let statusLabel = UILabel()
    private let voiceButton = SafeHitButton(type: .system)
    private let splitButton = SafeHitButton(type: .system)
    private let dismissButton = UIButton(type: .system)

    var onToggleSettings: (() -> Void)?
    var onToggleClipboard: (() -> Void)?
    var onTogglePhrase: (() -> Void)?
    var onToggleVoice: (() -> Void)?
    var onToggleSplit: (() -> Void)?
    var onDismiss: (() -> Void)?
    var onSelectIdlePrediction: ((String) -> Void)?

    private var isPanelOpen = false
    private var showsVoiceButton = false
    /// 剪贴板 / 常用语键：设置里关掉就不显示；面板展开时对应键点亮，再点一次收起
    private var showsClipboardButton = false
    private var showsPhraseButton = false
    private var isClipboardActive = false
    private var isPhraseActive = false
    /// 左上角快捷设置（齿轮）键是否显示；面板展开时的返回箭头不受影响
    private var showsSettingsButton = true
    private var isVoiceActive = false
    private var unfoldedAccessory: UnfoldedAccessory = .hidden
    private var normalStatus = ""
    private var panelNotice: String?
    /// 扇形菜单状态胶囊浮在状态槽位上时，暂时藏掉工具栏自己的状态文字（收起后恢复）
    private var isStatusSuppressed = false
    private var idlePredictions: [String] = []
    /// 仅在开启「空闲态显示下一词联想」且有词可展时按需创建，关闭状态下零冷启动视图开销
    private var predictionScrollView: TouchCancellingScrollView?
    private static let predictionFont = UIFont.systemFont(ofSize: 16, weight: .regular)
    private var predictionButtons: [PredictionControl] = []

    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)

        settingsButton.tintColor = KeyboardTheme.keyText
        settingsButton.addAction(UIAction { [weak self] _ in self?.onToggleSettings?() }, for: .touchUpInside)
        addSubview(settingsButton)

        clipboardButton.tintColor = KeyboardTheme.keyText
        clipboardButton.setImage(
            KeyboardSymbolCache.image(named: "doc.on.clipboard", pointSize: 15.5), for: .normal)
        clipboardButton.accessibilityLabel = "剪贴板"
        clipboardButton.addAction(UIAction { [weak self] _ in self?.onToggleClipboard?() }, for: .touchUpInside)
        addSubview(clipboardButton)

        phraseButton.tintColor = KeyboardTheme.keyText
        phraseButton.setImage(
            KeyboardSymbolCache.image(named: "text.bubble", pointSize: 15.5), for: .normal)
        phraseButton.accessibilityLabel = "常用语"
        phraseButton.addAction(UIAction { [weak self] _ in self?.onTogglePhrase?() }, for: .touchUpInside)
        addSubview(phraseButton)

        statusLabel.font = .systemFont(ofSize: 13, weight: .regular)
        statusLabel.textColor = KeyboardTheme.secondaryText
        statusLabel.adjustsFontSizeToFitWidth = true
        statusLabel.minimumScaleFactor = 0.8
        addSubview(statusLabel)

        voiceButton.addAction(UIAction { [weak self] _ in self?.onToggleVoice?() }, for: .touchUpInside)
        addSubview(voiceButton)

        splitButton.addAction(UIAction { [weak self] _ in self?.onToggleSplit?() }, for: .touchUpInside)
        addSubview(splitButton)

        dismissButton.tintColor = KeyboardTheme.keyText
        dismissButton.addAction(UIAction { [weak self] _ in
            guard let self else { return }
            if self.isPanelOpen {
                self.onToggleSettings?()
            } else {
                self.onDismiss?()
            }
        }, for: .touchUpInside)
        addSubview(dismissButton)

        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (view: IdleToolbarView, _: UITraitCollection) in
            view.refreshColors()
        }
        applyAppearance()
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil { refreshColors() }
    }

    func refreshColors() {
        applyAppearance()
        for chip in predictionButtons { chip.refreshColors() }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func setStatus(_ text: String) {
        normalStatus = text
        if !isPanelOpen {
            statusLabel.text = text
        }
    }

    func setSplitControl(visible: Bool, isSplit: Bool) {
        setUnfoldedAccessory(visible ? .splitKeyboard(isSplit: isSplit) : .hidden)
    }

    func setUnfoldedAccessory(_ accessory: UnfoldedAccessory) {
        guard accessory != unfoldedAccessory else { return }
        unfoldedAccessory = accessory
        applyAppearance()
    }

    /// 左上角快捷设置（齿轮）键显不显示；面板展开时的返回箭头不受影响
    func setSettingsControl(visible: Bool) {
        guard visible != showsSettingsButton else { return }
        showsSettingsButton = visible
        applyAppearance()
        setNeedsLayout()
    }

    /// 剪贴板键显隐与展开态（与语音键一样，再点一次收起）
    func setClipboardControl(visible: Bool, active: Bool) {
        guard visible != showsClipboardButton || active != isClipboardActive else { return }
        showsClipboardButton = visible
        isClipboardActive = active
        applyAppearance()
    }

    /// 常用语键显隐与展开态
    func setPhraseControl(visible: Bool, active: Bool) {
        guard visible != showsPhraseButton || active != isPhraseActive else { return }
        showsPhraseButton = visible
        isPhraseActive = active
        applyAppearance()
    }

    func setVoiceControl(visible: Bool, active: Bool) {
        guard visible != showsVoiceButton || active != isVoiceActive else { return }
        showsVoiceButton = visible
        isVoiceActive = active
        applyAppearance()
    }

    func setPanelOpen(_ open: Bool, notice: String? = nil) {
        guard open != isPanelOpen || notice != panelNotice else {
            if !open { statusLabel.text = normalStatus }
            return
        }
        isPanelOpen = open
        panelNotice = notice
        applyAppearance()
    }

    /// 设置直板/常规空闲态顶栏的下一词联想列表；传空数组时恢复展示原状态文字
    func setIdlePredictions(_ words: [String]) {
        guard words != idlePredictions else { return }
        idlePredictions = words
        rebuildPredictionButtonsIfNeeded()
        updateMiddleVisibility()
        setNeedsLayout()
    }

    private func ensurePredictionScrollView() -> TouchCancellingScrollView {
        if let existing = predictionScrollView { return existing }
        let scroll = TouchCancellingScrollView()
        scroll.showsHorizontalScrollIndicator = false
        scroll.showsVerticalScrollIndicator = false
        scroll.alwaysBounceHorizontal = true
        scroll.delaysContentTouches = false
        // iOS 26 的上下边缘虚化会覆盖整条低高度联想栏。
        scroll.hideEdgeEffects()
        scroll.accessibilityIdentifier = "idlePredictionScroll"
        addSubview(scroll)
        predictionScrollView = scroll
        return scroll
    }

    private func rebuildPredictionButtonsIfNeeded() {
        guard !idlePredictions.isEmpty else {
            for btn in predictionButtons { btn.isHidden = true }
            return
        }
        let scroll = ensurePredictionScrollView()
        while predictionButtons.count < idlePredictions.count {
            let button = PredictionControl(frame: .zero)
            button.label.font = Self.predictionFont
            let idx = predictionButtons.count
            button.addAction(UIAction { [weak self] _ in
                guard let self, idx < self.idlePredictions.count else { return }
                self.onSelectIdlePrediction?(self.idlePredictions[idx])
            }, for: .touchUpInside)
            scroll.addSubview(button)
            predictionButtons.append(button)
        }
        for (idx, button) in predictionButtons.enumerated() {
            if idx < idlePredictions.count {
                let word = idlePredictions[idx]
                button.isHidden = false
                button.label.text = word
                button.accessibilityLabel = word
                button.accessibilityIdentifier = "idlePrediction-\(idx)"
            } else {
                button.isHidden = true
            }
        }
        scroll.setContentOffset(.zero, animated: false)
    }

    private func updateMiddleVisibility() {
        let showPredictions = !isPanelOpen && !idlePredictions.isEmpty
        // 扇形菜单胶囊浮上来时连状态文字一起藏掉，避免两层字叠在顶部条正中
        statusLabel.isHidden = showPredictions || isStatusSuppressed
        predictionScrollView?.isHidden = !showPredictions || isStatusSuppressed
    }

    /// 扇形菜单状态胶囊出现 / 消失时调用：藏掉 / 恢复工具栏状态文字与联想词。
    func setStatusSuppressed(_ suppressed: Bool) {
        guard suppressed != isStatusSuppressed else { return }
        isStatusSuppressed = suppressed
        updateMiddleVisibility()
    }

    private func applyAppearance() {
        let ink = KeyboardTheme.keyText.resolvedColor(with: traitCollection)
        let activeInk = KeyboardTheme.pinnedText.resolvedColor(with: traitCollection)
        settingsButton.tintColor = ink
        dismissButton.tintColor = ink
        if isPanelOpen {
            settingsButton.setImage(KeyboardSymbolCache.image(named: "chevron.left", pointSize: 16), for: .normal)
            settingsButton.accessibilityLabel = "返回键盘"

            clipboardButton.isHidden = true
            phraseButton.isHidden = true
            voiceButton.isHidden = true
            splitButton.isHidden = true

            dismissButton.setImage(KeyboardSymbolCache.image(named: "xmark.circle", pointSize: 17), for: .normal)
            dismissButton.accessibilityLabel = "关闭设置"

            if let notice = panelNotice, !notice.isEmpty {
                statusLabel.text = notice
                statusLabel.font = .systemFont(ofSize: 12.5, weight: .medium)
                statusLabel.textColor = activeInk
            } else {
                statusLabel.text = "快捷设置"
                statusLabel.font = .systemFont(ofSize: 13.5, weight: .medium)
                statusLabel.textColor = ink
            }
        } else {
            settingsButton.setImage(KeyboardSymbolCache.image(named: "gearshape", pointSize: 16), for: .normal)
            settingsButton.accessibilityLabel = "快捷设置"
            settingsButton.isHidden = !showsSettingsButton

            clipboardButton.isHidden = !showsClipboardButton
            if showsClipboardButton {
                clipboardButton.tintColor = isClipboardActive ? activeInk : ink
                clipboardButton.accessibilityValue = isClipboardActive ? "已展开" : nil
            }

            phraseButton.isHidden = !showsPhraseButton
            if showsPhraseButton {
                phraseButton.tintColor = isPhraseActive ? activeInk : ink
                phraseButton.accessibilityValue = isPhraseActive ? "已展开" : nil
            }

            voiceButton.isHidden = !showsVoiceButton
            if showsVoiceButton {
                let symbol = isVoiceActive ? "mic.fill" : "mic"
                voiceButton.setImage(KeyboardSymbolCache.image(named: symbol, pointSize: 15.5), for: .normal)
                voiceButton.tintColor = isVoiceActive ? activeInk : ink
                voiceButton.accessibilityLabel = isVoiceActive ? "完成语音输入" : "语音输入"
            }

            switch unfoldedAccessory {
            case .hidden:
                splitButton.isHidden = true
            case .splitKeyboard(let isSplit):
                splitButton.isHidden = false
                let symbol = isSplit ? "rectangle.split.2x1.fill" : "rectangle.split.2x1"
                splitButton.setImage(KeyboardSymbolCache.image(named: symbol, pointSize: 15.5), for: .normal)
                splitButton.tintColor = isSplit ? activeInk : ink
                splitButton.accessibilityLabel = isSplit ? "合并键盘" : "分离键盘"
                splitButton.accessibilityValue = isSplit ? "当前为两侧分离" : "当前为整排合并"
            case .nineKeyHandedness(let rightHanded):
                splitButton.isHidden = false
                splitButton.setImage(KeyboardSymbolCache.image(named: "arrow.left.arrow.right", pointSize: 15), for: .normal)
                splitButton.tintColor = ink
                splitButton.accessibilityLabel = "切换左右手九宫格"
                splitButton.accessibilityValue = rightHanded ? "当前九宫格居右" : "当前九宫格居左"
            }

            dismissButton.setImage(KeyboardSymbolCache.image(named: "keyboard.chevron.compact.down", pointSize: 16), for: .normal)
            dismissButton.accessibilityLabel = "收起键盘"

            statusLabel.text = normalStatus
            statusLabel.font = .systemFont(ofSize: 13, weight: .regular)
            statusLabel.textColor = KeyboardTheme.secondaryText.resolvedColor(with: traitCollection)
        }
        updateMiddleVisibility()
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let rightWidth: CGFloat = 48
        let splitWidth: CGFloat = 42
        let voiceWidth: CGFloat = 42
        let phraseWidth: CGFloat = 42
        let clipboardWidth: CGFloat = 42
        let leftWidth: CGFloat = 42
        let deadZone: CGFloat = isPanelOpen ? 0 : (bounds.height >= 46 ? 6 : 3)
        // 视觉上与文字、右侧收起按钮严格同高垂直居中；未展开面板时底部留出 6pt 防误触死区，避免敲击正下方首行键时误触
        settingsButton.bottomDeadZone = deadZone
        clipboardButton.bottomDeadZone = deadZone
        phraseButton.bottomDeadZone = deadZone
        voiceButton.bottomDeadZone = deadZone
        splitButton.bottomDeadZone = deadZone
        settingsButton.frame = CGRect(
            x: horizontalInset + 4,
            y: 0,
            width: leftWidth,
            height: bounds.height
        )
        dismissButton.frame = CGRect(
            x: bounds.maxX - horizontalInset - rightWidth,
            y: 0,
            width: rightWidth,
            height: bounds.height
        )
        var trailingLimitX = dismissButton.frame.minX
        if !splitButton.isHidden {
            splitButton.frame = CGRect(
                x: trailingLimitX - splitWidth,
                y: 0,
                width: splitWidth,
                height: bounds.height
            )
            trailingLimitX = splitButton.frame.minX
        } else {
            splitButton.frame = .zero
        }
        if !voiceButton.isHidden {
            voiceButton.frame = CGRect(
                x: trailingLimitX - voiceWidth,
                y: 0,
                width: voiceWidth,
                height: bounds.height
            )
            trailingLimitX = voiceButton.frame.minX
        } else {
            voiceButton.frame = .zero
        }
        if !phraseButton.isHidden {
            phraseButton.frame = CGRect(
                x: trailingLimitX - phraseWidth,
                y: 0,
                width: phraseWidth,
                height: bounds.height
            )
            trailingLimitX = phraseButton.frame.minX
        } else {
            phraseButton.frame = .zero
        }
        if !clipboardButton.isHidden {
            clipboardButton.frame = CGRect(
                x: trailingLimitX - clipboardWidth,
                y: 0,
                width: clipboardWidth,
                height: bounds.height
            )
            trailingLimitX = clipboardButton.frame.minX
        } else {
            clipboardButton.frame = .zero
        }
        let labelX = settingsButton.isHidden ? horizontalInset + 4 : settingsButton.frame.maxX + 4
        let middleRect = CGRect(
            x: labelX,
            y: 0,
            width: max(0, trailingLimitX - labelX - 8),
            height: bounds.height
        )
        statusLabel.frame = middleRect
        if let scroll = predictionScrollView, !scroll.isHidden {
            scroll.frame = middleRect
            let pillH = max(24, min(32, bounds.height - 10))
            let pillY = floor((bounds.height - pillH) / 2)
            let gap: CGFloat = 6
            var x: CGFloat = 0
            for idx in 0..<idlePredictions.count where idx < predictionButtons.count {
                let btn = predictionButtons[idx]
                btn.bottomDeadZone = deadZone > 0 ? 3 : 0
                let textW = ceil((idlePredictions[idx] as NSString).size(withAttributes: [.font: Self.predictionFont]).width)
                let w = max(38, textW + 20)
                btn.frame = CGRect(x: x, y: pillY, width: w, height: pillH)
                x += w + gap
            }
            scroll.contentSize = CGSize(width: max(0, x - gap), height: middleRect.height)
        }
    }
}

/// 不使用系统按钮的标题过渡或材质层。文字始终在不透明的动态底色上方。
private final class PredictionControl: UIControl {
    let label = UILabel()
    var bottomDeadZone: CGFloat = 0

    override init(frame: CGRect) {
        super.init(frame: frame)
        isAccessibilityElement = true
        accessibilityTraits = .button
        backgroundColor = KeyboardTheme.letterKey
        layer.cornerRadius = 8
        layer.cornerCurve = .continuous
        label.textColor = KeyboardTheme.keyText
        label.textAlignment = .center
        label.isUserInteractionEnabled = false
        addSubview(label)
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (view: PredictionControl, _: UITraitCollection) in
            view.refreshColors()
        }
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    override var isHighlighted: Bool {
        didSet { refreshColors() }
    }

    func refreshColors() {
        let fill = isHighlighted ? KeyboardTheme.letterKeyPressed : KeyboardTheme.letterKey
        backgroundColor = fill.resolvedColor(with: traitCollection)
        label.textColor = KeyboardTheme.keyText.resolvedColor(with: traitCollection)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        label.frame = bounds
    }

    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
        point.y < bounds.height - bottomDeadZone && super.point(inside: point, with: event)
    }
}

private final class SafeHitButton: UIButton {
    var bottomDeadZone: CGFloat = 0

    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
        guard point.y < bounds.height - bottomDeadZone else { return false }
        return super.point(inside: point, with: event)
    }
}
