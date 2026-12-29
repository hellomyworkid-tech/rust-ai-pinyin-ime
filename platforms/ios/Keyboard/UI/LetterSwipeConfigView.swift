import UIKit

/// 字母键上下滑设置面板。
///
/// 进入设置模式后盖在候选栏 + 键区上方：顶部一行显示当前编辑的字母，以及「上滑 / 下滑」两个下拉
/// 和右侧「保存」按钮；点某个下拉就在下方展开一个可滚动的动作列表（数字/符号字符 + 功能动作），
/// 选好后点「保存」回写 `IMESettings.letterSwipeMap`，由控制器落盘并重建键位。
///
/// 纯 UIKit 轻量视图，不加载任何模型，键盘内存占用可忽略。
protocol LetterSwipeConfigDelegate: AnyObject {
    /// 当前高亮的字母变了（用户在键盘上点了某个字母键）
    func letterSwipeConfigDidChangeLetter(_ letter: String)
    /// 点「保存」：把整张映射表交给控制器落盘
    func letterSwipeConfig(_ view: LetterSwipeConfigView, didApply map: [String: IMESettings.LetterSwipe])
    /// 点「完成」：退出设置模式
    func letterSwipeConfigDidFinish(_ view: LetterSwipeConfigView)
}

extension LetterSwipeConfigDelegate {
    func letterSwipeConfigDidChangeLetter(_ letter: String) {}
}

final class LetterSwipeConfigView: UIView {

    /// 一个可选项：字符（数字/符号/字母）或功能动作
    enum Option: Equatable {
        case reset          // 恢复出厂（清掉这个方向的自定义绑定）
        case character(String)
        case action(IMESettings.SwipeAction)
        case custom         // 打开输入框，让用户自己填任意字符 / 文本

        /// nil 表示恢复出厂（删除该方向绑定）
        var swipeAction: IMESettings.LetterSwipeAction? {
            switch self {
            case .reset, .custom: return nil
            case .character(let s): return .character(s)
            case .action(let a): return .action(a)
            }
        }

        var title: String {
            switch self {
            case .reset: return "默认"
            case .character(let s): return s
            case .action(let a): return a.title
            case .custom: return "自定义字符…"
            }
        }
    }

    /// 出厂字母上滑字符表（和配置面板里「默认」对照用；真正渲染由 KeyboardLayout 负责）
    static let defaultUpCharacters: [String] = [
        "1", "2", "3", "4", "5", "6", "7", "8", "9", "0",
        "`", "/", ":", ";", "(", ")", "~", "“", "”",
        "@", ".", "#", "\\", "?", "!", "...",
    ]

    /// 可滚动的动作选项：数字 + 常用标点 + 功能动作（排除「无」「数字与符号」这类没有落点的）
    private static let options: [Option] = {
        var result: [Option] = [.reset]
        result.append(contentsOf: defaultUpCharacters.map { .character($0) })
        result.append(contentsOf: IMESettings.SwipeAction.fanOptions.map { .action($0) })
        result.append(.action(.backspace))
        result.append(.action(.newline))
        // 自定义字符放最后：选中后顶部候选栏变成输入框，用户用当前键盘输入任意符号 / 文本
        result.append(.custom)
        return result
    }()

    weak var delegate: LetterSwipeConfigDelegate?

    private let hintLabel = UILabel()
    private let upButton = UIButton(type: .system)
    private let downButton = UIButton(type: .system)
    private let saveButton = UIButton(type: .system)
    private let finishButton = UIButton(type: .system)
    private let headerRow = UIView()
    private let headerBackground = UIView()
    private let listContainer = UIView()
    private let tableView = UITableView(frame: .zero, style: .plain)
    private let dimView = UIView()
    /// 自定义字符输入条：占用顶部候选栏那一行，不额外增加键盘高度
    private let customBar = UIView()
    private let customInputField = UITextField()
    private let customCancelButton = UIButton(type: .system)
    private let customConfirmButton = UIButton(type: .system)
    private var customInputDirection: Direction? = nil

