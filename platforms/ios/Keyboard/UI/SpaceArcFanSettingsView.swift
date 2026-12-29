import UIKit

/// 扇形菜单设置子页面：在快捷设置面板的按键区原位显示，不改变键盘高度。
///
/// 上排五格 = 内圈、下排五格 = 外圈；点格子展开动作列表，选中即写回
/// `IMESettings.spaceArcFanActions`（左右手共用同一份动作表）。底部可调格子底色不透明度。
protocol SpaceArcFanSettingsViewDelegate: AnyObject {
    /// 十格动作表（内圈五格在前）或底色不透明度变了，调用方一次性保存并刷新
    func spaceArcFanSettingsView(_ view: SpaceArcFanSettingsView,
                                 didChangeActions actions: [IMESettings.SwipeAction],
                                 backgroundPercent: Int)
    /// 点「完成」返回快捷设置网格
    func spaceArcFanSettingsViewDidFinish(_ view: SpaceArcFanSettingsView)
}

final class SpaceArcFanSettingsView: UIView {
    private let titleLabel = UILabel()
    private let resetButton = UIButton(type: .system)
    private let doneButton = UIButton(type: .system)
    private let captionLabel = UILabel()
    private let cellButtons: [UIButton] = (0..<10).map { _ in UIButton(type: .system) }
    private let backgroundRow = NumericControlRow(
        title: "底色",
        range: IMESettings.spaceArcFanBackgroundRange,
        defaultValue: IMESettings.defaultSpaceArcFanBackgroundPercent,
        unit: "%",
        stepNames: ("变淡", "变浓"),
        sliderSuffix: "不透明度")

    /// 展开的动作列表：盖在网格上，点遮罩或再点一次同一格收起
    private let dimView = UIView()
    private let listContainer = UIView()
    private let listScroll = UIScrollView()
    private let optionButtons: [UIButton] = IMESettings.SwipeAction.fanOptions.enumerated().map { index, action in
        let button = UIButton(type: .system)
        button.tag = index
        button.setTitle(action.title, for: .normal)
        return button
    }

    weak var delegate: SpaceArcFanSettingsViewDelegate?

    private var actions = IMESettings.SwipeAction.defaultFanActions
    private var backgroundPercent = IMESettings.defaultSpaceArcFanBackgroundPercent
    private var editingSlot: Int?
    private var landscape = false

    private static let optionRowHeight: CGFloat = 30

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = KeyboardTheme.background

        titleLabel.text = "扇形菜单"
        titleLabel.font = .systemFont(ofSize: 14, weight: .semibold)
        titleLabel.textColor = KeyboardTheme.keyText
        addSubview(titleLabel)

