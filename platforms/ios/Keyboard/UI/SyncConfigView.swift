import UIKit

protocol SyncConfigViewDelegate: AnyObject {
    /// 点「完成」：保存配置并退出同步页面
    func syncConfigViewDidTapFinish(_ view: SyncConfigView, config: SyncConfig)
    /// 点「测试连接」
    func syncConfigView(_ view: SyncConfigView, didRequestTest config: SyncConfig)
    /// 点「同步」
    func syncConfigView(_ view: SyncConfigView, didRequestSync config: SyncConfig)
}

/// 键盘侧「同步数据」页面：盖在键盘上方（键盘整体向上长高一截），下方按键照常显示，
/// 由控制器把按键转发到当前选中的输入框（与滑动设置的自定义字符输入同一套机制）。
///
/// 纯 UIKit 轻量视图，不加载任何模型；只在用户从快捷设置点进「同步数据」时创建，
/// 内存警告时随其他隐藏面板一起释放，不增加键盘常驻内存。
final class SyncConfigView: UIView {
    enum Field: Int, CaseIterable {
        case url, username, password, passphrase
    }

    /// 长按输入框弹出的快捷菜单动作（控制器统一走与键盘划动相同的处理逻辑）
    enum EditMenuAction {
        case paste, selectAll, copy, cut
    }

    weak var delegate: SyncConfigViewDelegate?
    /// 长按输入框菜单动作（由控制器处理剪贴板读写、完全访问校验与提示）
    var onEditAction: ((EditMenuAction) -> Void)?

    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    private let titleLabel = UILabel()
    private let testButton = UIButton(type: .system)
    private let syncButton = UIButton(type: .system)
    private let finishButton = UIButton(type: .system)
    private let autoSyncButton = UIButton(type: .system)
    private let statusLabel = UILabel()

    private var fieldLabels: [UILabel] = []
    private var fieldRows: [UIView] = []
    private var fields: [UITextField] = []
    private var fieldButtons: [UIButton] = []
    /// 密码 / 加密口令行的「显示 / 隐藏」切换按钮（下标 = Field.rawValue）
    private var visibilityButtons: [Int: UIButton] = [:]
    /// 当前处于明文显示态的密码字段下标
    private var visibleSecretFields: Set<Int> = []
    private var chipButtons: [UIButton] = []
    /// 每个输入框的选中高亮（「全选」后整段选中，输入 / 粘贴会覆盖整段）
    private var selectionViews: [UIView] = []
    /// 每个输入框当前是否处于整段选中态
    private var allSelected: [Bool] = [false, false, false, false]
    /// 长按输入框弹出的快捷菜单（粘贴 / 全选 / 复制 / 剪切）
    private let editMenu = UIView()
    private var editMenuButtons: [UIButton] = []
    /// 快捷菜单当前锚定的输入框下标（nil 表示菜单隐藏）
    private var editMenuField: Int?

    private var config = SyncConfig()
    private var selectedChips: [Bool] = [true, true, true, true]
    private var hasFullAccess = false
    private var busy = false
    private(set) var activeField: Field?

    var hasActiveField: Bool { activeField != nil }

    private static let chipTitles = ["设置", "常用语", "剪贴板", "用户词"]
    private static let fieldTitles = ["网址", "账号", "密码", "加密口令"]
    private static let placeholders = ["https://dav.jianguoyun.com/dav/", "网盘账号 / 邮箱", "应用密码", "两端一致的同步加密口令"]
    private static let editMenuTitles = ["粘贴", "全选", "复制", "剪切"]