    /// 当前编辑的字母（小写）
    private var letter = "q"
    /// 正在编辑的工作副本；只有点「保存」才回写控制器
    private var workingMap: [String: IMESettings.LetterSwipe] = [:]
    /// 当前展开的是哪个方向（nil = 列表收起）
    private var editingDirection: Direction? = nil

    enum Direction { case up, down }

    /// 控制器据此把按键输入转给自定义输入框，而不是给中文字典
    var isCustomInputActive: Bool { customInputDirection != nil }

    private static let headerHeight: CGFloat = 46
    private static let rowHeight: CGFloat = 40

    override init(frame: CGRect) {
        super.init(frame: frame)
        // 面板本身透明且触摸穿透，底下的主键盘字母键照样可点（点字母 = 选中要配置的键）
        backgroundColor = .clear
        isOpaque = false

        dimView.backgroundColor = UIColor.black.withAlphaComponent(0.28)
        dimView.isHidden = true
        let dimTap = UITapGestureRecognizer(target: self, action: #selector(closeList))
        dimView.addGestureRecognizer(dimTap)
        addSubview(dimView)

        headerBackground.backgroundColor = KeyboardTheme.keyboardBackdrop
        headerBackground.layer.cornerRadius = 8
        headerBackground.layer.cornerCurve = .continuous
        headerRow.addSubview(headerBackground)

        hintLabel.font = .systemFont(ofSize: 13, weight: .medium)
        hintLabel.textColor = KeyboardTheme.secondaryText
        hintLabel.text = "点字母键配置滑动"
        headerRow.addSubview(hintLabel)

        for (button, title) in [(upButton, "上滑"), (downButton, "下滑")] {
            button.setTitle(title, for: .normal)
            button.titleLabel?.font = .systemFont(ofSize: 13, weight: .medium)
            button.tintColor = KeyboardTheme.accent
            button.backgroundColor = KeyboardTheme.panelCard
            button.layer.cornerRadius = 7
            button.layer.cornerCurve = .continuous
            button.contentEdgeInsets = UIEdgeInsets(top: 0, left: 8, bottom: 0, right: 8)
        }
        upButton.addTarget(self, action: #selector(tapUp), for: .touchUpInside)
        downButton.addTarget(self, action: #selector(tapDown), for: .touchUpInside)
        headerRow.addSubview(upButton)
        headerRow.addSubview(downButton)

        saveButton.setTitle("保存", for: .normal)
        saveButton.titleLabel?.font = .systemFont(ofSize: 13, weight: .semibold)
        saveButton.backgroundColor = KeyboardTheme.accent
        saveButton.tintColor = KeyboardTheme.accentText
        saveButton.layer.cornerRadius = 7
        saveButton.layer.cornerCurve = .continuous
        saveButton.contentEdgeInsets = UIEdgeInsets(top: 0, left: 12, bottom: 0, right: 12)
        saveButton.addTarget(self, action: #selector(tapSave), for: .touchUpInside)
        headerRow.addSubview(saveButton)

        finishButton.setTitle("完成", for: .normal)
        finishButton.titleLabel?.font = .systemFont(ofSize: 12, weight: .medium)
        finishButton.tintColor = KeyboardTheme.secondaryText
        finishButton.addTarget(self, action: #selector(tapFinish), for: .touchUpInside)
        headerRow.addSubview(finishButton)

        customBar.isHidden = true
        customBar.backgroundColor = KeyboardTheme.panelCardActive
        customBar.layer.cornerRadius = 7
        customBar.layer.cornerCurve = .continuous
        customInputField.borderStyle = .roundedRect
        customInputField.placeholder = "输入自定义字符 / 文本"
        customInputField.font = .systemFont(ofSize: 13)
        customInputField.textColor = KeyboardTheme.keyText
        customInputField.backgroundColor = KeyboardTheme.panelCard
        customInputField.returnKeyType = .done
        customInputField.autocorrectionType = .no
        customInputField.autocapitalizationType = .none
        customInputField.delegate = self
        customCancelButton.setTitle("取消", for: .normal)
        customCancelButton.titleLabel?.font = .systemFont(ofSize: 12, weight: .medium)
        customCancelButton.tintColor = KeyboardTheme.secondaryText
        customCancelButton.addTarget(self, action: #selector(cancelCustomInput), for: .touchUpInside)
        customConfirmButton.setTitle("确定", for: .normal)
        customConfirmButton.titleLabel?.font = .systemFont(ofSize: 12, weight: .semibold)
        customConfirmButton.tintColor = KeyboardTheme.accent
        customConfirmButton.addTarget(self, action: #selector(commitCustomInput), for: .touchUpInside)
        customBar.addSubview(customInputField)
        customBar.addSubview(customCancelButton)
        customBar.addSubview(customConfirmButton)
        headerRow.addSubview(customBar)

        addSubview(headerRow)

        // 用不透明卡片色：之前 panelCard 在浅色主题下只有 0.56 alpha，
        // 叠在半透明键区上后选项文字像被蒙了一层，用户反馈「太透明」。
        listContainer.backgroundColor = KeyboardTheme.panelCardActive
        listContainer.layer.cornerRadius = 10
        listContainer.layer.cornerCurve = .continuous
        listContainer.isHidden = true
        listContainer.clipsToBounds = true
        tableView.dataSource = self
        tableView.delegate = self
        tableView.rowHeight = Self.rowHeight
        tableView.register(UITableViewCell.self, forCellReuseIdentifier: "option")
        tableView.backgroundColor = .clear
        tableView.separatorColor = KeyboardTheme.separator
        listContainer.addSubview(tableView)
        addSubview(listContainer)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    /// 进入设置模式时用当前配置初始化工作副本
    func configure(map: [String: IMESettings.LetterSwipe], letter: String) {
        if isCustomInputActive { endCustomInput(commit: false) }
        workingMap = map
        self.letter = letter.lowercased()
        closeList()
        refreshHeader()
    }

    /// 用户在键盘上点了字母：切换当前编辑对象
    func selectLetter(_ letter: String) {
        if isCustomInputActive { endCustomInput(commit: false) }
        self.letter = letter.lowercased()
        closeList()
        refreshHeader()
        delegate?.letterSwipeConfigDidChangeLetter(self.letter)
    }

    private func refreshHeader() {
        let entry = workingMap[letter]
        hintLabel.text = "当前: \(letter.uppercased())"
        let upTitle = entry?.up?.title ?? Self.defaultUpTitle(for: letter)
        let downTitle = entry?.down?.title ?? "无"
        upButton.setTitle("上滑: \(upTitle)", for: .normal)
        downButton.setTitle("下滑: \(downTitle)", for: .normal)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let inset: CGFloat = 8
        let h = Self.headerHeight
        headerRow.frame = CGRect(x: inset, y: 4, width: bounds.width - inset * 2, height: h)
        headerBackground.frame = headerRow.bounds

        let finishW: CGFloat = 44
        let saveW: CGFloat = 56
        let btnW: CGFloat = 92
        let gap: CGFloat = 6
        let right = headerRow.bounds.width
        finishButton.frame = CGRect(x: right - finishW, y: 0, width: finishW, height: h)
        saveButton.frame = CGRect(x: finishButton.frame.minX - gap - saveW, y: 6, width: saveW, height: h - 12)
        downButton.frame = CGRect(x: saveButton.frame.minX - gap - btnW, y: 6, width: btnW, height: h - 12)
        upButton.frame = CGRect(x: downButton.frame.minX - gap - btnW, y: 6, width: btnW, height: h - 12)
        let hintMaxX = upButton.frame.minX - gap
        hintLabel.frame = CGRect(x: 4, y: 0, width: max(0, hintMaxX - 4), height: h)

        let customW = max(0, saveButton.frame.minX - 8)
        customBar.frame = CGRect(x: 4, y: 6, width: customW, height: h - 12)
        let confirmW: CGFloat = 44
        let cancelW: CGFloat = 44
        let customGap: CGFloat = 4
        customConfirmButton.frame = CGRect(x: customW - confirmW, y: 0, width: confirmW, height: customBar.bounds.height)
        customCancelButton.frame = CGRect(x: customConfirmButton.frame.minX - customGap - cancelW,
                                          y: 0, width: cancelW, height: customBar.bounds.height)
        customInputField.frame = CGRect(x: 4, y: 0,
                                        width: max(0, customCancelButton.frame.minX - 8),
                                        height: customBar.bounds.height)

        dimView.frame = CGRect(x: 0, y: headerRow.frame.maxY, width: bounds.width,
                               height: max(0, bounds.height - headerRow.frame.maxY))
        // 列表从下拉按钮下方展开，最多占面板剩下高度减去边距
        let listTop = headerRow.frame.maxY + 2
        let listH = min(CGFloat(Self.options.count) * Self.rowHeight + 12,
                        max(0, bounds.height - listTop - 10))
        // 下拉列表不再铺满键区：上滑面板左边缘对齐「上滑」按钮，右边缘对齐「下滑」按钮。
        // 两个方向共用同一块列表，避免展开时左右跳。
        let listLeft = upButton.frame.minX
        let listRight = downButton.frame.maxX
        let listW = max(0, listRight - listLeft)
        listContainer.frame = CGRect(x: listLeft, y: listTop, width: listW, height: listH)
        tableView.frame = listContainer.bounds
    }

    /// 触摸穿透：面板整体透明，只有落在 header 按钮、展开的列表或遮罩上才由面板处理；
    /// 其余区域（键区）交回下面的主键盘，用户才能点字母键选中要配置的键。
    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
        guard !isHidden, alpha > 0 else { return nil }
        // 顺序至关重要：列表必须排在遮罩前面。遮罩覆盖整块键区（含列表所在区域），
        // 若先命中遮罩，列表上的触摸全被它吃掉——表现为「列表看得到但滚不动、点不选」。
        let interactive: [UIView]
        if isCustomInputActive {
            interactive = [customBar, finishButton]
        } else if editingDirection == nil {
            interactive = [upButton, downButton, saveButton, finishButton]
        } else {
            interactive = [listContainer, upButton, downButton, saveButton, finishButton, dimView]
        }
        for view in interactive {
            let local = convert(point, to: view)
            if view.bounds.contains(local), let hit = view.hitTest(local, with: event) {
                return hit
            }
        }
        return nil
    }

    // MARK: - 交互

    @objc private func tapUp() { toggleList(.up) }
    @objc private func tapDown() { toggleList(.down) }

    private func toggleList(_ direction: Direction) {
        if editingDirection == direction {
            closeList()
            return
        }
        editingDirection = direction
        listContainer.isHidden = false
        dimView.isHidden = false
        tableView.reloadData()
        let current = direction == .up ? workingMap[letter]?.up : workingMap[letter]?.down
        if let idx = Self.options.firstIndex(where: { $0.swipeAction == current }) {
            tableView.scrollToRow(at: IndexPath(row: idx, section: 0), at: .middle, animated: false)
        }
    }

    @objc private func closeList() {
        editingDirection = nil
        listContainer.isHidden = true
        dimView.isHidden = true
    }

    @objc private func tapSave() {
        closeList()
        delegate?.letterSwipeConfig(self, didApply: workingMap)
    }

    @objc private func tapFinish() {
        if isCustomInputActive { endCustomInput(commit: false) }
        closeList()
        delegate?.letterSwipeConfigDidFinish(self)
    }

    private func setOption(_ option: Option) {
        guard let direction = editingDirection else { return }
        if case .custom = option {
            beginCustomInput(direction)
            return
        }
        apply(option, to: direction)
    }

    private func apply(_ option: Option, to direction: Direction) {
        var entry = workingMap[letter] ?? IMESettings.LetterSwipe()
        switch direction {
        case .up: entry.up = option.swipeAction
        case .down: entry.down = option.swipeAction
        }
        if entry.up == nil && entry.down == nil {
            workingMap.removeValue(forKey: letter)
        } else {
            workingMap[letter] = entry
        }
        closeList()
        endCustomInputVisuals()
        refreshHeader()
    }

    // MARK: - 自定义字符输入

    private func beginCustomInput(_ direction: Direction) {
        editingDirection = nil
        listContainer.isHidden = true
        dimView.isHidden = true
        customInputDirection = direction
        customBar.isHidden = false
        hintLabel.isHidden = true
        upButton.isHidden = true
        downButton.isHidden = true
        saveButton.isHidden = true
        customInputField.text = ""
        customInputField.becomeFirstResponder()
    }

    @objc private func cancelCustomInput() {
        endCustomInput(commit: false)
    }

    /// 控制器在自定义输入期间转发回车键时调用：提交输入框内容
    @objc func commitCustomInput() {
        endCustomInput(commit: true)
    }

    /// 由控制器在自定义输入期间转发按键：字母 / 符号 / 原样字符
    func insertCustomText(_ text: String) {
        guard isCustomInputActive else { return }
        customInputField.insertText(text)
    }

    func deleteCustomBackward() {
        guard isCustomInputActive else { return }
        customInputField.deleteBackward()
    }

    private func endCustomInput(commit: Bool) {
        guard let direction = customInputDirection else { return }
        let text = customInputField.text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        customInputDirection = nil
        endCustomInputVisuals()
        customInputField.resignFirstResponder()
        if commit, !text.isEmpty {
            apply(.character(text), to: direction)
        } else {
            refreshHeader()
        }
    }

    private func endCustomInputVisuals() {
        customInputDirection = nil
        customBar.isHidden = true
        hintLabel.isHidden = false
        upButton.isHidden = false
        downButton.isHidden = false
        saveButton.isHidden = false
    }
}

// MARK: - UITextFieldDelegate

extension LetterSwipeConfigView: UITextFieldDelegate {
    func textFieldShouldReturn(_ textField: UITextField) -> Bool {
        endCustomInput(commit: true)
        return true
    }
}

// MARK: - UITableViewDataSource / Delegate

extension LetterSwipeConfigView: UITableViewDataSource, UITableViewDelegate {
    func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int {
        Self.options.count
    }

    func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let cell = tableView.dequeueReusableCell(withIdentifier: "option", for: indexPath)
        let option = Self.options[indexPath.row]
        cell.textLabel?.text = option.title
        cell.textLabel?.font = .systemFont(ofSize: 14)
        cell.textLabel?.textColor = KeyboardTheme.keyText
        cell.backgroundColor = .clear
        let selected: Bool
        if case .custom = option {
            selected = false
        } else if let direction = editingDirection {
            let current = direction == .up ? workingMap[letter]?.up : workingMap[letter]?.down
            selected = current == option.swipeAction
        } else {
            selected = false
        }
        cell.accessoryType = selected ? .checkmark : .none
        cell.tintColor = KeyboardTheme.accent
        return cell
    }

    func tableView(_ tableView: UITableView, didSelectRowAt indexPath: IndexPath) {
        tableView.deselectRow(at: indexPath, animated: false)
        setOption(Self.options[indexPath.row])
    }

    /// 出厂上滑默认字符（用于下拉按钮上显示「上滑: 1」这类当前生效值）
    private static func defaultUpTitle(for letter: String) -> String {
        let letters = "qwertyuiopasdfghjklzxcvbnm"
        guard let ch = letter.lowercased().first, let idx = letters.firstIndex(of: ch) else { return "无" }
        let chars: [String] = ["1","2","3","4","5","6","7","8","9","0",
                               "`","/",":",";","(",")","~","“","”",
                               "@",".","#","\\","?","!","..."]
        let pos = letters.distance(from: letters.startIndex, to: idx)
        return pos < chars.count ? chars[pos] : "无"
    }
}
