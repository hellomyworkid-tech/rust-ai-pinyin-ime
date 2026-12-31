import UIKit

enum QuickSettingsToggle: CaseIterable {
    case splitKeyboard
    case idlePrediction
    case emoji
    case typoCorrection
    case keyClickSound
    case haptics
}

protocol QuickSettingsPanelDelegate: AnyObject {
    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didSelectAIMode mode: IMESettings.AIMode)
    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didSelectInputMode mode: IMESettings.PinyinInputMode)
    func quickSettingsPanel(_ panel: QuickSettingsPanelView, didToggle item: QuickSettingsToggle)
    func quickSettingsPanelDidTapOpenApp(_ panel: QuickSettingsPanelView)
    func quickSettingsPanelDidTouchDownLink(_ panel: QuickSettingsPanelView)
}

/// 点击工具栏左上角设置按钮后，在按键区原位展开的快捷配置面板（不改变键盘高度、不直接跳出当前宿主应用）。
final class QuickSettingsPanelView: UIView {
    struct State: Equatable {
        var settings = IMESettings()
        var hasFullAccess = false
        var appleAvailable = false
        var localModelSubtitle = "未下载"
        var hasDownloadedLocalModel = false
        var landscape = false
        var isUnfolded = false
    }

    weak var delegate: QuickSettingsPanelDelegate?

    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    private let appleCard = ModeCardButton()
    private let localCard = ModeCardButton()
    private let offCard = ModeCardButton()

    private let splitTile = ToggleTileButton()
    private let idlePredictionTile = ToggleTileButton()
    private let emojiTile = ToggleTileButton()
    private let typoTile = ToggleTileButton()
    private let soundTile = ToggleTileButton()
    private let hapticsTile = ToggleTileButton()

    private let inputModeSwitch = InputModeSegmentControl()
    private let openAppButton = OpenAppRowButton()

    private static let settingsURL = URL(string: "aipinyin://settings")!
    private static let aiURL = URL(string: "aipinyin://ai")!

    private var openAppLinkHost: AuxLinkHostControlling?
    private var localModelLinkHost: AuxLinkHostControlling?
    private var linksInteractive = false

    private var state = State()

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = KeyboardTheme.background

        let modePairs: [(ModeCardButton, IMESettings.AIMode)] = [
            (appleCard, .apple),
            (localCard, .local),
            (offCard, .off),
        ]
        for (card, mode) in modePairs {
            card.addAction(UIAction { [weak self] _ in
                guard let self else { return }
                self.delegate?.quickSettingsPanel(self, didSelectAIMode: mode)
            }, for: .touchUpInside)
            addSubview(card)
        }

        let togglePairs: [(ToggleTileButton, QuickSettingsToggle)] = [
            (splitTile, .splitKeyboard),
            (idlePredictionTile, .idlePrediction),
            (emojiTile, .emoji),
            (typoTile, .typoCorrection),
            (soundTile, .keyClickSound),
            (hapticsTile, .haptics),
        ]
        for (tile, item) in togglePairs {
            tile.addAction(UIAction { [weak self, weak tile] _ in
                guard let self, tile?.isEnabled == true else { return }
                self.delegate?.quickSettingsPanel(self, didToggle: item)
            }, for: .touchUpInside)
            addSubview(tile)
        }

        inputModeSwitch.onSelect = { [weak self] mode in
            guard let self else { return }
            self.delegate?.quickSettingsPanel(self, didSelectInputMode: mode)
        }
        addSubview(inputModeSwitch)

        openAppButton.addAction(UIAction { [weak self] _ in
            guard let self else { return }
            self.delegate?.quickSettingsPanelDidTapOpenApp(self)
        }, for: .touchUpInside)
        addSubview(openAppButton)

