import UIKit

/// 九宫格竖向辅助栏（复用于直板九宫格左侧列、以及 iPhone Duo 展开态左侧候选面板最左侧音节筛选竖条）：
/// - `.punctuation`：展示常用标点 / 数字运算符号（首屏 4 行严格对齐 3×3 九宫格高度，可纵向滚动更多）；
/// - `.syllables`：展示当前 T9 聚焦位置的可选拼音音节（如 `ni` / `mi` / `hao`），点选锁定或再次点选解锁；
/// - `.empty`：空闲态静默占位底条。
final class T9SideRailView: UIView {
    enum Mode: Equatable {
        case punctuation([String])
        case syllables([IMET9Syllable])
        case empty
    }

    static let chinesePunctuation = ["，", "。", "？", "！", "、", "：", "；", "…", "～", "（", "）"]
    static let numericSymbols = ["+", "-", "*", "/", "=", ":", "@", "#", "%", "¥"]

    var onSelectPunctuation: ((String) -> Void)?
    var onSelectSyllable: ((IMET9Syllable) -> Void)?
    var onTouchDown: (() -> Void)?

    /// 是否使用嵌入式扁平样式（放在展开态候选面板内部最左列时无独立外圆角与阴影）
    var isEmbedded = false {
        didSet {
            if isEmbedded != oldValue {
                applyChrome()
                setNeedsLayout()
            }
        }
    }

    private let scrollView = TouchCancellingScrollView()
    private var itemButtons: [RailItemButton] = []
    private var separators: [UIView] = []
    private var mode: Mode = .empty
    private var landscape = false

    override init(frame: CGRect) {
        super.init(frame: frame)
        layer.cornerCurve = .continuous
        scrollView.showsVerticalScrollIndicator = false
        scrollView.showsHorizontalScrollIndicator = false
        scrollView.alwaysBounceVertical = true
        scrollView.delaysContentTouches = false
        addSubview(scrollView)
        applyChrome()

        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.applyChrome()
        }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func apply(_ newMode: Mode, landscape newLandscape: Bool) {
        guard newMode != mode || newLandscape != landscape else { return }
        let resetScroll = newMode != mode
        mode = newMode
        landscape = newLandscape
        rebuildItems()
        setNeedsLayout()
        if resetScroll {
            scrollView.setContentOffset(.zero, animated: false)
        }
    }