    /// 同步页面高度（长在键盘上方，不改变按键区高度）
    static func height(landscape: Bool) -> CGFloat {
        landscape ? 196 : 222
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = KeyboardTheme.background

        titleLabel.text = "同步数据"
        titleLabel.font = .systemFont(ofSize: 14, weight: .semibold)
        titleLabel.textColor = KeyboardTheme.keyText
        addSubview(titleLabel)

        testButton.setTitle("测试连接", for: .normal)
        testButton.titleLabel?.font = .systemFont(ofSize: 12, weight: .medium)
        testButton.setTitleColor(KeyboardTheme.accent, for: .normal)
        testButton.backgroundColor = KeyboardTheme.panelCard
        testButton.layer.cornerRadius = 7
        testButton.layer.cornerCurve = .continuous
        testButton.addTarget(self, action: #selector(tapTest), for: .touchUpInside)
        addSubview(testButton)

        syncButton.setTitle("同步", for: .normal)
        syncButton.titleLabel?.font = .systemFont(ofSize: 12, weight: .semibold)
        syncButton.setTitleColor(KeyboardTheme.accentText, for: .normal)
        syncButton.backgroundColor = KeyboardTheme.accent
        syncButton.layer.cornerRadius = 7
        syncButton.layer.cornerCurve = .continuous
        syncButton.addTarget(self, action: #selector(tapSync), for: .touchUpInside)
        addSubview(syncButton)

        finishButton.setTitle("完成", for: .normal)
        finishButton.titleLabel?.font = .systemFont(ofSize: 12, weight: .medium)
        finishButton.setTitleColor(KeyboardTheme.secondaryText, for: .normal)
        finishButton.addTarget(self, action: #selector(tapFinish), for: .touchUpInside)
        addSubview(finishButton)

        autoSyncButton.titleLabel?.font = .systemFont(ofSize: 11.5, weight: .medium)
        autoSyncButton.layer.cornerRadius = 6
        autoSyncButton.layer.cornerCurve = .continuous
        autoSyncButton.addTarget(self, action: #selector(tapAutoSync), for: .touchUpInside)
        addSubview(autoSyncButton)

        for index in 0..<Field.allCases.count {
            let row = UIView()
            row.layer.cornerRadius = 7
            row.layer.cornerCurve = .continuous
            row.clipsToBounds = true
            addSubview(row)
            fieldRows.append(row)

            let label = UILabel()
            label.text = Self.fieldTitles[index]
            label.font = .systemFont(ofSize: 12, weight: .medium)
            label.textAlignment = .center
            row.addSubview(label)
            fieldLabels.append(label)

            let selection = UIView()
            selection.backgroundColor = KeyboardTheme.accent.withAlphaComponent(0.22)
            selection.layer.cornerRadius = 3
            selection.isUserInteractionEnabled = false
            selection.isHidden = true
            row.addSubview(selection)
            selectionViews.append(selection)

            let field = UITextField()
            field.font = .systemFont(ofSize: 13)
            field.textColor = KeyboardTheme.keyText
            field.backgroundColor = .clear
            field.borderStyle = .none
            field.placeholder = Self.placeholders[index]
            field.autocorrectionType = .no
            field.autocapitalizationType = .none
            field.spellCheckingType = .no
            field.smartQuotesType = .no
            field.smartDashesType = .no
            field.isSecureTextEntry = index == Field.password.rawValue || index == Field.passphrase.rawValue
            field.isUserInteractionEnabled = false
            row.addSubview(field)
            fields.append(field)

            let button = UIButton(type: .custom)
            button.backgroundColor = .clear
            button.tag = index
            button.addTarget(self, action: #selector(tapField(_:)), for: .touchUpInside)
            let longPress = UILongPressGestureRecognizer(target: self, action: #selector(longPressField(_:)))
            longPress.minimumPressDuration = 0.4
            button.addGestureRecognizer(longPress)
            row.addSubview(button)
            fieldButtons.append(button)

            // 密码 / 加密口令：行右端加「显示 / 隐藏」切换
            if index == Field.password.rawValue || index == Field.passphrase.rawValue {
                let vis = UIButton(type: .system)
                vis.setTitle("显示", for: .normal)
                vis.titleLabel?.font = .systemFont(ofSize: 11, weight: .medium)
                vis.tintColor = KeyboardTheme.secondaryText
                vis.tag = index
                vis.addTarget(self, action: #selector(toggleFieldVisibility(_:)), for: .touchUpInside)
                row.addSubview(vis)
                visibilityButtons[index] = vis
            }
        }

        for index in 0..<Self.chipTitles.count {
            let button = UIButton(type: .system)
            button.setTitle(Self.chipTitles[index], for: .normal)
            button.titleLabel?.font = .systemFont(ofSize: 12, weight: .medium)
            button.layer.cornerRadius = 7
            button.layer.cornerCurve = .continuous
            button.tag = index
            button.addTarget(self, action: #selector(tapChip(_:)), for: .touchUpInside)
            addSubview(button)
            chipButtons.append(button)
        }

        statusLabel.font = .systemFont(ofSize: 11)
        statusLabel.textColor = KeyboardTheme.secondaryText
        statusLabel.numberOfLines = 1
        statusLabel.adjustsFontSizeToFitWidth = true
        statusLabel.minimumScaleFactor = 0.8
        addSubview(statusLabel)

        editMenu.backgroundColor = KeyboardTheme.panelCard
        editMenu.layer.cornerRadius = 8
        editMenu.layer.cornerCurve = .continuous
        editMenu.layer.borderWidth = 1
        editMenu.layer.borderColor = KeyboardTheme.separator.resolvedColor(with: traitCollection).cgColor
        editMenu.clipsToBounds = true
        editMenu.isHidden = true
        addSubview(editMenu)
        for (index, title) in Self.editMenuTitles.enumerated() {
            let button = UIButton(type: .system)
            button.setTitle(title, for: .normal)
            button.titleLabel?.font = .systemFont(ofSize: 12, weight: .medium)
            button.setTitleColor(KeyboardTheme.accent, for: .normal)
            button.tag = index
            button.addTarget(self, action: #selector(tapEditMenu(_:)), for: .touchUpInside)
            editMenu.addSubview(button)
            editMenuButtons.append(button)
        }

        refreshChips()
        refreshAutoSync()
        refreshFieldStyles()
        refreshSelection()
        refreshButtons()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    // MARK: - 内容

    func configure(config: SyncConfig, hasFullAccess: Bool, busy: Bool, status: String) {
        self.config = config
        self.hasFullAccess = hasFullAccess
        self.busy = busy
        fields[0].text = config.url
        fields[1].text = config.username
        fields[2].text = config.password
        fields[3].text = config.encryptionPassphrase
        // 每次配置刷新都回到隐藏态，避免状态与掩码不一致
        visibleSecretFields.removeAll()
        for (index, field) in fields.enumerated() {
            if index == Field.password.rawValue || index == Field.passphrase.rawValue {
                field.isSecureTextEntry = true
                visibilityButtons[index]?.setTitle("显示", for: .normal)
            }
        }
        selectedChips = [config.syncSettings, config.syncPhrases, config.syncClipboard, config.syncUserWords]
        statusLabel.text = status
        if config.normalizedURL.isEmpty {
            activeField = .url
        } else if config.username.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            activeField = .username
        } else if config.encryptionPassphrase.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            activeField = .passphrase
        } else {
            activeField = nil
        }
        for index in allSelected.indices { allSelected[index] = false }
        hideEditMenu()
        refreshChips()
        refreshAutoSync()
        refreshFieldStyles()
        refreshSelection()
        refreshButtons()
        setNeedsLayout()
    }

    func setStatus(_ text: String, busy: Bool) {
        statusLabel.text = text
        self.busy = busy
        refreshButtons()
    }

    func currentConfig() -> SyncConfig {
        var value = config
        value.url = fields[0].text ?? ""
        value.username = fields[1].text ?? ""
        value.password = fields[2].text ?? ""
        value.encryptionPassphrase = fields[3].text ?? ""
        value.syncSettings = selectedChips[0]
        value.syncPhrases = selectedChips[1]
        value.syncClipboard = selectedChips[2]
        value.syncUserWords = selectedChips[3]
        value.autoSync = config.autoSync
        return value
    }

    // MARK: - 输入转发（由控制器在按键时调用）

    func insertText(_ text: String) {
        guard let field = activeField else { return }
        let target = fields[field.rawValue]
        hideEditMenu()
        if allSelected[field.rawValue] {
            // 整段选中时直接覆盖
            target.text = text
            allSelected[field.rawValue] = false
        } else {
            target.text = (target.text ?? "") + text
        }
        refreshSelection()
    }

    func deleteBackward() {
        guard let field = activeField else { return }
        let target = fields[field.rawValue]
        hideEditMenu()
        if allSelected[field.rawValue] {
            target.text = ""
            allSelected[field.rawValue] = false
        } else {
            var value = target.text ?? ""
            if !value.isEmpty { value.removeLast() }
            target.text = value
        }
        refreshSelection()
    }

    /// 当前激活输入框的全文（无激活框时为空串）
    func activeFieldText() -> String {
        guard let field = activeField else { return "" }
        return fields[field.rawValue].text ?? ""
    }

    /// 全选当前输入框；内容为空时返回 false
    @discardableResult
    func selectAllText() -> Bool {
        guard let field = activeField else { return false }
        let text = fields[field.rawValue].text ?? ""
        guard !text.isEmpty else {
            allSelected[field.rawValue] = false
            refreshSelection()
            return false
        }
        allSelected[field.rawValue] = true
        hideEditMenu()
        refreshSelection()
        return true
    }

    /// 可复制的文本：当前激活输入框的全文（未选中也按整段复制，同步页没有局部选区）
    func copyText() -> String? {
        let text = activeFieldText()
        return text.isEmpty ? nil : text
    }

    /// 剪切当前输入框全文并清空；内容为空时返回 nil
    func cutText() -> String? {
        guard let field = activeField else { return nil }
        let target = fields[field.rawValue]
        let text = target.text ?? ""
        guard !text.isEmpty else { return nil }
        target.text = ""
        allSelected[field.rawValue] = false
        hideEditMenu()
        refreshSelection()
        return text
    }

    /// 粘贴文本：整段选中时覆盖整段，否则追加到末尾
    func pasteText(_ text: String) {
        guard let field = activeField else { return }
        let target = fields[field.rawValue]
        hideEditMenu()
        if allSelected[field.rawValue] {
            target.text = text
            allSelected[field.rawValue] = false
        } else {
            target.text = (target.text ?? "") + text
        }
        refreshSelection()
    }

    /// 回车键：依次跳到下一个输入框，密码框回车结束输入
    func commitField() {
        switch activeField {
        case .url?:
            selectField(.username)
        case .username?:
            selectField(.password)
        case .password?:
            selectField(.passphrase)
        case .passphrase?:
            activeField = nil
            for index in allSelected.indices { allSelected[index] = false }
            hideEditMenu()
            refreshFieldStyles()
            refreshSelection()
        case nil:
            selectField(.url)
        }
    }

    // MARK: - 交互

    private func selectField(_ field: Field) {
        activeField = field
        for index in allSelected.indices { allSelected[index] = false }
        hideEditMenu()
        refreshFieldStyles()
        refreshSelection()
    }

    @objc private func tapField(_ sender: UIButton) {
        guard let field = Field(rawValue: sender.tag) else { return }
        selectField(field)
    }

    /// 切换密码 / 加密口令的明文显示。field 本身不可交互，切换不会丢光标。
    @objc private func toggleFieldVisibility(_ sender: UIButton) {
        let index = sender.tag
        let nowVisible = !visibleSecretFields.contains(index)
        if nowVisible {
            visibleSecretFields.insert(index)
        } else {
            visibleSecretFields.remove(index)
        }
        fields[index].isSecureTextEntry = !nowVisible
        sender.setTitle(nowVisible ? "隐藏" : "显示", for: .normal)
    }

    @objc private func tapChip(_ sender: UIButton) {
        let index = sender.tag
        guard selectedChips.indices.contains(index) else { return }
        selectedChips[index].toggle()
        refreshChips()
    }

    @objc private func tapAutoSync() {
        guard !busy else { return }
        config.autoSync.toggle()
        refreshAutoSync()
    }

    @objc private func tapTest() {
        guard hasFullAccess, !busy else { return }
        delegate?.syncConfigView(self, didRequestTest: currentConfig())
    }

    @objc private func tapSync() {
        guard hasFullAccess, !busy else { return }
        delegate?.syncConfigView(self, didRequestSync: currentConfig())
    }

    @objc private func tapFinish() {
        guard !busy else { return }
        activeField = nil
        for index in allSelected.indices { allSelected[index] = false }
        hideEditMenu()
        refreshFieldStyles()
        refreshSelection()
        delegate?.syncConfigViewDidTapFinish(self, config: currentConfig())
    }

    // MARK: - 长按编辑菜单（粘贴 / 全选 / 复制 / 剪切）

    @objc private func longPressField(_ gesture: UILongPressGestureRecognizer) {
        guard gesture.state == .began,
              let button = gesture.view as? UIButton,
              let field = Field(rawValue: button.tag) else { return }
        selectField(field)
        editMenuField = field.rawValue
        setNeedsLayout()
        layoutIfNeeded()
    }

    @objc private func tapEditMenu(_ sender: UIButton) {
        let actions: [EditMenuAction] = [.paste, .selectAll, .copy, .cut]
        guard actions.indices.contains(sender.tag) else { return }
        let action = actions[sender.tag]
        hideEditMenu()
        onEditAction?(action)
    }

    private func hideEditMenu() {
        editMenuField = nil
        editMenu.isHidden = true
    }

    /// 刷新每个输入框的整段选中高亮
    private func refreshSelection() {
        for (index, view) in selectionViews.enumerated() {
            let selected = allSelected.indices.contains(index) && allSelected[index]
            view.isHidden = !selected
            guard selected, fields.indices.contains(index) else { continue }
            let field = fields[index]
            let font = field.font ?? .systemFont(ofSize: 13)
            let text = field.text ?? ""
            let measure: String
            if field.isSecureTextEntry {
                measure = String(repeating: "•", count: max(1, text.count))
            } else {
                measure = text
            }
            let textW = (measure as NSString).size(withAttributes: [.font: font]).width
            let width = min(max(8, field.frame.width), textW + 6)
            view.frame = CGRect(
                x: max(0, field.frame.minX - 2),
                y: 2,
                width: width,
                height: max(0, field.frame.height - 4)
            )
        }
    }

    /// 快捷菜单位于当前输入框下方（放不下时放到上方）
    private func layoutEditMenu() {
        guard let index = editMenuField, fieldRows.indices.contains(index) else {
            editMenu.isHidden = true
            return
        }
        let row = fieldRows[index]
        let inset = 8 + horizontalInset
        let contentW = max(0, bounds.width - inset * 2)
        let menuH: CGFloat = 32
        let count = max(1, editMenuButtons.count)
        let menuW = min(contentW, CGFloat(count) * 62)
        let belowY = row.frame.maxY + 4
        let y = (belowY + menuH <= bounds.height - 2) ? belowY : max(2, row.frame.minY - menuH - 4)
        let x = min(max(inset, row.frame.midX - menuW / 2), max(inset, bounds.width - inset - menuW))
        editMenu.frame = CGRect(x: x, y: y, width: menuW, height: menuH)
        let buttonW = menuW / CGFloat(count)
        for (i, button) in editMenuButtons.enumerated() {
            button.frame = CGRect(x: CGFloat(i) * buttonW, y: 0, width: buttonW, height: menuH)
        }
        editMenu.isHidden = false
        bringSubviewToFront(editMenu)
    }

    private func refreshChips() {
        for (index, button) in chipButtons.enumerated() where selectedChips.indices.contains(index) {
            let on = selectedChips[index]
            button.backgroundColor = on ? KeyboardTheme.panelAccentFill : KeyboardTheme.panelCard
            button.setTitleColor(on ? KeyboardTheme.pinnedText : KeyboardTheme.keyText, for: .normal)
            button.layer.borderWidth = on ? 1 : 0
            button.layer.borderColor = on
                ? KeyboardTheme.panelAccentBorder.resolvedColor(with: traitCollection).cgColor
                : nil
            button.accessibilityLabel = Self.chipTitles[index]
            button.accessibilityValue = on ? "已勾选" : "未勾选"
            button.accessibilityTraits = on ? [.button, .selected] : [.button]
        }
    }

    private func refreshAutoSync() {
        let on = config.autoSync
        autoSyncButton.setTitle("自动同步：\(on ? "开" : "关")", for: .normal)
        autoSyncButton.backgroundColor = on ? KeyboardTheme.panelAccentFill : KeyboardTheme.panelCard
        autoSyncButton.setTitleColor(on ? KeyboardTheme.pinnedText : KeyboardTheme.keyText, for: .normal)
        autoSyncButton.layer.borderWidth = on ? 1 : 0
        autoSyncButton.layer.borderColor = on
            ? KeyboardTheme.panelAccentBorder.resolvedColor(with: traitCollection).cgColor
            : nil
        autoSyncButton.accessibilityLabel = "自动同步"
        autoSyncButton.accessibilityValue = on ? "已开启" : "已关闭"
        autoSyncButton.accessibilityTraits = on ? [.button, .selected] : [.button]
    }

    private func refreshFieldStyles() {
        for (index, row) in fieldRows.enumerated() {
            guard let field = Field(rawValue: index) else { continue }
            let active = activeField == field
            row.backgroundColor = active ? KeyboardTheme.panelCardActive : KeyboardTheme.panelCard
            row.layer.borderWidth = active ? 1.2 : 0
            row.layer.borderColor = active
                ? KeyboardTheme.accent.resolvedColor(with: traitCollection).cgColor
                : nil
            fieldLabels[index].textColor = active ? KeyboardTheme.accent : KeyboardTheme.secondaryText
        }
    }

    private func refreshButtons() {
        let enabled = hasFullAccess && !busy
        testButton.isEnabled = enabled
        syncButton.isEnabled = enabled
        finishButton.isEnabled = !busy
        testButton.alpha = enabled ? 1 : 0.45
        syncButton.alpha = enabled ? 1 : 0.45
        syncButton.setTitle(busy ? "同步中" : "同步", for: .normal)
    }

    // MARK: - 布局

    override func layoutSubviews() {
        super.layoutSubviews()
        let compact = bounds.height < 210
        let inset = 8 + horizontalInset
        let width = bounds.width
        let headerH: CGFloat = compact ? 26 : 30

        titleLabel.frame = CGRect(x: inset + 4, y: 0, width: 76, height: headerH)
        let finishW: CGFloat = 40
        let syncW: CGFloat = 54
        let testW: CGFloat = 64
        let gap: CGFloat = 5
        finishButton.frame = CGRect(x: width - inset - finishW, y: 2, width: finishW, height: headerH - 4)
        syncButton.frame = CGRect(x: finishButton.frame.minX - gap - syncW, y: 2, width: syncW, height: headerH - 4)
        testButton.frame = CGRect(x: syncButton.frame.minX - gap - testW, y: 2, width: testW, height: headerH - 4)

        let rowH: CGFloat = compact ? 24 : 28
        let rowGap: CGFloat = compact ? 2 : 4
        var y = headerH + (compact ? 2 : 4)
        let labelW: CGFloat = 38
        let contentW = max(0, width - inset * 2)
        let visibilityW: CGFloat = 36
        for index in 0..<fieldRows.count {
            let row = fieldRows[index]
            row.frame = CGRect(x: inset, y: y, width: contentW, height: rowH)
            fieldLabels[index].frame = CGRect(x: 4, y: 0, width: labelW, height: rowH)
            let hasVisibility = visibilityButtons[index] != nil
            let fieldW = max(0, contentW - labelW - 14 - (hasVisibility ? visibilityW : 0))
            fields[index].frame = CGRect(x: 6 + labelW, y: 0, width: fieldW, height: rowH)
            // 透明点击层不盖住右侧的「显示 / 隐藏」按钮
            fieldButtons[index].frame = CGRect(x: 0, y: 0, width: contentW - (hasVisibility ? visibilityW : 0), height: rowH)
            if let vis = visibilityButtons[index] {
                vis.frame = CGRect(x: contentW - visibilityW, y: 0, width: visibilityW, height: rowH)
            }
            y += rowH + rowGap
        }
        refreshSelection()

        let chipGap: CGFloat = 6
        let chipW = max(0, (contentW - chipGap * 3) / 4)
        let chipH: CGFloat = compact ? 22 : 26
        y += compact ? 1 : 2
        for index in 0..<chipButtons.count {
            chipButtons[index].frame = CGRect(x: inset + CGFloat(index) * (chipW + chipGap), y: y, width: chipW, height: chipH)
        }
        y += chipH + (compact ? 2 : 3)
        let autoH: CGFloat = compact ? 22 : 24
        let autoW: CGFloat = 96
        autoSyncButton.frame = CGRect(x: inset, y: y, width: autoW, height: autoH)
        let statusX = inset + autoW + 6
        statusLabel.frame = CGRect(
            x: statusX, y: y, width: max(0, width - statusX - inset), height: autoH)
        layoutEditMenu()
    }
}