        apply(state)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    /// 按需从 `AIPinyinAux.framework` 挂载原生 SwiftUI `Link` 子控制器：
    /// 仅在用户主动点开设置面板时才触发加载 `SwiftUI.framework`，正常呼出键盘全程零 SwiftUI 映射与初始化开销。
    func installLinkHosts(in parent: UIViewController) {
        guard openAppLinkHost == nil, let bridge = AuxBridgeLoader.shared() else { return }

        let openParams = makeOpenAppLinkParams(for: state)
        let openHost = bridge.makeLinkHost(
            destination: Self.settingsURL,
            isInteractive: linksInteractive,
            accessibilityLabel: openParams.label,
            accessibilityValue: openParams.value,
            onPressChanged: openParams.onPressChanged
        )
        let openVC = openHost.viewController
        parent.addChild(openVC)
        addSubview(openVC.view)
        openVC.didMove(toParent: parent)
        openAppLinkHost = openHost

        let localParams = makeLocalModelLinkParams(for: state)
        let localHost = bridge.makeLinkHost(
            destination: Self.aiURL,
            isInteractive: linksInteractive,
            accessibilityLabel: localParams.label,
            accessibilityValue: localParams.value,
            onPressChanged: localParams.onPressChanged
        )
        let localVC = localHost.viewController
        parent.addChild(localVC)
        addSubview(localVC.view)
        localVC.didMove(toParent: parent)
        localModelLinkHost = localHost

        syncLinkHosts()
    }

    /// 内存警告释放隐藏面板时，完整解除 SwiftUI 子控制器绑定
    func removeLinkHosts() {
        for host in [openAppLinkHost, localModelLinkHost].compactMap({ $0 }) {
            let vc = host.viewController
            vc.willMove(toParent: nil)
            vc.view.removeFromSuperview()
            vc.removeFromParent()
        }
        openAppLinkHost = nil
        localModelLinkHost = nil
    }

    func setLinksInteractive(_ interactive: Bool) {
        guard linksInteractive != interactive else { return }
        linksInteractive = interactive
        if !interactive {
            openAppButton.isLinkHighlighted = false
            localCard.isLinkHighlighted = false
        }
        syncLinkHosts()
    }

    func apply(_ newState: State) {
        let layoutChanged = newState.landscape != state.landscape
            || newState.isUnfolded != state.isUnfolded
            || newState.settings.keyboardLayout != state.settings.keyboardLayout
        state = newState
        let s = newState.settings
        let compact = newState.landscape

        appleCard.configure(
            icon: "sparkles",
            title: "Apple 智能",
            subtitle: newState.appleAvailable ? "系统端侧" : "设备不支持",
            selected: s.aiMode == .apple,
            compact: compact
        )
        localCard.configure(
            icon: "cpu",
            title: "本地模型",
            subtitle: newState.localModelSubtitle,
            selected: s.aiMode == .local && newState.hasDownloadedLocalModel,
            compact: compact
        )
        offCard.configure(
            icon: "bolt.slash",
            title: "关闭 AI",
            subtitle: "仅词频规则",
            selected: s.aiMode == .off,
            compact: compact
        )

        splitTile.isHidden = !newState.isUnfolded
        if newState.isUnfolded {
            if s.keyboardLayout == .nineKey {
                splitTile.configure(
                    icon: "arrow.left.arrow.right",
                    title: "九宫格位置",
                    subtitle: s.nineKeyRightHanded ? "靠右（右手）" : "靠左（左手）",
                    isOn: true,
                    dimmed: false,
                    compact: compact
                )
            } else {
                splitTile.configure(
                    icon: s.splitUnfoldedKeyboard ? "rectangle.split.2x1.fill" : "rectangle.split.2x1",
                    title: "分离键盘",
                    subtitle: s.splitUnfoldedKeyboard ? "已开启" : "已关闭",
                    isOn: s.splitUnfoldedKeyboard,
                    dimmed: false,
                    compact: compact
                )
            }
        }

        let hideIdlePredictionTile = newState.isUnfolded && s.keyboardLayout == .nineKey
        idlePredictionTile.isHidden = hideIdlePredictionTile
        if !hideIdlePredictionTile {
            idlePredictionTile.configure(
                icon: "text.word.spacing",
                title: "空闲联想",
                subtitle: s.portraitIdleNextWordBar ? "已开启" : "已关闭",
                isOn: s.portraitIdleNextWordBar,
                dimmed: false,
                compact: compact
            )
        }

        emojiTile.configure(
            icon: "face.smiling",
            title: "候选表情",
            subtitle: s.emojiCandidates ? "已开启" : "已关闭",
            isOn: s.emojiCandidates,
            dimmed: false,
            compact: compact
        )
        // 纠错认的是全拼字母的邻键和顺序，双拼和九宫格用不上
        let correctsTypos = s.inputMode == .full
        typoTile.configure(
            icon: "character.textbox",
            title: "拼写纠错",
            subtitle: !correctsTypos ? "仅全拼" : (s.fuzzy.typoCorrection ? "已开启" : "已关闭"),
            isOn: correctsTypos && s.fuzzy.typoCorrection,
            dimmed: !correctsTypos,
            compact: compact,
            interactive: correctsTypos
        )

        let soundSubtitle: String
        if !s.keyClickSound {
            soundSubtitle = "已关闭"
        } else if !newState.hasFullAccess {
            soundSubtitle = "需完全访问"
        } else {
            soundSubtitle = "已开启"
        }
        soundTile.configure(
            icon: s.keyClickSound ? "speaker.wave.2" : "speaker.slash",
            title: "按键音",
            subtitle: soundSubtitle,
            isOn: s.keyClickSound,
            dimmed: s.keyClickSound && !newState.hasFullAccess,
            compact: compact
        )

        let hapticsSubtitle: String
        if !s.haptics {
            hapticsSubtitle = "已关闭"
        } else if !newState.hasFullAccess {
            hapticsSubtitle = "需完全访问"
        } else {
            hapticsSubtitle = "已开启"
        }
        hapticsTile.configure(
            icon: "hand.tap",
            title: "触感反馈",
            subtitle: hapticsSubtitle,
            isOn: s.haptics,
            dimmed: s.haptics && !newState.hasFullAccess,
            compact: compact
        )

        inputModeSwitch.configure(selected: s.inputMode, compact: compact)
        openAppButton.configure(
            hasFullAccess: newState.hasFullAccess,
            compact: compact
        )

        syncLinkHosts()

        if layoutChanged {
            setNeedsLayout()
        }
    }

