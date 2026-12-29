import UIKit

/// 键盘里手动添加个人词条时，长在工具栏**上方**的录入栏（编码 + 词 + 大小写档位）。
///
/// 和 `PhraseEditorBar` 同一套思路：不压按键区，`KeyboardRootView` 把键盘整体加高，
/// 下面的字母键照旧用来输入 —— 键盘扩展里没法给 `UITextField` 配系统键盘，只能复用自己这盘键。
///
/// 两行内容：
/// - 第一行「编码」：纯 ASCII 原样输入（控制器把 `input.insertsRawText` 置为 true），
///   英文词填字母（如 `github`），中文词填全拼（如 `shurufa`）；
/// - 第二行「词」+ 大小写档位：词栏走正常输入法（中文选候选、英文选原样候选）；
///   `aa` / `Aa` / `AA` 一键整词转换，词是英文时还能点单个字母切换它自己的大小写
///   （`GitHub` 这种驼峰词段控件做不出来，逐字点一下就能得到）。
///
/// 第三行是一句操作提示；保存校验不过时换成红色原因（如「全小写英文直接输入即可，无需添加」）。
final class UserWordEditorBar: UIView {
    enum Field: Equatable {
        case code
        case word
    }

    struct State: Equatable {
        var code = ""
        var word = ""
        var field: Field = .code
        /// 段控件当前选中的档位；nil 表示逐字改过大小写（自定义，无档位选中）
        var caseMode: UserWordDraft.CaseMode?
        /// 校验/保存失败时的一句提示；nil 时显示常规操作提示
        var message: String?
        var landscape = false
    }

    var onCancel: (() -> Void)?
    var onSave: (() -> Void)?
    var onSelectField: ((Field) -> Void)?
    var onSelectCaseMode: ((UserWordDraft.CaseMode) -> Void)?
    var onToggleLetterCase: ((Int) -> Void)?
    /// 任何点按都给一次触感（面板不知道按键音开没开，交给控制器）
    var onTouchDown: (() -> Void)?

    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    private let cancelButton = UIButton(type: .system)
    private let saveButton = UIButton(type: .system)
    private let codeRow = CodeFieldRow()
    private let wordRow = WordFieldRow()
    private let caseControl = CaseModeControl()
    private let hintLabel = UILabel()
    /// 和工具栏之间的分隔线
    private let bottomLine = UIView()

    private var state = State()

    /// 竖屏 78（两行各 26 + 一行提示 17）、横屏 68（22 + 22 + 15）：
    /// 比常用语编辑栏（61/53）高一行，多出来的是大小写档位与提示。
    static func height(landscape: Bool) -> CGFloat { landscape ? 68 : 78 }

