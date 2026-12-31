import UIKit

/// 没在输入时候选栏位置上的工具条：
/// - 默认：左边是快捷设置按钮，右边是收起键盘；中间依次看有没有提示（词库、模型有新版等）、下一词联想，都没有就是状态文字；
/// - 快捷设置面板展开时：左边变为返回 `<`，中间显示面板标题或提示，右边变为关闭 `⊗`（同元输入法两级防误触交互）。
final class IdleToolbarView: UIView, UIScrollViewDelegate {
    /// 折叠屏展开态右上角形态快捷切换按钮
    enum UnfoldedAccessory: Equatable {
        case hidden
        case splitKeyboard(isSplit: Bool)
        case nineKeyHandedness(rightHanded: Bool)
    }

    private let settingsButton = SafeHitButton(type: .system)
    private let statusLabel = UILabel()
    private let restoreOriginalButton = SafeHitButton(type: .system)
    private let undoDeletionButton = SafeHitButton(type: .system)
    private let heldVoiceButton = SafeHitButton(type: .system)
    private let voiceButton = SafeHitButton(type: .system)
    private let splitButton = SafeHitButton(type: .system)
    private let dismissButton = UIButton(type: .system)

    var onToggleSettings: (() -> Void)?
    var onRestoreOriginal: (() -> Void)?
    var onUndoDeletion: (() -> Void)?
    var onRestoreHeldVoice: (() -> Void)?
    var onToggleVoice: (() -> Void)?
    var onToggleSplit: (() -> Void)?
    var onDismiss: (() -> Void)?
    var onSelectIdlePrediction: ((String) -> Void)?
    var onIdlePredictionTouchChanged: ((Bool) -> Void)?
    /// 刚创建提示条时调用，由控制器接上点按
    var onCreateNoticeBar: ((NoticeBarView) -> Void)?

    private var isPanelOpen = false
    private var showsRestoreOriginal = false
    private var showsUndoDeletion = false
    private var showsHeldVoice = false
    private var showsVoiceButton = false
    private var isVoiceActive = false
    private var unfoldedAccessory: UnfoldedAccessory = .hidden
    private var normalStatus = ""
    private var panelNotice: String?
    private var notice: KeyboardNotice?
    private(set) var noticeBar: NoticeBarView?
    private var idlePredictions: [String] = []
    /// 仅在开启「空闲态显示下一词联想」且有词可展时按需创建，关闭状态下零冷启动视图开销
    private var predictionScrollView: TouchCancellingScrollView?
    private static let predictionFont = UIFont.systemFont(ofSize: 16, weight: .regular)
    private var predictionButtons: [SafeHitButton] = []
    /// 手指按下某个空闲联想词时锁定的按钮下标与词条；仅首个有效按下按钮持有锁，
    /// 后续交叠触摸不得覆写词条、误提交或提前解除锁定。
    private var activePredictionTouch: (index: Int, word: String)?
    /// 触摸或滚动期间暂存的联想列表，手势结束后仅在未收到更新后的列表时再落地
    private var deferredPredictions: [String]?
    /// 每次直接落地联想列表（含同值刷新确认）递增，用于防止结束触摸时旧暂存覆盖同步新刷结果
    private var predictionRevision: UInt64 = 0
    private var scrollInteracting = false

    /// 选完词以后多久之内不接点按
    static let touchLockout: TimeInterval = 0.3
    private var touchesIgnoredUntil: TimeInterval = 0