    private func syncLinkHosts() {
        let canOpenSettings = state.hasFullAccess
        let canOpenAIDownload = state.hasFullAccess && !state.hasDownloadedLocalModel

        openAppButton.isAccessibilityElement = !canOpenSettings
        if !canOpenSettings { openAppButton.isLinkHighlighted = false }
        if let openHost = openAppLinkHost {
            openHost.viewController.view.isHidden = !canOpenSettings
            let p = makeOpenAppLinkParams(for: state)
            openHost.update(
                destination: Self.settingsURL,
                isInteractive: linksInteractive,
                accessibilityLabel: p.label,
                accessibilityValue: p.value,
                onPressChanged: p.onPressChanged
            )
        }

        localCard.isAccessibilityElement = !canOpenAIDownload
        if !canOpenAIDownload { localCard.isLinkHighlighted = false }
        if let localHost = localModelLinkHost {
            localHost.viewController.view.isHidden = !canOpenAIDownload
            let p = makeLocalModelLinkParams(for: state)
            localHost.update(
                destination: Self.aiURL,
                isInteractive: linksInteractive,
                accessibilityLabel: p.label,
                accessibilityValue: p.value,
                onPressChanged: p.onPressChanged
            )
        }
    }

    private func makeOpenAppLinkParams(for state: State) -> (label: String, value: String, onPressChanged: (Bool) -> Void) {
        let subtitle = state.hasFullAccess ? "模糊音 · 词库与模型下载" : "模糊音 · 模型下载（需完全访问跳转）"
        return (
            label: "打开 AI 拼音设置",
            value: subtitle,
            onPressChanged: { [weak self] pressed in
                guard let self else { return }
                self.openAppButton.isLinkHighlighted = pressed
                if pressed {
                    self.delegate?.quickSettingsPanelDidTouchDownLink(self)
                }
            }
        )
    }

