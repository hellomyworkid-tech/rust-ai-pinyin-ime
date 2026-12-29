import UIKit

protocol NovaInlineSettingsViewDelegate: AnyObject {
    /// 调整单字 / 双字 / 三字 / 四字词的内联显示数量（首选 + 备选合计）
    func novaInlineSettingsView(_ view: NovaInlineSettingsView,
                                didChangeSingle single: Int,
                                double: Int,
                                triple: Int,
                                quad: Int)
    /// 点「完成」返回快捷设置网格
    func novaInlineSettingsViewDidFinish(_ view: NovaInlineSettingsView)
}

/// 星语整句内联显示数量子页面：在快捷设置面板的按键区原位显示，不改变键盘高度。
/// 标题栏（恢复默认 / 完成）+ 说明 + 四行数量调节（单字词 / 双字词 / 三字词 / 四字词，首选 + 备选合计）。
final class NovaInlineSettingsView: UIView {
    weak var delegate: NovaInlineSettingsViewDelegate?

    private let titleLabel = UILabel()
    private let resetButton = UIButton(type: .system)
    private let doneButton = UIButton(type: .system)
    private let captionLabel = UILabel()
    private let singleRow = NumericControlRow(
        title: "单字词",
        range: IMESettings.novaInlineTotalRange,
        defaultValue: IMESettings.defaultNovaInlineSingleTotal,
        unit: "个",
        stepNames: ("减少", "增加"),
        sliderSuffix: "显示数量")
    private let doubleRow = NumericControlRow(
        title: "双字词",
        range: IMESettings.novaInlineTotalRange,
        defaultValue: IMESettings.defaultNovaInlineDoubleTotal,
        unit: "个",
        stepNames: ("减少", "增加"),
        sliderSuffix: "显示数量")
    private let tripleRow = NumericControlRow(
        title: "三字词",
        range: IMESettings.novaInlineTotalRange,
        defaultValue: IMESettings.defaultNovaInlineTripleTotal,
        unit: "个",
        stepNames: ("减少", "增加"),
        sliderSuffix: "显示数量")
    private let quadRow = NumericControlRow(
        title: "四字词",
        range: IMESettings.novaInlineTotalRange,
        defaultValue: IMESettings.defaultNovaInlineQuadTotal,
        unit: "个",
        stepNames: ("减少", "增加"),
        sliderSuffix: "显示数量")
    private var rows: [NumericControlRow] { [singleRow, doubleRow, tripleRow, quadRow] }
    private var settings = IMESettings()
    private var landscape = false

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = KeyboardTheme.background

        titleLabel.text = "星语内联数量"
        titleLabel.font = .systemFont(ofSize: 14, weight: .semibold)
        titleLabel.textColor = KeyboardTheme.keyText
        addSubview(titleLabel)