        resetButton.setTitle("恢复默认", for: .normal)
        resetButton.titleLabel?.font = .systemFont(ofSize: 12, weight: .medium)
        resetButton.setTitleColor(KeyboardTheme.secondaryText, for: .normal)
        resetButton.addTarget(self, action: #selector(resetTapped), for: .touchUpInside)
        resetButton.accessibilityLabel = "恢复默认扇形菜单"
        addSubview(resetButton)

        doneButton.setTitle("完成", for: .normal)
        doneButton.titleLabel?.font = .systemFont(ofSize: 12, weight: .semibold)
        doneButton.setTitleColor(KeyboardTheme.accent, for: .normal)
        doneButton.addTarget(self, action: #selector(doneTapped), for: .touchUpInside)
        doneButton.accessibilityLabel = "完成扇形菜单设置"
        addSubview(doneButton)

        captionLabel.text = "上排内圈 · 下排外圈，左右手共用；点格子改动作"
        captionLabel.font = .systemFont(ofSize: 10.5, weight: .medium)
        captionLabel.textColor = KeyboardTheme.secondaryText
        captionLabel.adjustsFontSizeToFitWidth = true
        captionLabel.minimumScaleFactor = 0.85
        addSubview(captionLabel)

        for (slot, button) in cellButtons.enumerated() {
            button.tag = slot
            button.titleLabel?.font = .systemFont(ofSize: 12, weight: .medium)
            button.layer.cornerRadius = 8
            button.layer.cornerCurve = .continuous
            button.addTarget(self, action: #selector(cellTapped(_:)), for: .touchUpInside)
            addSubview(button)
        }

        backgroundRow.onChange = { [weak self] value in self?.backgroundChanged(value) }
        addSubview(backgroundRow)

        dimView.backgroundColor = UIColor.black.withAlphaComponent(0.28)
        dimView.isHidden = true
        dimView.addGestureRecognizer(UITapGestureRecognizer(target: self, action: #selector(closeList)))
        addSubview(dimView)

        listContainer.backgroundColor = KeyboardTheme.panelCardActive
        listContainer.layer.cornerRadius = 10
        listContainer.layer.cornerCurve = .continuous
        listContainer.clipsToBounds = true
        listContainer.isHidden = true
        listScroll.showsVerticalScrollIndicator = true
        listScroll.alwaysBounceVertical = true
        listContainer.addSubview(listScroll)
        addSubview(listContainer)

        for button in optionButtons {
            button.titleLabel?.font = .systemFont(ofSize: 13)
            button.titleLabel?.adjustsFontSizeToFitWidth = true
            button.contentHorizontalAlignment = .left
            button.addTarget(self, action: #selector(optionTapped(_:)), for: .touchUpInside)
            listScroll.addSubview(button)
        }

        refreshCells()
        refreshResetButton()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    /// 面板每次 render 都会同步当前设置（含 App 端改过的动作表）与横竖屏
    func apply(_ newSettings: IMESettings, landscape newLandscape: Bool) {
        let normalized = SwipeActionNormalizer.normalize(newSettings.spaceArcFanActions)
        actions = normalized
        backgroundPercent = IMESettings.spaceArcFanBackgroundRange.clamped(
            newSettings.spaceArcFanBackgroundPercent)
        landscape = newLandscape
        closeList()
        backgroundRow.configure(value: backgroundPercent)
        refreshCells()
        refreshResetButton()
        setNeedsLayout()
    }

    private var isDefault: Bool {
        actions == IMESettings.SwipeAction.defaultFanActions
            && backgroundPercent == IMESettings.defaultSpaceArcFanBackgroundPercent
    }

    private func refreshCells() {
        for (slot, button) in cellButtons.enumerated() {
            guard actions.indices.contains(slot) else { continue }
            let action = actions[slot]
            let ring = slot < 5 ? "内圈" : "外圈"
            let index = slot % 5 + 1
            button.setTitle(action.shortTitle ?? action.title, for: .normal)
            button.accessibilityLabel = "\(ring)第\(index)格，当前 \(action.title)"
            button.accessibilityTraits = .button
            let highlighted = editingSlot == slot
            button.backgroundColor = highlighted
                ? KeyboardTheme.panelAccentFill : KeyboardTheme.panelCard
            button.setTitleColor(highlighted ? KeyboardTheme.pinnedText : KeyboardTheme.keyText,
                                 for: .normal)
        }
    }

    private func refreshResetButton() {
        resetButton.isEnabled = !isDefault
        resetButton.alpha = isDefault ? 0.35 : 1
    }

    private func refreshOptions() {
        guard let slot = editingSlot else { return }
        let current = actions[slot]
        for (index, button) in optionButtons.enumerated() {
            let options = IMESettings.SwipeAction.fanOptions
            guard options.indices.contains(index) else { continue }
            let selected = options[index] == current
            button.setTitle((selected ? "✓ " : "　") + options[index].title, for: .normal)
            button.setTitleColor(selected ? KeyboardTheme.accent : KeyboardTheme.keyText,
                                  for: .normal)
            button.accessibilityLabel = options[index].title
            button.accessibilityTraits = selected ? [.button, .selected] : [.button]
        }
    }

    private func notifyChanges() {
        delegate?.spaceArcFanSettingsView(self, didChangeActions: actions,
                                          backgroundPercent: backgroundPercent)
    }

    private func backgroundChanged(_ value: Int) {
        backgroundPercent = value
        refreshResetButton()
        notifyChanges()
    }

    @objc private func cellTapped(_ sender: UIButton) {
        let slot = sender.tag
        if editingSlot == slot {
            closeList()
            return
        }
        editingSlot = slot
        dimView.isHidden = false
        listContainer.isHidden = false
        refreshCells()
        refreshOptions()
        // 列表刚从隐藏切成显示，先强制排版一次再算滚动位置，否则首次打开会停在顶部
        setNeedsLayout()
        layoutIfNeeded()
        // 定位到当前动作，省得每次都从「上屏首选」开始翻
        if let active = editingSlot,
           let index = IMESettings.SwipeAction.fanOptions.firstIndex(of: actions[active]) {
            let y = CGFloat(index) * Self.optionRowHeight - listScroll.bounds.height / 2
            listScroll.setContentOffset(
                CGPoint(x: 0, y: max(0, y)), animated: false)
        }
    }

    @objc private func closeList() {
        guard editingSlot != nil else { return }
        editingSlot = nil
        dimView.isHidden = true
        listContainer.isHidden = true
        refreshCells()
    }

    @objc private func optionTapped(_ sender: UIButton) {
        guard let slot = editingSlot,
              IMESettings.SwipeAction.fanOptions.indices.contains(sender.tag) else { return }
        let action = IMESettings.SwipeAction.fanOptions[sender.tag]
        closeList()
        guard actions[slot] != action else { return }
        actions[slot] = action
        refreshCells()
        refreshResetButton()
        notifyChanges()
    }

    @objc private func resetTapped() {
        guard !isDefault else { return }
        actions = IMESettings.SwipeAction.defaultFanActions
        backgroundPercent = IMESettings.defaultSpaceArcFanBackgroundPercent
        backgroundRow.configure(value: backgroundPercent)
        refreshCells()
        refreshResetButton()
        notifyChanges()
    }

    @objc private func doneTapped() {
        delegate?.spaceArcFanSettingsViewDidFinish(self)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let compact = landscape || bounds.height < 200
        let padX: CGFloat = 10
        let topPad: CGFloat = compact ? 2 : 6
        let bottomPad: CGFloat = compact ? 2 : 6
        let headerH: CGFloat = compact ? 20 : 26
        let gap: CGFloat = compact ? 2 : 4
        let captionH: CGFloat = compact ? 0 : 13
        let width = bounds.width
        let contentWidth = max(0, width - padX * 2)

        titleLabel.frame = CGRect(x: padX, y: topPad, width: 140, height: headerH)
        let doneWidth: CGFloat = 44
        doneButton.frame = CGRect(x: width - padX - doneWidth, y: topPad,
                                  width: doneWidth, height: headerH)
        let resetWidth: CGFloat = 64
        resetButton.frame = CGRect(x: doneButton.frame.minX - 2 - resetWidth, y: topPad,
                                   width: resetWidth, height: headerH)

        captionLabel.isHidden = compact
        captionLabel.frame = compact
            ? .zero
            : CGRect(x: padX + 2, y: topPad + headerH + gap,
                     width: contentWidth - 4, height: captionH)

        let bgRowH: CGFloat = compact ? 26 : 32
        let bgY = bounds.height - bottomPad - bgRowH
        backgroundRow.frame = CGRect(x: padX + 2, y: bgY,
                                     width: max(0, contentWidth - 4), height: bgRowH)

        let contentTop = topPad + headerH + gap + (compact ? 0 : captionH + gap) + gap
        let contentBottom = bgY - gap
        let available = max(0, contentBottom - contentTop)
        let cellGap: CGFloat = compact ? 3 : 4
        let cellH = min(compact ? 26 : 32, max(20, (available - cellGap) / 2))
        let gridH = cellH * 2 + cellGap
        let gridY = contentTop + max(0, (available - gridH) / 2)
        let cellW = max(0, (contentWidth - cellGap * 4) / 5)
        for (slot, button) in cellButtons.enumerated() {
            let row = slot / 5
            let column = slot % 5
            button.frame = CGRect(x: padX + CGFloat(column) * (cellW + cellGap),
                                  y: gridY + CGFloat(row) * (cellH + cellGap),
                                  width: cellW, height: cellH)
            button.titleLabel?.font = .systemFont(
                ofSize: compact ? 11 : 12, weight: .medium)
        }

        let dimTop = topPad + headerH
        dimView.frame = CGRect(x: 0, y: dimTop, width: width,
                               height: max(0, bounds.height - dimTop))
        let listTop = dimTop + gap
        listContainer.frame = CGRect(x: padX, y: listTop,
                                     width: contentWidth,
                                     height: max(0, bounds.height - listTop - bottomPad))
        listScroll.frame = listContainer.bounds
        let optionW = max(0, listScroll.bounds.width - 16)
        for (index, button) in optionButtons.enumerated() {
            button.frame = CGRect(x: 8, y: CGFloat(index) * Self.optionRowHeight,
                                  width: optionW, height: Self.optionRowHeight)
        }
        listScroll.contentSize = CGSize(
            width: listScroll.bounds.width,
            height: CGFloat(optionButtons.count) * Self.optionRowHeight)
    }
}

/// 把外部传进来的动作表收敛到合法十格；坏表回退出厂值。
/// 与 `IMESettings.SwipeAction.normalizedFanActions` 的校验口径保持一致。
private enum SwipeActionNormalizer {
    static func normalize(_ actions: [IMESettings.SwipeAction]) -> [IMESettings.SwipeAction] {
        guard actions.count == IMESettings.SwipeAction.defaultFanActions.count,
              actions.allSatisfy({ IMESettings.SwipeAction.fanOptions.contains($0) }) else {
            return IMESettings.SwipeAction.defaultFanActions
        }
        return actions
    }
}
