import UIKit

protocol CandidateSettingsViewDelegate: AnyObject {
    /// 拖动滑块 / 点 A− A+ / 恢复默认：字号即时变化（调用方负责保存并刷新键盘）
    func candidateSettingsView(_ view: CandidateSettingsView,
                               didChangeCandidateFontSize candidateFontSize: Int,
                               syllableFontSize: Int)
    /// 点「完成」返回快捷设置网格
    func candidateSettingsViewDidFinish(_ view: CandidateSettingsView)
}

/// 候选设置子页面：在快捷设置面板的按键区原位显示，不改变键盘高度。
/// 顶部标题栏（恢复默认 / 完成）+ 实时预览卡（编码行 + 候选行）+ 两行字号调节（候选词 / 编码）。
final class CandidateSettingsView: UIView {
    weak var delegate: CandidateSettingsViewDelegate?

    private let titleLabel = UILabel()
    private let resetButton = UIButton(type: .system)
    private let doneButton = UIButton(type: .system)
    private let previewView = CandidateSettingsPreviewView()
    private let candidateRow = NumericControlRow(
        title: "候选词",
        range: IMESettings.candidateFontSizeRange,
        defaultValue: IMESettings.defaultCandidateFontSize,
        unit: "pt")
    private let encodingRow = NumericControlRow(
        title: "编码",
        range: IMESettings.syllableFontSizeRange,
        defaultValue: IMESettings.defaultSyllableFontSize,
        unit: "pt")
    private var settings = IMESettings()
    private var landscape = false

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = KeyboardTheme.background

        titleLabel.text = "候选设置"
        titleLabel.font = .systemFont(ofSize: 14, weight: .semibold)
        titleLabel.textColor = KeyboardTheme.keyText
        addSubview(titleLabel)