    override init(frame: CGRect) {
        super.init(frame: frame)
        // 和根视图一样透明：键盘整体浮在系统模糊背景上，这里铺一块实色会多出一条割裂的色带
        backgroundColor = .clear

        bottomLine.backgroundColor = KeyboardTheme.separator
        addSubview(bottomLine)

        cancelButton.setTitle("取消", for: .normal)
        cancelButton.titleLabel?.font = .systemFont(ofSize: 14)
        cancelButton.tintColor = KeyboardTheme.secondaryText
        cancelButton.accessibilityLabel = "取消添加词条"
        cancelButton.addAction(UIAction { [weak self] _ in
            guard let self else { return }
            self.onTouchDown?()
            self.onCancel?()
        }, for: .touchUpInside)
        addSubview(cancelButton)

        saveButton.setTitle("保存", for: .normal)
        saveButton.titleLabel?.font = .systemFont(ofSize: 14, weight: .semibold)
        saveButton.tintColor = KeyboardTheme.pinnedText
        saveButton.accessibilityLabel = "保存词条"
        saveButton.addAction(UIAction { [weak self] _ in
            guard let self else { return }
            self.onTouchDown?()
            self.onSave?()
        }, for: .touchUpInside)
        addSubview(saveButton)

        codeRow.onSelect = { [weak self] in
            guard let self else { return }
            self.onTouchDown?()
            self.onSelectField?(.code)
        }
        addSubview(codeRow)

        wordRow.onSelect = { [weak self] in
            guard let self else { return }
            self.onTouchDown?()
            self.onSelectField?(.word)
        }
        wordRow.onLetterTap = { [weak self] index in
            guard let self else { return }
            self.onTouchDown?()
            self.onToggleLetterCase?(index)
        }
        addSubview(wordRow)

        caseControl.onSelect = { [weak self] mode in
            guard let self else { return }
            self.onTouchDown?()
            self.onSelectCaseMode?(mode)
        }
        addSubview(caseControl)

        hintLabel.font = .systemFont(ofSize: 11)
        hintLabel.textColor = KeyboardTheme.secondaryText
        hintLabel.numberOfLines = 1
        hintLabel.lineBreakMode = .byTruncatingTail
        hintLabel.adjustsFontSizeToFitWidth = true
        hintLabel.minimumScaleFactor = 0.8
        addSubview(hintLabel)

        // 不调 apply：默认 state 与默认 state 相等会直接返回，两个框会停在「没配过」的样子
        refresh()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func apply(_ newState: State) {
        guard newState != state else { return }
        state = newState
        refresh()
    }

    private func refresh() {
        let landscape = state.landscape
        let showsCase = UserWordDraft.showsCaseControl(for: state.word)
        codeRow.configure(text: state.code, isActive: state.field == .code, landscape: landscape)
        wordRow.configure(word: state.word, isActive: state.field == .word, landscape: landscape)
        caseControl.isHidden = !showsCase
        caseControl.apply(selected: state.caseMode, landscape: landscape)
        hintLabel.text = hintText(showsCase: showsCase)
        if let message = state.message, !message.isEmpty {
            hintLabel.textColor = .systemRed
        } else {
            hintLabel.textColor = KeyboardTheme.secondaryText
        }
        setNeedsLayout()
    }

    private func hintText(showsCase: Bool) -> String {
        if let message = state.message, !message.isEmpty { return message }
        if state.field == .word, showsCase, UserWordDraft.hasToggleableLetter(state.word) {
            return "点字母可单独切换它的大小写"
        }
        if !showsCase {
            return "中文词条：编码填全拼（如 shurufa）"
        }
        if state.field == .code {
            return "英文词编码填字母（如 github），中文词填全拼"
        }
        return "用下方键盘输入词条，点上面的框可切换编码 / 词"
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let landscape = state.landscape
        let side = horizontalInset + 6
        let buttonWidth: CGFloat = 52
        cancelButton.frame = CGRect(x: side, y: 0, width: buttonWidth, height: bounds.height)
        saveButton.frame = CGRect(
            x: bounds.maxX - side - buttonWidth, y: 0, width: buttonWidth, height: bounds.height)
        let rowX = cancelButton.frame.maxX + 6
        let rowWidth = max(0, saveButton.frame.minX - 6 - rowX)

        let topPad: CGFloat = landscape ? 3 : 4
        let rowHeight: CGFloat = landscape ? 22 : 26
        let gap: CGFloat = 2
        let hintHeight: CGFloat = landscape ? 15 : 17

        codeRow.frame = CGRect(x: rowX, y: topPad, width: rowWidth, height: rowHeight)
        let wordY = codeRow.frame.maxY + gap
        let caseWidth: CGFloat = landscape ? 86 : 96
        let showsCase = !caseControl.isHidden
        let wordWidth = max(0, rowWidth - (showsCase ? caseWidth + 6 : 0))
        wordRow.frame = CGRect(x: rowX, y: wordY, width: wordWidth, height: rowHeight)
        caseControl.frame = CGRect(
            x: rowX + wordWidth + 6, y: wordY, width: caseWidth, height: rowHeight)
        hintLabel.frame = CGRect(
            x: rowX + 2, y: wordRow.frame.maxY + gap, width: max(0, rowWidth - 2), height: hintHeight)

        let hairline = 1 / max(1, traitCollection.displayScale)
        bottomLine.frame = CGRect(x: 0, y: bounds.height - hairline, width: bounds.width, height: hairline)
    }
}

// MARK: - 编码行

/// 第一行「编码」：左侧一个小标签 + 右侧值，点整行切到编码栏。
private final class CodeFieldRow: UIControl {
    private let prefixLabel = UILabel()
    private let valueLabel = UILabel()
    private var isActiveRow = false

    var onSelect: (() -> Void)?