    /// 选完词，候选栏的位置上马上换成这条工具条。紧跟着的一下多半是连点候选，不能点到设置、麦克风或联想词
    func ignoreTouchesAfterPick() {
        touchesIgnoredUntil = CACurrentMediaTime() + Self.touchLockout
    }

    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
        guard let hit = super.hitTest(point, with: event) else { return nil }
        return CACurrentMediaTime() < touchesIgnoredUntil ? self : hit
    }

    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)

        settingsButton.tintColor = KeyboardTheme.keyText
        settingsButton.addAction(UIAction { [weak self] _ in self?.onToggleSettings?() }, for: .touchUpInside)
        addSubview(settingsButton)

        statusLabel.font = .systemFont(ofSize: 13, weight: .regular)
        statusLabel.textColor = KeyboardTheme.secondaryText
        statusLabel.adjustsFontSizeToFitWidth = true
        statusLabel.minimumScaleFactor = 0.8
        addSubview(statusLabel)

        setUpPill(restoreOriginalButton, title: "还原原文", label: "还原语音原文", identifier: "voiceRestoreOriginalButton")
        restoreOriginalButton.addAction(UIAction { [weak self] _ in self?.onRestoreOriginal?() }, for: .touchUpInside)
        setUpPill(undoDeletionButton, title: "撤销删除", label: "撤销删除", identifier: "undoDeletionButton")
        undoDeletionButton.addAction(UIAction { [weak self] _ in self?.onUndoDeletion?() }, for: .touchUpInside)
        setUpPill(heldVoiceButton, title: "恢复语音", label: "恢复未上屏的语音", identifier: "voiceRestoreHeldButton")
        heldVoiceButton.addAction(UIAction { [weak self] _ in self?.onRestoreHeldVoice?() }, for: .touchUpInside)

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

        applyAppearance()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    /// 麦克风左边的胶囊按钮：「还原原文」「撤销删除」「恢复语音」用同一个位置，不会同时出现
    private func setUpPill(_ button: SafeHitButton, title: String, label: String, identifier: String) {
        button.setTitle(title, for: .normal)
        button.titleLabel?.font = .systemFont(ofSize: 12.5, weight: .medium)
        button.setTitleColor(KeyboardTheme.pinnedText, for: .normal)
        button.backgroundColor = KeyboardTheme.panelCard
        button.layer.cornerRadius = 12
        button.layer.cornerCurve = .continuous
        button.accessibilityLabel = label
        button.accessibilityIdentifier = identifier
        button.isHidden = true
        addSubview(button)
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

    func setVoiceControl(visible: Bool, active: Bool) {
        guard visible != showsVoiceButton || active != isVoiceActive else { return }
        showsVoiceButton = visible
        isVoiceActive = active
        applyAppearance()
    }

    func setRestoreOriginalVisible(_ visible: Bool) {
        guard visible != showsRestoreOriginal else { return }
        showsRestoreOriginal = visible
        applyAppearance()
    }

    /// 和「还原原文」不同，旁边的下一词联想照常显示
    func setUndoDeletionVisible(_ visible: Bool) {
        guard visible != showsUndoDeletion else { return }
        showsUndoDeletion = visible
        applyAppearance()
    }

    /// 旁边的下一词联想同样照常显示
    func setHeldVoiceVisible(_ visible: Bool) {
        guard visible != showsHeldVoice else { return }
        showsHeldVoice = visible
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

    /// 设置中间的提示，nil 表示现在不显示
    func setNotice(_ newNotice: KeyboardNotice?) {
        guard newNotice != notice else { return }
        notice = newNotice
        if let newNotice { ensureNoticeBar().show(newNotice) }
        updateMiddleVisibility()
        setNeedsLayout()
    }

    private func ensureNoticeBar() -> NoticeBarView {
        if let existing = noticeBar { return existing }
        let created = NoticeBarView()
        created.isHidden = true
        addSubview(created)
        noticeBar = created
        onCreateNoticeBar?(created)
        return created
    }

    /// 设置直板/常规空闲态顶栏的下一词联想列表；传空数组时恢复展示原状态文字
    func setIdlePredictions(_ words: [String]) {
        if activePredictionTouch != nil || scrollInteracting {
            deferredPredictions = words
            return
        }
        deferredPredictions = nil
        applyIdlePredictions(words)
    }

    private func applyIdlePredictions(_ words: [String]) {
        predictionRevision &+= 1
        guard words != idlePredictions else { return }
        idlePredictions = words
        rebuildPredictionButtonsIfNeeded()
        updateMiddleVisibility()
        setNeedsLayout()
    }

    private func ensurePredictionScrollView() -> TouchCancellingScrollView {
        if let existing = predictionScrollView { return existing }
        let scroll = TouchCancellingScrollView()
        scroll.delegate = self
        scroll.showsHorizontalScrollIndicator = false
        scroll.showsVerticalScrollIndicator = false
        scroll.alwaysBounceHorizontal = true
        scroll.delaysContentTouches = false
        scroll.accessibilityIdentifier = "idlePredictionScroll"
        addSubview(scroll)
        predictionScrollView = scroll
        return scroll
    }

    private func endPredictionPress(for index: Int) {
        guard activePredictionTouch?.index == index else { return }
        let pending = deferredPredictions
        deferredPredictions = nil
        activePredictionTouch = nil
        let revisionBeforeUnlock = predictionRevision
        onIdlePredictionTouchChanged?(false)
        // 若解锁回调同步触发了更新（predictionRevision 已递增），丢弃释放前的旧暂存列表，绝不覆盖最新结果
        if predictionRevision == revisionBeforeUnlock, !scrollInteracting, let pending {
            applyIdlePredictions(pending)
        }
    }

    private func flushDeferredPredictionsIfIdle() {
        guard activePredictionTouch == nil, !scrollInteracting,
              let pending = deferredPredictions else { return }
        deferredPredictions = nil
        applyIdlePredictions(pending)
    }

    func scrollViewWillBeginDragging(_ scrollView: UIScrollView) {
        scrollInteracting = true
    }

    func scrollViewDidEndDragging(_ scrollView: UIScrollView, willDecelerate decelerate: Bool) {
        if !decelerate {
            scrollInteracting = false
            flushDeferredPredictionsIfIdle()
        }
    }

    func scrollViewDidEndDecelerating(_ scrollView: UIScrollView) {
        scrollInteracting = false
        flushDeferredPredictionsIfIdle()
    }

    private func rebuildPredictionButtonsIfNeeded() {
        guard !idlePredictions.isEmpty else {
            for btn in predictionButtons { btn.isHidden = true }
            return
        }
        let scroll = ensurePredictionScrollView()
        while predictionButtons.count < idlePredictions.count {
            let button = SafeHitButton(type: .system)
            button.isExclusiveTouch = true
            button.titleLabel?.font = Self.predictionFont
            button.setTitleColor(KeyboardTheme.keyText, for: .normal)
            button.backgroundColor = KeyboardTheme.panelCard
            button.layer.cornerRadius = 8
            button.layer.cornerCurve = .continuous
            let idx = predictionButtons.count
            button.addAction(UIAction { [weak self] _ in
                guard let self, self.activePredictionTouch == nil,
                      idx < self.idlePredictions.count else { return }
                self.activePredictionTouch = (idx, self.idlePredictions[idx])
                self.onIdlePredictionTouchChanged?(true)
            }, for: .touchDown)
            button.addAction(UIAction { [weak self] _ in
                guard let self else { return }
                if let active = self.activePredictionTouch {
                    guard active.index == idx else { return }
                    self.onSelectIdlePrediction?(active.word)
                    self.endPredictionPress(for: idx)
                } else if idx < self.idlePredictions.count {
                    // 辅助功能激活或无前置 touchDown 的直接点击
                    self.onSelectIdlePrediction?(self.idlePredictions[idx])
                }
            }, for: .touchUpInside)
            button.addAction(UIAction { [weak self] _ in
                self?.endPredictionPress(for: idx)
            }, for: [.touchUpOutside, .touchCancel])
            scroll.addSubview(button)
            predictionButtons.append(button)
        }
        for (idx, button) in predictionButtons.enumerated() {
            if idx < idlePredictions.count {
                let word = idlePredictions[idx]
                button.isHidden = false
                button.setTitle(word, for: .normal)
                button.accessibilityLabel = word
                button.accessibilityIdentifier = "idlePrediction-\(idx)"
            } else {
                button.isHidden = true
            }
        }
        scroll.setContentOffset(.zero, animated: false)
    }

    private var showsNotice: Bool { !isPanelOpen && !showsRestoreOriginal && notice != nil }

    private func updateMiddleVisibility() {
        let showPredictions = !isPanelOpen && !showsRestoreOriginal && !showsNotice && !idlePredictions.isEmpty
        statusLabel.isHidden = showsNotice || showPredictions
        noticeBar?.isHidden = !showsNotice
        predictionScrollView?.isHidden = !showPredictions
    }

    private func applyAppearance() {
        if isPanelOpen {
            settingsButton.setImage(KeyboardSymbolCache.image(named: "chevron.left", pointSize: 16), for: .normal)
            settingsButton.accessibilityLabel = "返回键盘"

            restoreOriginalButton.isHidden = true
            undoDeletionButton.isHidden = true
            heldVoiceButton.isHidden = true
            voiceButton.isHidden = true
            splitButton.isHidden = true

            dismissButton.setImage(KeyboardSymbolCache.image(named: "xmark.circle", pointSize: 17), for: .normal)
            dismissButton.accessibilityLabel = "关闭设置"

            if let notice = panelNotice, !notice.isEmpty {
                statusLabel.text = notice
                statusLabel.font = .systemFont(ofSize: 12.5, weight: .medium)
                statusLabel.textColor = KeyboardTheme.pinnedText
            } else {
                statusLabel.text = "快捷设置"
                statusLabel.font = .systemFont(ofSize: 13.5, weight: .medium)
                statusLabel.textColor = KeyboardTheme.keyText
            }
        } else {
            settingsButton.setImage(KeyboardSymbolCache.image(named: "gearshape", pointSize: 16), for: .normal)
            settingsButton.accessibilityLabel = "快捷设置"

            restoreOriginalButton.isHidden = !showsRestoreOriginal
            undoDeletionButton.isHidden = !showsUndoDeletion
            heldVoiceButton.isHidden = !showsHeldVoice
            voiceButton.isHidden = !showsVoiceButton
            if showsVoiceButton {
                let symbol = isVoiceActive ? "mic.fill" : "mic"
                voiceButton.setImage(KeyboardSymbolCache.image(named: symbol, pointSize: 15.5), for: .normal)
                voiceButton.tintColor = isVoiceActive ? KeyboardTheme.pinnedText : KeyboardTheme.keyText
                voiceButton.accessibilityLabel = isVoiceActive ? "完成语音输入" : "语音输入"
            }

            switch unfoldedAccessory {
            case .hidden:
                splitButton.isHidden = true
            case .splitKeyboard(let isSplit):
                splitButton.isHidden = false
                let symbol = isSplit ? "rectangle.split.2x1.fill" : "rectangle.split.2x1"
                splitButton.setImage(KeyboardSymbolCache.image(named: symbol, pointSize: 15.5), for: .normal)
                splitButton.tintColor = isSplit ? KeyboardTheme.pinnedText : KeyboardTheme.keyText
                splitButton.accessibilityLabel = isSplit ? "合并键盘" : "分离键盘"
                splitButton.accessibilityValue = isSplit ? "当前为两侧分离" : "当前为整排合并"
            case .nineKeyHandedness(let rightHanded):
                splitButton.isHidden = false
                splitButton.setImage(KeyboardSymbolCache.image(named: "arrow.left.arrow.right", pointSize: 15), for: .normal)
                splitButton.tintColor = KeyboardTheme.keyText
                splitButton.accessibilityLabel = "切换左右手九宫格"
                splitButton.accessibilityValue = rightHanded ? "当前九宫格居右" : "当前九宫格居左"
            }

            dismissButton.setImage(KeyboardSymbolCache.image(named: "keyboard.chevron.compact.down", pointSize: 16), for: .normal)
            dismissButton.accessibilityLabel = "收起键盘"

            statusLabel.text = normalStatus
            statusLabel.font = .systemFont(ofSize: 13, weight: .regular)
            statusLabel.textColor = KeyboardTheme.secondaryText
        }
        updateMiddleVisibility()
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let rightWidth: CGFloat = 48
        let splitWidth: CGFloat = 42
        let voiceWidth: CGFloat = 42
        let leftWidth: CGFloat = 42
        let deadZone: CGFloat = isPanelOpen ? 0 : (bounds.height >= 46 ? 6 : 3)
        // 视觉上与文字、右侧收起按钮严格同高垂直居中；未展开面板时底部留出 6pt 防误触死区，避免敲击正下方首行键时误触
        settingsButton.bottomDeadZone = deadZone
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
        for pill in [restoreOriginalButton, undoDeletionButton, heldVoiceButton] {
            guard !pill.isHidden else {
                pill.frame = .zero
                continue
            }
            let pillH = max(24, min(28, bounds.height - 10))
            let pillY = floor((bounds.height - pillH) / 2)
            let pillW: CGFloat = 68
            pill.bottomDeadZone = deadZone > 0 ? 3 : 0
            pill.frame = CGRect(
                x: trailingLimitX - pillW - 4,
                y: pillY,
                width: pillW,
                height: pillH
            )
            trailingLimitX = pill.frame.minX
        }
        let labelX = settingsButton.frame.maxX + 4
        let middleRect = CGRect(
            x: labelX,
            y: 0,
            width: max(0, trailingLimitX - labelX - 8),
            height: bounds.height
        )
        statusLabel.frame = middleRect
        let pillH = max(24, min(32, bounds.height - 10))
        let pillY = floor((bounds.height - pillH) / 2)
        if let noticeBar, showsNotice {
            // 旁边的按钮占了地方、怎么也放不下时先收起来，按钮没了再出来
            let width = noticeBar.fit(middleRect.width)
            noticeBar.isHidden = width == nil
            noticeBar.frame = CGRect(x: middleRect.minX, y: pillY, width: width ?? 0, height: pillH)
        }
        if let scroll = predictionScrollView, !scroll.isHidden {
            scroll.frame = middleRect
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

private final class SafeHitButton: UIButton {
    var bottomDeadZone: CGFloat = 0

    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
        guard point.y < bounds.height - bottomDeadZone else { return false }
        return super.point(inside: point, with: event)
    }
}