        resetButton.setTitle("恢复默认", for: .normal)
        resetButton.titleLabel?.font = .systemFont(ofSize: 12, weight: .medium)
        resetButton.setTitleColor(KeyboardTheme.secondaryText, for: .normal)
        resetButton.addTarget(self, action: #selector(resetTapped), for: .touchUpInside)
        resetButton.accessibilityLabel = "恢复默认字号"
        addSubview(resetButton)

        doneButton.setTitle("完成", for: .normal)
        doneButton.titleLabel?.font = .systemFont(ofSize: 12, weight: .semibold)
        doneButton.setTitleColor(KeyboardTheme.accent, for: .normal)
        doneButton.addTarget(self, action: #selector(doneTapped), for: .touchUpInside)
        doneButton.accessibilityLabel = "完成候选设置"
        addSubview(doneButton)

        addSubview(previewView)
        addSubview(candidateRow)
        addSubview(encodingRow)

        candidateRow.onChange = { [weak self] _ in self?.rowChanged() }
        encodingRow.onChange = { [weak self] _ in self?.rowChanged() }
        refreshResetButton()
        previewView.apply(settings: settings, landscape: landscape)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    /// 由面板在每次 render 时同步当前设置（含 App 端改过的字号）与横竖屏
    func apply(_ newSettings: IMESettings, landscape newLandscape: Bool) {
        settings = newSettings
        landscape = newLandscape
        candidateRow.configure(value: newSettings.candidateFontSize)
        encodingRow.configure(value: newSettings.syllableFontSize)
        refreshResetButton()
        previewView.apply(settings: newSettings, landscape: newLandscape)
        setNeedsLayout()
    }

    private func rowChanged() {
        settings.candidateFontSize = candidateRow.value
        settings.syllableFontSize = encodingRow.value
        refreshResetButton()
        previewView.apply(settings: settings, landscape: landscape)
        delegate?.candidateSettingsView(
            self,
            didChangeCandidateFontSize: candidateRow.value,
            syllableFontSize: encodingRow.value)
    }

    private func refreshResetButton() {
        let isDefault = candidateRow.value == IMESettings.defaultCandidateFontSize
            && encodingRow.value == IMESettings.defaultSyllableFontSize
        resetButton.isEnabled = !isDefault
        resetButton.alpha = isDefault ? 0.35 : 1
    }

    @objc private func resetTapped() {
        guard candidateRow.value != IMESettings.defaultCandidateFontSize
                || encodingRow.value != IMESettings.defaultSyllableFontSize else { return }
        candidateRow.configure(value: IMESettings.defaultCandidateFontSize)
        encodingRow.configure(value: IMESettings.defaultSyllableFontSize)
        rowChanged()
    }

    @objc private func doneTapped() {
        delegate?.candidateSettingsViewDidFinish(self)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let compact = landscape || bounds.height < 200
        let padX: CGFloat = 10
        let topPad: CGFloat = compact ? 2 : 6
        let bottomPad: CGFloat = compact ? 2 : 6
        let headerH: CGFloat = compact ? 20 : 26
        let gap: CGFloat = compact ? 2 : 5
        let rowH: CGFloat = compact ? 28 : 36
        let rowGap: CGFloat = compact ? 2 : 4
        let width = bounds.width
        let contentWidth = max(0, width - padX * 2)

        titleLabel.frame = CGRect(x: padX, y: topPad, width: 120, height: headerH)
        let doneWidth: CGFloat = 44
        doneButton.frame = CGRect(x: width - padX - doneWidth, y: topPad, width: doneWidth, height: headerH)
        let resetWidth: CGFloat = 64
        resetButton.frame = CGRect(
            x: doneButton.frame.minX - 2 - resetWidth, y: topPad, width: resetWidth, height: headerH)

        let controlsHeight = rowH * 2 + rowGap
        let controlsY = bounds.height - bottomPad - controlsHeight
        candidateRow.frame = CGRect(x: padX + 2, y: controlsY, width: max(0, contentWidth - 4), height: rowH)
        encodingRow.frame = CGRect(
            x: padX + 2, y: controlsY + rowH + rowGap, width: max(0, contentWidth - 4), height: rowH)

        let previewY = topPad + headerH + gap
        let previewHeight = max(0, controlsY - gap - previewY)
        previewView.frame = CGRect(x: padX, y: previewY, width: contentWidth, height: previewHeight)
    }
}

// MARK: - 数值调节行

/// 一行数值调节（字号 / 内联数量等共用）：标签 + − + 滑块 + + + 数值（带单位）。
final class NumericControlRow: UIView {
    private let titleLabel = UILabel()
    private let minusButton = UIButton(type: .system)
    private let slider = UISlider()
    private let plusButton = UIButton(type: .system)
    private let valueLabel = UILabel()
    private let range: ClosedRange<Int>
    private let unit: String
    private let stepNames: (decrease: String, increase: String)
    private let sliderSuffix: String
    private(set) var value: Int
    var onChange: ((Int) -> Void)?

    init(title: String, range: ClosedRange<Int>, defaultValue: Int, unit: String = "pt",
         stepNames: (decrease: String, increase: String) = ("变小", "变大"),
         sliderSuffix: String = "大小") {
        self.range = range
        self.unit = unit
        self.stepNames = stepNames
        self.sliderSuffix = sliderSuffix
        self.value = min(range.upperBound, max(range.lowerBound, defaultValue))
        super.init(frame: .zero)

        titleLabel.text = title
        titleLabel.font = .systemFont(ofSize: 12.5, weight: .semibold)
        titleLabel.textColor = KeyboardTheme.keyText
        addSubview(titleLabel)

        configureStepButton(minusButton, title: "−", delta: -1,
                            accessibilityLabel: "\(title)\(stepNames.decrease)")
        configureStepButton(plusButton, title: "+", delta: 1,
                            accessibilityLabel: "\(title)\(stepNames.increase)")

        slider.minimumValue = Float(range.lowerBound)
        slider.maximumValue = Float(range.upperBound)
        slider.isContinuous = true
        slider.minimumTrackTintColor = KeyboardTheme.accent
        slider.maximumTrackTintColor = KeyboardTheme.separator
        slider.addTarget(self, action: #selector(sliderChanged), for: .valueChanged)
        slider.accessibilityLabel = "\(title)\(sliderSuffix)"
        addSubview(slider)

        valueLabel.textAlignment = .right
        valueLabel.textColor = KeyboardTheme.keyText
        addSubview(valueLabel)

        refresh(animated: false)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    private func configureStepButton(_ button: UIButton, title: String, delta: Int,
                                     accessibilityLabel: String) {
        button.setTitle(title, for: .normal)
        button.titleLabel?.font = .systemFont(ofSize: 16, weight: .semibold)
        button.setTitleColor(KeyboardTheme.accent, for: .normal)
        button.backgroundColor = KeyboardTheme.panelCard
        button.layer.cornerRadius = 8
        button.layer.cornerCurve = .continuous
        button.tag = delta
        button.accessibilityLabel = accessibilityLabel
        button.addTarget(self, action: #selector(stepTapped(_:)), for: .touchUpInside)
        addSubview(button)
    }

    /// 外部同步当前值（不触发 onChange）
    func configure(value newValue: Int) {
        let clamped = min(range.upperBound, max(range.lowerBound, newValue))
        guard clamped != value else { return }
        value = clamped
        refresh(animated: false)
    }

    @objc private func stepTapped(_ sender: UIButton) {
        setValue(value + sender.tag, notify: true)
    }

    @objc private func sliderChanged() {
        setValue(Int(slider.value.rounded()), notify: true)
    }

    private func setValue(_ newValue: Int, notify: Bool) {
        let clamped = min(range.upperBound, max(range.lowerBound, newValue))
        guard clamped != value else {
            // 拖到非整数位置时把滑块吸回整数值
            if slider.value != Float(clamped) { slider.value = Float(clamped) }
            return
        }
        value = clamped
        refresh(animated: true)
        if notify { onChange?(clamped) }
    }

    private func refresh(animated: Bool) {
        slider.value = Float(value)
        minusButton.isEnabled = value > range.lowerBound
        plusButton.isEnabled = value < range.upperBound
        minusButton.alpha = minusButton.isEnabled ? 1 : 0.35
        plusButton.alpha = plusButton.isEnabled ? 1 : 0.35

        let numberFont = UIFont.monospacedDigitSystemFont(ofSize: 12.5, weight: .semibold)
        let unitFont = UIFont.systemFont(ofSize: 10, weight: .medium)
        let text = NSMutableAttributedString(
            string: "\(value)",
            attributes: [.font: numberFont, .foregroundColor: KeyboardTheme.keyText])
        text.append(NSAttributedString(
            string: unit,
            attributes: [.font: unitFont, .foregroundColor: KeyboardTheme.secondaryText]))
        valueLabel.attributedText = text
        setNeedsLayout()
        if animated {
            valueLabel.transform = CGAffineTransform(scaleX: 1.08, y: 1.08)
            UIView.animate(withDuration: 0.18) { self.valueLabel.transform = .identity }
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let h = bounds.height
        let compact = h < 34
        let buttonSize: CGFloat = compact ? 26 : 28
        let titleWidth: CGFloat = 46
        titleLabel.frame = CGRect(x: 0, y: 0, width: titleWidth, height: h)
        minusButton.frame = CGRect(x: titleWidth, y: (h - buttonSize) / 2, width: buttonSize, height: buttonSize)
        let valueWidth: CGFloat = 40
        valueLabel.frame = CGRect(x: bounds.width - valueWidth, y: 0, width: valueWidth, height: h)
        plusButton.frame = CGRect(
            x: valueLabel.frame.minX - 6 - buttonSize, y: (h - buttonSize) / 2,
            width: buttonSize, height: buttonSize)
        let sliderX = minusButton.frame.maxX + 6
        let sliderWidth = max(0, plusButton.frame.minX - 6 - sliderX)
        slider.frame = CGRect(x: sliderX, y: (h - 28) / 2, width: sliderWidth, height: 28)
    }
}

// MARK: - 实时预览卡

/// 预览卡：上方「实时预览 + 当前样式」标签，下面编码行与候选行。
/// 候选行跟随当前候选样式：经典候选（浅底首选）或星语词块（蓝底 + 百分比），字号与真实键盘同一套换算。
private final class CandidateSettingsPreviewView: UIView {
    private let captionLabel = UILabel()
    private let styleTagLabel = UILabel()
    private var encodingLabels: [UILabel] = []
    private var candidateViews: [UIView] = []
    private var novaTextLabels: [UILabel] = []
    private var novaShareLabels: [UILabel] = []
    private let tagFont = UIFont.systemFont(ofSize: 9.5, weight: .medium)
    private var encodingFont = UIFont.systemFont(ofSize: 14, weight: .regular)
    private var candidateFont = UIFont.systemFont(ofSize: 20, weight: .regular)
    private var shareFont = UIFont.monospacedDigitSystemFont(ofSize: 8, weight: .regular)
    private var isNova = false
    private var showsProbability = true

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = KeyboardTheme.panelCard
        layer.cornerRadius = 12
        layer.cornerCurve = .continuous
        layer.borderWidth = 1
        clipsToBounds = true
        updateBorderColor()

        captionLabel.text = "实时预览"
        captionLabel.font = .systemFont(ofSize: 10, weight: .semibold)
        captionLabel.textColor = KeyboardTheme.secondaryText
        addSubview(captionLabel)

        styleTagLabel.font = tagFont
        styleTagLabel.textColor = KeyboardTheme.secondaryText
        styleTagLabel.backgroundColor = KeyboardTheme.separator
        styleTagLabel.textAlignment = .center
        styleTagLabel.layer.cornerRadius = 5
        styleTagLabel.layer.cornerCurve = .continuous
        styleTagLabel.layer.masksToBounds = true
        addSubview(styleTagLabel)

        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.updateBorderColor()
        }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    private func updateBorderColor() {
        layer.borderColor = KeyboardTheme.separator.resolvedColor(with: traitCollection).cgColor
    }

    func apply(settings: IMESettings, landscape: Bool) {
        isNova = settings.candidateStyle == .nova
        showsProbability = settings.showCandidateProbability
        styleTagLabel.text = settings.candidateStyle.title

        encodingLabels.forEach { $0.removeFromSuperview() }
        candidateViews.forEach { $0.removeFromSuperview() }
        encodingLabels = []
        candidateViews = []
        novaTextLabels = []
        novaShareLabels = []

        // 编码行：与 CompositionStripView 同一套字号换算（竖屏=设置值，横屏 0.85）
        let encSize = CGFloat(settings.syllableFontSize) * (landscape ? 0.85 : 1)
        encodingFont = .systemFont(ofSize: encSize, weight: .regular)
        let syllables = isNova
            ? ["jin", "tian", "tian", "qi", "zhen", "hao"]
            : ["ni", "hao"]
        for (i, text) in syllables.enumerated() {
            let label = UILabel()
            label.text = text
            label.font = encodingFont
            label.textAlignment = .center
            label.textColor = i == 0 ? KeyboardTheme.accentText : KeyboardTheme.keyText
            label.backgroundColor = i == 0 ? KeyboardTheme.accent : .clear
            label.layer.cornerRadius = 4
            label.layer.cornerCurve = .continuous
            label.layer.masksToBounds = true
            addSubview(label)
            encodingLabels.append(label)
        }

        if isNova {
            // 星语词块：与经典候选栏字号完全一致（竖屏=设置值、横屏=设置值×0.85）
            let scale = NovaCandidatePanelView.fontScale(forCandidateFontSize: settings.candidateFontSize)
            let fontSize = NovaCandidatePanelView.candidateFontPointSize(fontScale: scale, landscape: landscape)
            candidateFont = .systemFont(ofSize: fontSize, weight: .medium)
            let shareBase: CGFloat = landscape ? 7 : 8
            shareFont = .monospacedDigitSystemFont(ofSize: shareBase * scale, weight: .regular)
            for (text, share) in [("今天", "98%"), ("天气", "92%"), ("真好", "88%")] {
                let chip = UIView()
                chip.backgroundColor = KeyboardTheme.novaBlue
                chip.layer.cornerRadius = 6
                chip.layer.cornerCurve = .continuous
                let textLabel = UILabel()
                textLabel.text = text
                textLabel.font = candidateFont
                textLabel.textColor = KeyboardTheme.novaChipText
                textLabel.textAlignment = .center
                chip.addSubview(textLabel)
                let shareLabel = UILabel()
                shareLabel.text = share
                shareLabel.font = shareFont
                shareLabel.textColor = KeyboardTheme.novaChipText.withAlphaComponent(0.85)
                shareLabel.textAlignment = .center
                chip.addSubview(shareLabel)
                addSubview(chip)
                candidateViews.append(chip)
                novaTextLabels.append(textLabel)
                novaShareLabels.append(shareLabel)
            }
        } else {
            // 经典候选：首选加粗带浅底，其余常规
            candidateFont = CandidateCell.font(
                isFirst: false, landscape: landscape, fontSize: settings.candidateFontSize)
            let firstFont = CandidateCell.font(
                isFirst: true, landscape: landscape, fontSize: settings.candidateFontSize)
            for (i, text) in ["你好", "拟好", "泥好", "尼豪"].enumerated() {
                let label = UILabel()
                label.text = text
                label.font = i == 0 ? firstFont : candidateFont
                label.textColor = KeyboardTheme.keyText
                label.textAlignment = .center
                label.backgroundColor = i == 0 ? KeyboardTheme.firstCandidateBackground : .clear
                label.layer.cornerRadius = 6
                label.layer.cornerCurve = .continuous
                label.layer.masksToBounds = true
                addSubview(label)
                candidateViews.append(label)
            }
        }
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let padX: CGFloat = 10
        let compact = bounds.height < 80
        let capH: CGFloat = 12
        let capY: CGFloat = compact ? 3 : 5
        let bottomInset: CGFloat = compact ? 3 : 5
        let rowGap: CGFloat = compact ? 2 : 3
        captionLabel.frame = CGRect(x: padX, y: capY, width: 80, height: capH)
        let tagText = styleTagLabel.text ?? ""
        let tagWidth = ceil((tagText as NSString).size(withAttributes: [.font: tagFont]).width) + 12
        styleTagLabel.frame = CGRect(
            x: max(padX + 80, bounds.width - padX - tagWidth), y: capY, width: tagWidth, height: capH)

        // 编码行
        var y = capY + capH + rowGap
        let encodingHeight = ceil(encodingFont.lineHeight) + 4
        var x = padX
        for label in encodingLabels {
            let text = label.text ?? ""
            let width = ceil((text as NSString).size(withAttributes: [.font: encodingFont]).width) + 8
            label.frame = CGRect(x: x, y: y, width: width, height: encodingHeight)
            x += width + 2
        }
        y += encodingHeight + rowGap

        let availableHeight = max(0, bounds.height - y - bottomInset)
        if isNova {
            let textLine = ceil(candidateFont.lineHeight)
            let shareLine = ceil(shareFont.lineHeight)
            let showsShare = showsProbability && availableHeight >= textLine + shareLine
            let chipHeight = min(availableHeight,
                                 showsShare ? textLine + shareLine : textLine + 2)
            let chipY = y + max(0, (availableHeight - chipHeight) / 2)
            var cx = padX
            for (i, chip) in candidateViews.enumerated() {
                guard i < novaTextLabels.count, i < novaShareLabels.count else { continue }
                let text = novaTextLabels[i].text ?? ""
                // 概率在下方第二行，宽度只按文字算，与真实词块一致
                let textWidth = (text as NSString).size(withAttributes: [.font: candidateFont]).width
                let width = ceil(textWidth) + 16
                chip.frame = CGRect(x: cx, y: chipY, width: width, height: chipHeight)
                novaTextLabels[i].frame = CGRect(
                    x: 2, y: 1, width: max(0, width - 4),
                    height: showsShare ? max(0, chipHeight - shareLine - 2) : max(0, chipHeight - 2))
                novaShareLabels[i].isHidden = !showsShare
                novaShareLabels[i].frame = CGRect(
                    x: 2, y: max(0, chipHeight - shareLine - 1),
                    width: max(0, width - 4), height: shareLine)
                cx += width + 3
            }
        } else {
            let lineHeight = ceil(candidateFont.lineHeight)
            let itemHeight = min(availableHeight, lineHeight + 4)
            let itemY = y + max(0, (availableHeight - itemHeight) / 2)
            var cx = padX
            for view in candidateViews {
                guard let label = view as? UILabel else { continue }
                let font: UIFont = label.font ?? candidateFont
                let text = label.text ?? ""
                let width = ceil((text as NSString).size(withAttributes: [.font: font]).width) + 14
                label.frame = CGRect(x: cx, y: itemY, width: width, height: itemHeight)
                cx += width + 2
            }
        }
    }
}