    override init(frame: CGRect) {
        super.init(frame: frame)
        layer.cornerRadius = 6
        layer.cornerCurve = .continuous

        prefixLabel.text = "编码"
        prefixLabel.font = .systemFont(ofSize: 11, weight: .medium)
        prefixLabel.textColor = KeyboardTheme.secondaryText
        addSubview(prefixLabel)

        valueLabel.numberOfLines = 1
        valueLabel.lineBreakMode = .byTruncatingTail
        addSubview(valueLabel)

        addTarget(self, action: #selector(handleTap), for: .touchUpInside)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    @objc private func handleTap() { onSelect?() }

    override var isHighlighted: Bool {
        didSet { updateColors() }
    }

    func configure(text: String, isActive: Bool, landscape: Bool) {
        isActiveRow = isActive
        let empty = text.isEmpty
        valueLabel.text = empty ? "输入编码" : text
        valueLabel.font = .systemFont(ofSize: landscape ? 12.5 : 13.5, weight: empty ? .regular : .medium)
        isAccessibilityElement = true
        accessibilityLabel = "编码"
        accessibilityValue = empty ? "空" : text
        accessibilityTraits = isActive ? [.button, .selected] : [.button]
        updateColors()
        setNeedsLayout()
    }

    private func updateColors() {
        if isHighlighted {
            backgroundColor = KeyboardTheme.panelCardPressed
        } else {
            backgroundColor = isActiveRow ? KeyboardTheme.panelCardActive : KeyboardTheme.panelCard
        }
        valueLabel.textColor = isActiveRow ? KeyboardTheme.keyText : KeyboardTheme.secondaryText
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        prefixLabel.frame = CGRect(x: 8, y: 0, width: 28, height: bounds.height)
        valueLabel.frame = CGRect(
            x: prefixLabel.frame.maxX + 2, y: 0,
            width: max(0, bounds.width - prefixLabel.frame.maxX - 2 - 8), height: bounds.height)
    }
}

// MARK: - 词行

/// 第二行「词」：英文词渲染成一个个可点的小字母（点一下切它的大小写），中文词就是一段文字。
///
/// 行没被选中时点字母只是切到词栏（不误改大小写）；选中后再点字母才切换。
/// 文字比框宽时靠右裁切 —— 打字是从末尾往前长的，把正在写的那一头留在可见范围里。
private final class WordFieldRow: UIControl {
    private let prefixLabel = UILabel()
    private let placeholderLabel = UILabel()
    private var letterButtons: [UIButton] = []
    private var letterWidths: [CGFloat] = []

    private var isActiveRow = false
    private var landscape = false
    private var word = ""

    var onSelect: (() -> Void)?
    var onLetterTap: ((Int) -> Void)?

    override init(frame: CGRect) {
        super.init(frame: frame)
        layer.cornerRadius = 6
        layer.cornerCurve = .continuous
        clipsToBounds = true

        prefixLabel.text = "词"
        prefixLabel.font = .systemFont(ofSize: 11, weight: .medium)
        prefixLabel.textColor = KeyboardTheme.secondaryText
        addSubview(prefixLabel)

        placeholderLabel.numberOfLines = 1
        placeholderLabel.lineBreakMode = .byTruncatingTail
        addSubview(placeholderLabel)

        addTarget(self, action: #selector(handleTap), for: .touchUpInside)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    @objc private func handleTap() { onSelect?() }

    override var isHighlighted: Bool {
        didSet { updateColors() }
    }

    private var font: UIFont {
        .systemFont(ofSize: landscape ? 12.5 : 13.5, weight: .medium)
    }

    func configure(word: String, isActive: Bool, landscape: Bool) {
        let needsRebuild = self.word != word || self.landscape != landscape
        self.word = word
        self.landscape = landscape
        isActiveRow = isActive
        if needsRebuild { rebuildLetters() }

        let empty = word.isEmpty
        placeholderLabel.isHidden = !empty
        placeholderLabel.text = "输入词条"
        placeholderLabel.font = .systemFont(ofSize: landscape ? 12.5 : 13.5)
        placeholderLabel.textColor = KeyboardTheme.secondaryText
        placeholderLabel.isAccessibilityElement = false
        isAccessibilityElement = true
        accessibilityLabel = "词"
        accessibilityValue = empty ? "空" : word
        accessibilityHint = empty ? "用下方键盘输入词条" : "点按切换到词条栏"
        accessibilityTraits = isActive ? [.button, .selected] : [.button]
        updateColors()
        setNeedsLayout()
    }

    private func rebuildLetters() {
        for button in letterButtons { button.removeFromSuperview() }
        letterButtons = []
        letterWidths = []
        let attrs: [NSAttributedString.Key: Any] = [.font: font]
        for (index, ch) in word.enumerated() {
            let button = UIButton(type: .custom)
            let title = String(ch)
            button.setTitle(title, for: .normal)
            button.titleLabel?.font = font
            button.setTitleColor(KeyboardTheme.keyText, for: .normal)
            // 读屏不逐个字母走：整行作为一个元素，大小写切换用旁边的段控件
            button.isAccessibilityElement = false
            button.addAction(UIAction { [weak self] _ in
                guard let self else { return }
                if self.isActiveRow {
                    self.onLetterTap?(index)
                } else {
                    self.onSelect?()
                }
            }, for: .touchUpInside)
            addSubview(button)
            letterButtons.append(button)
            let width = ceil((title as NSString).size(withAttributes: attrs).width) + 1
            letterWidths.append(max(8, width))
        }
    }

    private func updateColors() {
        if isHighlighted {
            backgroundColor = KeyboardTheme.panelCardPressed
        } else {
            backgroundColor = isActiveRow ? KeyboardTheme.panelCardActive : KeyboardTheme.panelCard
        }
        let color = isActiveRow ? KeyboardTheme.keyText : KeyboardTheme.secondaryText
        for button in letterButtons {
            button.setTitleColor(color, for: .normal)
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        prefixLabel.frame = CGRect(x: 8, y: 0, width: 14, height: bounds.height)
        let contentX = prefixLabel.frame.maxX + 4
        let contentWidth = max(0, bounds.width - contentX - 6)
        placeholderLabel.frame = CGRect(x: contentX, y: 0, width: contentWidth, height: bounds.height)

        let total = letterWidths.reduce(0, +)
        var x = total <= contentWidth ? contentX : contentX + contentWidth - total
        for (index, button) in letterButtons.enumerated() {
            let width = letterWidths[index]
            button.frame = CGRect(x: x, y: 0, width: width, height: bounds.height)
            x += width
        }
    }
}

// MARK: - 大小写档位

/// 三格分段控件 `aa | Aa | AA`。自己用三个按钮拼，比 `UISegmentedControl` 好控制 22~26pt 的高度。
private final class CaseModeControl: UIControl {
    var onSelect: ((UserWordDraft.CaseMode) -> Void)?

    private var buttons: [UIButton] = []
    /// 不要叫 `selected`：那是 UIControl 从父类继承的 Bool 属性，类型不同无法覆盖。
    private var selectedMode: UserWordDraft.CaseMode?
    private var landscape = false

    private static let titles = ["aa", "Aa", "AA"]

    override init(frame: CGRect) {
        super.init(frame: frame)
        layer.cornerRadius = 6
        layer.cornerCurve = .continuous
        clipsToBounds = true
        backgroundColor = KeyboardTheme.panelCard

        for (index, title) in Self.titles.enumerated() {
            let button = UIButton(type: .custom)
            button.setTitle(title, for: .normal)
            button.titleLabel?.font = .systemFont(ofSize: 11.5, weight: .medium)
            button.setTitleColor(KeyboardTheme.secondaryText, for: .normal)
            button.accessibilityLabel = "大小写 \(title)"
            let mode = UserWordDraft.CaseMode(rawValue: index) ?? .lower
            button.addAction(UIAction { [weak self] _ in
                self?.onSelect?(mode)
            }, for: .touchUpInside)
            addSubview(button)
            buttons.append(button)
        }
        refreshColors()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func apply(selected: UserWordDraft.CaseMode?, landscape: Bool) {
        self.selectedMode = selected
        if self.landscape != landscape {
            self.landscape = landscape
            for button in buttons {
                button.titleLabel?.font = .systemFont(ofSize: landscape ? 11 : 11.5, weight: .medium)
            }
            setNeedsLayout()
        }
        refreshColors()
    }

    private func refreshColors() {
        for (index, button) in buttons.enumerated() {
            let isOn = selectedMode?.rawValue == index
            button.backgroundColor = isOn ? KeyboardTheme.panelCardActive : .clear
            button.setTitleColor(isOn ? KeyboardTheme.pinnedText : KeyboardTheme.secondaryText, for: .normal)
            button.accessibilityTraits = isOn ? [.button, .selected] : [.button]
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let width = floor(bounds.width / CGFloat(max(1, buttons.count)))
        for (index, button) in buttons.enumerated() {
            button.frame = CGRect(
                x: CGFloat(index) * width, y: 0,
                width: index == buttons.count - 1 ? max(0, bounds.width - CGFloat(index) * width) : width,
                height: bounds.height)
        }
    }
}