    private func makeLocalModelLinkParams(for state: State) -> (label: String, value: String, onPressChanged: (Bool) -> Void) {
        (
            label: "本地模型",
            value: state.localModelSubtitle,
            onPressChanged: { [weak self] pressed in
                guard let self else { return }
                self.localCard.isLinkHighlighted = pressed
                if pressed {
                    self.delegate?.quickSettingsPanelDidTouchDownLink(self)
                }
            }
        )
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let compact = state.landscape
        let padX = horizontalInset + 10
        let topPad: CGFloat = compact ? 4 : 6
        let bottomPad: CGFloat = compact ? 6 : 8
        let rowGap: CGFloat = compact ? 6 : 8
        let colGap: CGFloat = 8

        let contentWidth = max(0, bounds.width - 2 * padX)
        let usableHeight = max(0, bounds.height - topPad - bottomPad - 2 * rowGap)

        let aiHeight = round(usableHeight * 0.30)
        let toggleHeight = round(usableHeight * 0.44)
        let openHeight = max(0, usableHeight - aiHeight - toggleHeight)

        // 第一行：3 个 AI 选词模式卡片
        let modeCards = [appleCard, localCard, offCard]
        let modeWidth = max(0, floor((contentWidth - 2 * colGap) / 3))
        for (idx, card) in modeCards.enumerated() {
            let x = padX + CGFloat(idx) * (modeWidth + colGap)
            let w = idx == modeCards.count - 1 ? max(0, padX + contentWidth - x) : modeWidth
            card.frame = CGRect(x: x, y: topPad, width: w, height: aiHeight)
        }
        localModelLinkHost?.viewController.view.frame = localCard.frame

        // 第二行：常用开关磁贴（展开内屏时额外展示「分离键盘 / 九宫格位置」；展开九宫格左侧已常驻联想面板故不重复显示「空闲联想」）
        let tiles: [ToggleTileButton]
        if state.isUnfolded {
            tiles = state.settings.keyboardLayout == .nineKey
                ? [splitTile, emojiTile, typoTile, soundTile, hapticsTile]
                : [splitTile, idlePredictionTile, emojiTile, typoTile, soundTile, hapticsTile]
        } else {
            tiles = [idlePredictionTile, emojiTile, typoTile, soundTile, hapticsTile]
        }
        let tileGap: CGFloat = (!state.isUnfolded && tiles.count >= 5) ? 6 : colGap
        let tileY = topPad + aiHeight + rowGap
        let tileCount = CGFloat(tiles.count)
        let tileWidth = max(0, floor((contentWidth - (tileCount - 1) * tileGap) / tileCount))
        for (idx, tile) in tiles.enumerated() {
            let x = padX + CGFloat(idx) * (tileWidth + tileGap)
            let w = idx == tiles.count - 1 ? max(0, padX + contentWidth - x) : tileWidth
            tile.frame = CGRect(x: x, y: tileY, width: w, height: toggleHeight)
        }

        // 第三行：左侧「全拼｜双拼｜九宫格」分段切换 + 右侧「打开 AI 拼音」入口（保持 3 行不压缩纵向高度）
        let openY = tileY + toggleHeight + rowGap
        let switchWidth = min(240, max(168, floor((contentWidth - colGap) * 0.56)))
        let openX = padX + switchWidth + colGap
        let openWidth = max(0, padX + contentWidth - openX)
        inputModeSwitch.frame = CGRect(x: padX, y: openY, width: switchWidth, height: openHeight)
        openAppButton.frame = CGRect(x: openX, y: openY, width: openWidth, height: openHeight)
        openAppLinkHost?.viewController.view.frame = openAppButton.frame
    }
}

// MARK: - 拼音输入方式分段切换（全拼｜双拼｜九宫格）

private final class InputModeSegmentControl: UIView {
    var onSelect: ((IMESettings.PinyinInputMode) -> Void)?

    private let options: [(mode: IMESettings.PinyinInputMode, title: String, button: SegmentOptionButton)] = [
        (.full, "全拼", SegmentOptionButton()),
        (.shuangpin, "双拼", SegmentOptionButton()),
        (.nineKey, "九宫格", SegmentOptionButton()),
    ]

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = KeyboardTheme.panelCard
        layer.cornerRadius = 11
        layer.cornerCurve = .continuous

        for (mode, _, button) in options {
            button.accessibilityIdentifier = "quickSettings-inputMode-\(mode)"
            button.addAction(UIAction { [weak self] _ in
                self?.onSelect?(mode)
            }, for: .touchUpInside)
            addSubview(button)
        }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func configure(selected: IMESettings.PinyinInputMode, compact: Bool) {
        for (mode, title, button) in options {
            button.configure(title: title, selected: mode == selected, compact: compact)
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let inset: CGFloat = 3
        let gap: CGFloat = 3
        let count = CGFloat(options.count)
        let width = max(0, floor((bounds.width - 2 * inset - (count - 1) * gap) / count))
        let height = max(0, bounds.height - 2 * inset)
        for (i, option) in options.enumerated() {
            let x = inset + CGFloat(i) * (width + gap)
            let w = i == options.count - 1 ? max(0, bounds.width - inset - x) : width
            option.button.frame = CGRect(x: x, y: inset, width: w, height: height)
        }
    }
}

private final class SegmentOptionButton: UIControl {
    private let titleLabel = UILabel()
    private var isChosen = false