        resetButton.setTitle("恢复默认", for: .normal)
        resetButton.titleLabel?.font = .systemFont(ofSize: 12, weight: .medium)
        resetButton.setTitleColor(KeyboardTheme.secondaryText, for: .normal)
        resetButton.addTarget(self, action: #selector(resetTapped), for: .touchUpInside)
        resetButton.accessibilityLabel = "恢复默认内联数量"
        addSubview(resetButton)

        doneButton.setTitle("完成", for: .normal)
        doneButton.titleLabel?.font = .systemFont(ofSize: 12, weight: .semibold)
        doneButton.setTitleColor(KeyboardTheme.accent, for: .normal)
        doneButton.addTarget(self, action: #selector(doneTapped), for: .touchUpInside)
        doneButton.accessibilityLabel = "完成内联数量设置"
        addSubview(doneButton)

        captionLabel.text = "首选 + 备选合计显示数量（1 = 仅首选，不内联）"
        captionLabel.font = .systemFont(ofSize: 10.5, weight: .medium)
        captionLabel.textColor = KeyboardTheme.secondaryText
        captionLabel.adjustsFontSizeToFitWidth = true
        captionLabel.minimumScaleFactor = 0.85
        addSubview(captionLabel)

        for row in rows {
            addSubview(row)
            row.onChange = { [weak self] _ in self?.rowChanged() }
        }
        refreshResetButton()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    /// 由面板在每次 render 时同步当前设置（含 App 端改过的数量）与横竖屏
    func apply(_ newSettings: IMESettings, landscape newLandscape: Bool) {
        settings = newSettings
        landscape = newLandscape
        singleRow.configure(value: newSettings.novaInlineSingleTotal)
        doubleRow.configure(value: newSettings.novaInlineDoubleTotal)
        tripleRow.configure(value: newSettings.novaInlineTripleTotal)
        quadRow.configure(value: newSettings.novaInlineQuadTotal)
        refreshResetButton()
        setNeedsLayout()
    }

    private func rowChanged() {
        settings.novaInlineSingleTotal = singleRow.value
        settings.novaInlineDoubleTotal = doubleRow.value
        settings.novaInlineTripleTotal = tripleRow.value
        settings.novaInlineQuadTotal = quadRow.value
        refreshResetButton()
        delegate?.novaInlineSettingsView(
            self,
            didChangeSingle: singleRow.value,
            double: doubleRow.value,
            triple: tripleRow.value,
            quad: quadRow.value)
    }

    private var isDefault: Bool {
        singleRow.value == IMESettings.defaultNovaInlineSingleTotal
            && doubleRow.value == IMESettings.defaultNovaInlineDoubleTotal
            && tripleRow.value == IMESettings.defaultNovaInlineTripleTotal
            && quadRow.value == IMESettings.defaultNovaInlineQuadTotal
    }

    private func refreshResetButton() {
        resetButton.isEnabled = !isDefault
        resetButton.alpha = isDefault ? 0.35 : 1
    }

    @objc private func resetTapped() {
        guard !isDefault else { return }
        singleRow.configure(value: IMESettings.defaultNovaInlineSingleTotal)
        doubleRow.configure(value: IMESettings.defaultNovaInlineDoubleTotal)
        tripleRow.configure(value: IMESettings.defaultNovaInlineTripleTotal)
        quadRow.configure(value: IMESettings.defaultNovaInlineQuadTotal)
        rowChanged()
    }

    @objc private func doneTapped() {
        delegate?.novaInlineSettingsViewDidFinish(self)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let compact = landscape || bounds.height < 200
        let padX: CGFloat = 10
        let topPad: CGFloat = compact ? 2 : 6
        let bottomPad: CGFloat = compact ? 2 : 6
        let headerH: CGFloat = compact ? 20 : 26
        let gap: CGFloat = compact ? 2 : 4
        let rowH: CGFloat = compact ? 26 : 32
        let rowGap: CGFloat = compact ? 2 : 3
        let captionH: CGFloat = compact ? 0 : 14
        let width = bounds.width
        let contentWidth = max(0, width - padX * 2)

        titleLabel.frame = CGRect(x: padX, y: topPad, width: 140, height: headerH)
        let doneWidth: CGFloat = 44
        doneButton.frame = CGRect(x: width - padX - doneWidth, y: topPad, width: doneWidth, height: headerH)
        let resetWidth: CGFloat = 64
        resetButton.frame = CGRect(
            x: doneButton.frame.minX - 2 - resetWidth, y: topPad, width: resetWidth, height: headerH)

        captionLabel.isHidden = compact
        if !compact {
            captionLabel.frame = CGRect(x: padX + 2, y: topPad + headerH + gap,
                                        width: contentWidth - 4, height: captionH)
        } else {
            captionLabel.frame = .zero
        }

        let controlsHeight = rowH * CGFloat(rows.count) + rowGap * CGFloat(rows.count - 1)
        let controlsY = bounds.height - bottomPad - controlsHeight
        for (index, row) in rows.enumerated() {
            row.frame = CGRect(
                x: padX + 2,
                y: controlsY + CGFloat(index) * (rowH + rowGap),
                width: max(0, contentWidth - 4),
                height: rowH)
        }
    }
}