    // 竖栏外面到屏幕左边、到按键区顶还有几个点宽的缝，不属于任何键：按在那里也算按在最近的一项上
    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
        guard !isEmbedded, point.x < bounds.maxX, point.y < bounds.maxY else {
            return super.hitTest(point, with: event)
        }
        return super.hitTest(CGPoint(x: max(point.x, 0), y: max(point.y, 0)), with: event)
    }

    private func applyChrome() {
        if isEmbedded {
            backgroundColor = KeyboardTheme.t9PanelRailBackground
            layer.cornerRadius = 0
            layer.shadowOpacity = 0
            scrollView.layer.cornerRadius = 0
        } else {
            backgroundColor = KeyboardTheme.t9RailBackground
            layer.cornerRadius = 7
            layer.shadowColor = KeyboardTheme.keyShadow.resolvedColor(with: traitCollection).cgColor
            layer.shadowOffset = CGSize(width: 0, height: 1)
            layer.shadowRadius = 0
            layer.shadowOpacity = 1
            scrollView.layer.cornerRadius = 7
            scrollView.layer.cornerCurve = .continuous
        }
    }

    private func rebuildItems() {
        let count: Int
        switch mode {
        case .punctuation(let list): count = list.count
        case .syllables(let list): count = list.count
        case .empty: count = 0
        }

        while itemButtons.count < count {
            let idx = itemButtons.count
            let btn = RailItemButton()
            btn.tag = idx
            btn.addTarget(self, action: #selector(itemTouchDown), for: .touchDown)
            btn.addTarget(self, action: #selector(itemTapped(_:)), for: .touchUpInside)
            scrollView.addSubview(btn)
            itemButtons.append(btn)
        }
        while separators.count < max(0, count - 1) {
            let line = UIView()
            line.backgroundColor = KeyboardTheme.separator
            line.isUserInteractionEnabled = false
            scrollView.addSubview(line)
            separators.append(line)
        }

        for i in 0..<itemButtons.count {
            guard i < count else {
                itemButtons[i].isHidden = true
                continue
            }
            itemButtons[i].isHidden = false
            switch mode {
            case .punctuation(let list):
                let sym = list[i]
                itemButtons[i].configure(
                    title: sym,
                    isLocked: false,
                    isSyllable: false,
                    landscape: landscape
                )
            case .syllables(let list):
                let opt = list[i]
                itemButtons[i].configure(
                    title: opt.syllable,
                    isLocked: opt.isLocked,
                    isSyllable: true,
                    landscape: landscape
                )
            case .empty:
                break
            }
        }
        for i in 0..<separators.count {
            separators[i].isHidden = i >= max(0, count - 1)
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        scrollView.frame = bounds
        if !isEmbedded {
            layer.shadowPath = UIBezierPath(roundedRect: bounds, cornerRadius: layer.cornerRadius).cgPath
        }
        let count: Int
        switch mode {
        case .punctuation(let list): count = list.count
        case .syllables(let list): count = list.count
        case .empty: count = 0
        }
        guard count > 0, bounds.width > 0, bounds.height > 0 else {
            scrollView.contentSize = bounds.size
            return
        }
        let visibleSlots: CGFloat = 4
        let rowH = max(28, floor(bounds.height / visibleSlots))
        let hairline = 1.0 / max(1.0, traitCollection.displayScale)
        var y: CGFloat = 0
        for i in 0..<count {
            let h = (i == 3 && count == 4) ? max(rowH, bounds.height - y) : rowH
            itemButtons[i].frame = CGRect(x: 0, y: y, width: bounds.width, height: h)
            if i < count - 1 {
                separators[i].frame = CGRect(x: 6, y: y + h - hairline, width: max(0, bounds.width - 12), height: hairline)
            }
            y += h
        }
        scrollView.contentSize = CGSize(width: bounds.width, height: max(bounds.height, y))
        scrollView.isScrollEnabled = y > bounds.height + 1
    }

    @objc private func itemTouchDown() {
        onTouchDown?()
    }

    @objc private func itemTapped(_ sender: UIButton) {
        let idx = sender.tag
        switch mode {
        case .punctuation(let list) where idx < list.count:
            onSelectPunctuation?(list[idx])
        case .syllables(let list) where idx < list.count:
            onSelectSyllable?(list[idx])
        default:
            break
        }
    }
}

private final class RailItemButton: UIButton {
    private var isLockedItem = false

    override var isHighlighted: Bool {
        didSet { updateColors() }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        titleLabel?.adjustsFontSizeToFitWidth = true
        titleLabel?.minimumScaleFactor = 0.72
        titleLabel?.lineBreakMode = .byClipping
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.updateColors()
        }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func configure(title: String, isLocked: Bool, isSyllable: Bool, landscape: Bool) {
        isLockedItem = isLocked
        setTitle(title, for: .normal)
        if isSyllable {
            let size: CGFloat = landscape ? 13 : 15
            titleLabel?.font = .systemFont(ofSize: size, weight: isLocked ? .semibold : .regular)
            accessibilityLabel = isLocked ? "\(title)，已锁定，点按取消" : "筛选音节 \(title)"
            accessibilityTraits = isLocked ? [.button, .selected] : [.button]
        } else {
            let size: CGFloat = landscape ? 15 : 18
            titleLabel?.font = KeyTypography.font(ofSize: size, weight: .regular, for: title)
            accessibilityLabel = title
            accessibilityTraits = .keyboardKey
        }
        updateColors()
    }

    private func updateColors() {
        if isHighlighted {
            backgroundColor = KeyboardTheme.candidatePressed
        } else if isLockedItem {
            backgroundColor = KeyboardTheme.panelAccentFill
        } else {
            backgroundColor = .clear
        }
        setTitleColor(isLockedItem ? KeyboardTheme.pinnedText : KeyboardTheme.keyText, for: .normal)
    }
}