    override var isHighlighted: Bool {
        didSet { updateColors() }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        layer.cornerRadius = 8.5
        layer.cornerCurve = .continuous
        isAccessibilityElement = true

        titleLabel.textAlignment = .center
        titleLabel.adjustsFontSizeToFitWidth = true
        titleLabel.minimumScaleFactor = 0.8
        addSubview(titleLabel)

        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.updateColors()
        }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func configure(title: String, selected: Bool, compact: Bool) {
        isChosen = selected
        titleLabel.text = title
        titleLabel.font = .systemFont(ofSize: compact ? 12.5 : 13.5, weight: selected ? .semibold : .medium)
        accessibilityLabel = title
        accessibilityTraits = selected ? [.button, .selected] : [.button]
        updateColors()
    }

    private func updateColors() {
        if isHighlighted {
            backgroundColor = KeyboardTheme.panelCardPressed
        } else {
            backgroundColor = isChosen ? KeyboardTheme.panelAccentFill : .clear
        }
        layer.borderWidth = isChosen ? 1.1 : 0
        layer.borderColor = isChosen ? KeyboardTheme.panelAccentBorder.resolvedColor(with: traitCollection).cgColor : nil
        titleLabel.textColor = isChosen ? KeyboardTheme.pinnedText : KeyboardTheme.keyText
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        titleLabel.frame = bounds.insetBy(dx: 4, dy: 0)
    }
}

// MARK: - 子控件

private final class ModeCardButton: UIControl {
    private let iconView = UIImageView()
    private let titleLabel = UILabel()
    private let subtitleLabel = UILabel()
    private var isChosen = false
    private var compact = false

    override var isHighlighted: Bool {
        didSet { updateColors() }
    }

    var isLinkHighlighted = false {
        didSet {
            if isLinkHighlighted != oldValue { updateColors() }
        }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        layer.cornerRadius = 11
        layer.cornerCurve = .continuous
        isAccessibilityElement = true

        iconView.contentMode = .scaleAspectFit
        addSubview(iconView)

        titleLabel.textAlignment = .left
        titleLabel.adjustsFontSizeToFitWidth = true
        titleLabel.minimumScaleFactor = 0.8
        addSubview(titleLabel)

        subtitleLabel.textAlignment = .left
        subtitleLabel.adjustsFontSizeToFitWidth = true
        subtitleLabel.minimumScaleFactor = 0.75
        addSubview(subtitleLabel)

        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.updateColors()
        }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func configure(icon: String, title: String, subtitle: String, selected: Bool, compact: Bool) {
        isChosen = selected
        self.compact = compact
        let pt: CGFloat = compact ? 13 : 14.5
        iconView.image = UIImage(systemName: icon, withConfiguration: UIImage.SymbolConfiguration(pointSize: pt, weight: .semibold))
        titleLabel.text = title
        titleLabel.font = .systemFont(ofSize: compact ? 12.5 : 13.5, weight: .semibold)
        subtitleLabel.text = subtitle
        subtitleLabel.font = .systemFont(ofSize: compact ? 10 : 11, weight: .regular)

        accessibilityLabel = title
        accessibilityValue = subtitle
        accessibilityTraits = selected ? [.button, .selected] : [.button]
        updateColors()
        setNeedsLayout()
    }

    private func updateColors() {
        if isHighlighted || isLinkHighlighted {
            backgroundColor = KeyboardTheme.panelCardPressed
        } else {
            backgroundColor = isChosen ? KeyboardTheme.panelAccentFill : KeyboardTheme.panelCard
        }
        layer.borderWidth = isChosen ? 1.2 : 0
        layer.borderColor = isChosen ? KeyboardTheme.panelAccentBorder.resolvedColor(with: traitCollection).cgColor : nil

        let fg = isChosen ? KeyboardTheme.pinnedText : KeyboardTheme.keyText
        iconView.tintColor = fg
        titleLabel.textColor = fg
        subtitleLabel.textColor = isChosen ? KeyboardTheme.pinnedText : KeyboardTheme.secondaryText
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let padX: CGFloat = 10
        let iconSize: CGFloat = compact ? 15 : 17
        let topHeight: CGFloat = compact ? 17 : 20
        let subHeight: CGFloat = compact ? 13 : 15
        let gap: CGFloat = compact ? 1 : 3
        let totalH = topHeight + gap + subHeight
        let startY = floor((bounds.height - totalH) / 2)

        iconView.frame = CGRect(x: padX, y: startY + floor((topHeight - iconSize) / 2), width: iconSize, height: iconSize)
        let titleX = iconView.frame.maxX + 5
        titleLabel.frame = CGRect(x: titleX, y: startY, width: max(0, bounds.width - titleX - 6), height: topHeight)
        subtitleLabel.frame = CGRect(x: padX, y: startY + topHeight + gap, width: max(0, bounds.width - 2 * padX), height: subHeight)
    }
}

private final class ToggleTileButton: UIControl {
    private let iconView = UIImageView()
    private let titleLabel = UILabel()
    private let stateLabel = UILabel()
    private var isOn = false
    private var dimmed = false
    private var compact = false

    override var isHighlighted: Bool {
        didSet { updateColors() }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        layer.cornerRadius = 12
        layer.cornerCurve = .continuous
        isAccessibilityElement = true

        iconView.contentMode = .scaleAspectFit
        addSubview(iconView)

        titleLabel.textAlignment = .center
        titleLabel.adjustsFontSizeToFitWidth = true
        titleLabel.minimumScaleFactor = 0.8
        addSubview(titleLabel)

        stateLabel.textAlignment = .center
        stateLabel.adjustsFontSizeToFitWidth = true
        stateLabel.minimumScaleFactor = 0.75
        addSubview(stateLabel)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func configure(icon: String, title: String, subtitle: String, isOn: Bool, dimmed: Bool, compact: Bool, interactive: Bool = true) {
        self.isOn = isOn
        self.dimmed = dimmed
        self.compact = compact
        self.isEnabled = interactive

        let iconPt: CGFloat = compact ? 15 : 19
        iconView.image = UIImage(systemName: icon, withConfiguration: UIImage.SymbolConfiguration(pointSize: iconPt, weight: .medium))
        titleLabel.text = title
        titleLabel.font = .systemFont(ofSize: compact ? 11.5 : 12.5, weight: .medium)
        stateLabel.text = subtitle
        stateLabel.font = .systemFont(ofSize: compact ? 9.5 : 10.5, weight: .regular)

        accessibilityLabel = title
        accessibilityValue = subtitle
        if !interactive {
            accessibilityTraits = [.button, .notEnabled]
        } else {
            accessibilityTraits = isOn ? [.button, .selected] : [.button]
        }
        updateColors()
        setNeedsLayout()
    }

    private func updateColors() {
        if !isEnabled {
            backgroundColor = KeyboardTheme.panelCard
            iconView.tintColor = KeyboardTheme.secondaryText
            stateLabel.textColor = KeyboardTheme.secondaryText
            titleLabel.textColor = KeyboardTheme.secondaryText
            return
        }
        if isHighlighted {
            backgroundColor = KeyboardTheme.panelCardPressed
        } else {
            backgroundColor = isOn ? KeyboardTheme.panelCardActive : KeyboardTheme.panelCard
        }
        if isOn && !dimmed {
            iconView.tintColor = KeyboardTheme.pinnedText
            stateLabel.textColor = KeyboardTheme.pinnedText
        } else {
            iconView.tintColor = KeyboardTheme.secondaryText
            stateLabel.textColor = KeyboardTheme.secondaryText
        }
        titleLabel.textColor = KeyboardTheme.keyText
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let iconSize: CGFloat = compact ? 17 : 22
        let titleH: CGFloat = compact ? 15 : 17
        let stateH: CGFloat = compact ? 12 : 14
        let gap1: CGFloat = compact ? 2 : 5
        let gap2: CGFloat = compact ? 1 : 2
        let total = iconSize + gap1 + titleH + gap2 + stateH
        let top = floor((bounds.height - total) / 2)

        iconView.frame = CGRect(x: floor((bounds.width - iconSize) / 2), y: top, width: iconSize, height: iconSize)
        titleLabel.frame = CGRect(x: 4, y: iconView.frame.maxY + gap1, width: max(0, bounds.width - 8), height: titleH)
        stateLabel.frame = CGRect(x: 4, y: titleLabel.frame.maxY + gap2, width: max(0, bounds.width - 8), height: stateH)
    }
}

private final class OpenAppRowButton: UIControl {
    private let leadingIcon = UIImageView()
    private let titleLabel = UILabel()
    private let subtitleLabel = UILabel()
    private let trailingIcon = UIImageView()
    private var compact = false

    override var isHighlighted: Bool {
        didSet { updateBackground() }
    }

    var isLinkHighlighted = false {
        didSet {
            if isLinkHighlighted != oldValue { updateBackground() }
        }
    }

    private func updateBackground() {
        backgroundColor = (isHighlighted || isLinkHighlighted)
            ? KeyboardTheme.panelCardPressed
            : KeyboardTheme.panelCardActive
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        layer.cornerRadius = 11
        layer.cornerCurve = .continuous
        backgroundColor = KeyboardTheme.panelCardActive
        isAccessibilityElement = true
        accessibilityLabel = "打开 AI 拼音设置"
        accessibilityTraits = [.button]

        leadingIcon.contentMode = .scaleAspectFit
        leadingIcon.tintColor = KeyboardTheme.pinnedText
        addSubview(leadingIcon)

        titleLabel.textColor = KeyboardTheme.keyText
        addSubview(titleLabel)

        subtitleLabel.textColor = KeyboardTheme.secondaryText
        subtitleLabel.textAlignment = .right
        subtitleLabel.adjustsFontSizeToFitWidth = true
        subtitleLabel.minimumScaleFactor = 0.8
        addSubview(subtitleLabel)

        trailingIcon.contentMode = .scaleAspectFit
        trailingIcon.tintColor = KeyboardTheme.secondaryText
        addSubview(trailingIcon)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func configure(hasFullAccess: Bool, compact: Bool) {
        self.compact = compact
        let pt: CGFloat = compact ? 14 : 15.5
        leadingIcon.image = UIImage(systemName: "slider.horizontal.3", withConfiguration: UIImage.SymbolConfiguration(pointSize: pt, weight: .medium))
        trailingIcon.image = UIImage(systemName: "arrow.up.forward.app", withConfiguration: UIImage.SymbolConfiguration(pointSize: compact ? 13 : 14, weight: .medium))
        titleLabel.text = "打开 AI 拼音"
        titleLabel.font = .systemFont(ofSize: compact ? 13 : 14, weight: .medium)
        subtitleLabel.text = hasFullAccess ? "模糊音 · 词库与模型下载" : "模糊音 · 模型下载（需完全访问跳转）"
        subtitleLabel.font = .systemFont(ofSize: compact ? 11 : 12, weight: .regular)
        accessibilityValue = subtitleLabel.text
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let padX: CGFloat = bounds.width < 220 ? 10 : 12
        let iconSize: CGFloat = compact ? 16 : 18
        let trailingSize: CGFloat = compact ? 14 : 15
        leadingIcon.frame = CGRect(x: padX, y: floor((bounds.height - iconSize) / 2), width: iconSize, height: iconSize)
        trailingIcon.frame = CGRect(x: bounds.width - padX - trailingSize, y: floor((bounds.height - trailingSize) / 2), width: trailingSize, height: trailingSize)

        let titleX = leadingIcon.frame.maxX + 6
        let availableText = max(0, trailingIcon.frame.minX - 6 - titleX)
        let showsSubtitle = bounds.width >= 270
        subtitleLabel.isHidden = !showsSubtitle
        if showsSubtitle {
            let titleWidth = min(96, availableText)
            titleLabel.frame = CGRect(x: titleX, y: 0, width: titleWidth, height: bounds.height)
            let subX = titleLabel.frame.maxX + 6
            let subW = max(0, trailingIcon.frame.minX - 6 - subX)
            subtitleLabel.frame = CGRect(x: subX, y: 0, width: subW, height: bounds.height)
        } else {
            titleLabel.adjustsFontSizeToFitWidth = true
            // 手机开了「放大显示」（320 点宽）时，八成还差一点
            titleLabel.minimumScaleFactor = 0.7
            titleLabel.frame = CGRect(x: titleX, y: 0, width: availableText, height: bounds.height)
            subtitleLabel.frame = .zero
        }
    }
}
