import UIKit

protocol UserWordPanelDelegate: AnyObject {
    /// 点了一条词条：把词上屏
    func userWordPanel(_ panel: UserWordPanelView, didSelect word: IMEUserWord)
    /// 左滑露出的删除按钮（按钮已做过「再点一次」确认）
    func userWordPanel(_ panel: UserWordPanelView, didDelete word: IMEUserWord)
    /// 点了页脚的新增
    func userWordPanelDidTapAdd(_ panel: UserWordPanelView)
    /// 点了页脚的「完成」：收起面板回键盘
    func userWordPanelDidTapClose(_ panel: UserWordPanelView)
    /// 在底部页脚上滑：收起面板（和剪贴板、常用语一致）
    func userWordPanelDidRequestDismiss(_ panel: UserWordPanelView)
    func userWordPanelDidTouchDown(_ panel: UserWordPanelView)
}

/// 个人词条面板：只占按键区（工具栏留在上面），列出**手动添加**的词条，上下滚动浏览。
///
/// 和常用语面板同一套交互：行上不放常驻按钮，左滑一次露出删除；
/// 点一次变「确认删除」、再点才真删（键盘里弹不出确认框，误删没法撤销）。
/// 落盘由引擎的 `remove_user_word` 负责，面板不碰文件。
final class UserWordPanelView: UIView, UITableViewDataSource, UITableViewDelegate, UIGestureRecognizerDelegate {
    struct State: Equatable {
        var words: [IMEUserWord] = []
        var landscape = false
    }

    weak var delegate: UserWordPanelDelegate?

    var horizontalInset: CGFloat = 0 {
        didSet {
            guard horizontalInset != oldValue else { return }
            setNeedsLayout()
        }
    }

    private let tableView = UITableView(frame: .zero, style: .plain)
    private let emptyLabel = UILabel()

    private let footer = UIView()
    private let footerTopLine = UIView()
    /// 页脚中间的小横条（视觉提示：这里可以上滑收起）。本身不吃触摸，上滑由 footer 上的 pan 统一处理。
    private let dismissGrabber = UIView()
    private let closeButton = UIButton(type: .system)
    private let countLabel = UILabel()
    private let addButton = UIButton(type: .system)

    private var state = State()

    private static let portraitRowHeight: CGFloat = 48
    private static let landscapeRowHeight: CGFloat = 42
    private static let footerHeight: CGFloat = 30
    /// 列表左右边距：行不贴屏幕边
    private static let sideMargin: CGFloat = 10

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = KeyboardTheme.background

        tableView.dataSource = self
        tableView.delegate = self
        tableView.backgroundColor = .clear
        tableView.separatorStyle = .none
        tableView.rowHeight = Self.portraitRowHeight
        tableView.estimatedRowHeight = 0
        tableView.sectionHeaderHeight = 0
        tableView.sectionFooterHeight = 0
        tableView.sectionHeaderTopPadding = 0
        tableView.contentInset = .zero
        tableView.contentInsetAdjustmentBehavior = .never
        tableView.showsVerticalScrollIndicator = true
        tableView.alwaysBounceVertical = true
        tableView.delaysContentTouches = false
        tableView.hideEdgeEffects()
        tableView.register(UserWordCell.self, forCellReuseIdentifier: UserWordCell.reuseIdentifier)
        addSubview(tableView)

        emptyLabel.text = "还没有自定义词条\n点右下角「新增」添加"
        emptyLabel.textAlignment = .center
        emptyLabel.numberOfLines = 0
        emptyLabel.font = .systemFont(ofSize: 13, weight: .regular)
        emptyLabel.textColor = KeyboardTheme.secondaryText
        addSubview(emptyLabel)

        addSubview(footer)
        footerTopLine.backgroundColor = KeyboardTheme.separator
        footer.addSubview(footerTopLine)

        // 页脚上滑收起：整条页脚都能起手，和「完成 / 新增」按钮的 tap 不冲突（方向不同）
        let dismissPan = UIPanGestureRecognizer(
            target: self, action: #selector(handleFooterPan(_:)))
        dismissPan.delegate = self
        // 不吞掉「完成 / 新增」按钮的 tap
        dismissPan.cancelsTouchesInView = false
        footer.addGestureRecognizer(dismissPan)

        dismissGrabber.backgroundColor = KeyboardTheme.separator
        dismissGrabber.isUserInteractionEnabled = false
        footer.addSubview(dismissGrabber)

        countLabel.font = .systemFont(ofSize: 12)
        countLabel.textColor = KeyboardTheme.secondaryText
        footer.addSubview(countLabel)

        // 这颗面板没有工具栏上的常驻按钮，收起来靠页脚这颗「完成」
        closeButton.setTitle("完成", for: .normal)
        closeButton.titleLabel?.font = .systemFont(ofSize: 12.5, weight: .medium)
        closeButton.tintColor = KeyboardTheme.keyText
        closeButton.accessibilityLabel = "收起词条管理"
        closeButton.addAction(UIAction { [weak self] _ in
            guard let self else { return }
            self.delegate?.userWordPanelDidTouchDown(self)
            self.delegate?.userWordPanelDidTapClose(self)
        }, for: .touchUpInside)
        footer.addSubview(closeButton)

        addButton.setTitle("新增", for: .normal)
        addButton.setImage(
            KeyboardSymbolCache.image(named: "plus", pointSize: 11, weight: .semibold), for: .normal)
        addButton.titleLabel?.font = .systemFont(ofSize: 12.5, weight: .medium)
        addButton.tintColor = KeyboardTheme.pinnedText
        addButton.accessibilityLabel = "新增词条"
        addButton.addAction(UIAction { [weak self] _ in
            guard let self else { return }
            self.delegate?.userWordPanelDidTouchDown(self)
            self.delegate?.userWordPanelDidTapAdd(self)
        }, for: .touchUpInside)
        footer.addSubview(addButton)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    // MARK: - 内容

    func apply(_ newState: State) {
        guard newState != state else { return }
        state = newState
        setNeedsLayout()
        tableView.reloadData()
    }

    private var rowHeight: CGFloat {
        state.landscape ? Self.landscapeRowHeight : Self.portraitRowHeight
    }

    /// 横竖屏切换：只改行高，不重新查引擎
    func setLandscape(_ landscape: Bool) {
        guard state.landscape != landscape else { return }
        state.landscape = landscape
        setNeedsLayout()
        tableView.reloadData()
    }

    private var sideInset: CGFloat { Self.sideMargin + horizontalInset }

    override func layoutSubviews() {
        super.layoutSubviews()
        let footerHeight = Self.footerHeight
        let listFrame = CGRect(
            x: 0, y: 0, width: bounds.width, height: max(0, bounds.height - footerHeight))
        if tableView.frame != listFrame { tableView.frame = listFrame }
        let side = sideInset
        for indexPath in tableView.indexPathsForVisibleRows ?? [] {
            (tableView.cellForRow(at: indexPath) as? UserWordCell)?.sideInset = side
        }
        emptyLabel.frame = listFrame.insetBy(dx: max(side, 24), dy: 0)
        emptyLabel.isHidden = !state.words.isEmpty

        footer.frame = CGRect(
            x: 0, y: bounds.height - footerHeight, width: bounds.width, height: footerHeight)
        footerTopLine.frame = CGRect(
            x: side, y: 0, width: max(0, bounds.width - side * 2),
            height: 1 / max(1, traitCollection.displayScale))
        countLabel.frame = CGRect(x: side + 68, y: 0, width: 160, height: footerHeight)
        closeButton.frame = CGRect(x: side, y: 0, width: 60, height: footerHeight)
        addButton.frame = CGRect(
            x: bounds.width - side - 64, y: 0, width: 64, height: footerHeight)
        countLabel.text = "共 \(state.words.count) 条"

        // 小横条放在页脚正中（「完成」和「新增」之间），和上滑热点同一块区域
        let grabberWidth: CGFloat = 44
        let grabberHeight = max(3, 1 / max(1, traitCollection.displayScale) * 3)
        dismissGrabber.frame = CGRect(
            x: (bounds.width - grabberWidth) / 2,
            y: (footerHeight - grabberHeight) / 2,
            width: grabberWidth, height: grabberHeight)
        dismissGrabber.layer.cornerRadius = grabberHeight / 2
    }

    // MARK: - 页脚上滑收起

    /// 上滑超过阈值就收起面板；点「完成 / 新增」和横滑都不会触发。
    @objc private func handleFooterPan(_ gesture: UIPanGestureRecognizer) {
        guard gesture.state == .ended || gesture.state == .changed else { return }
        let translation = gesture.translation(in: footer)
        guard translation.y <= -Self.dismissPanThreshold else { return }
        guard !dismissPanFired else { return }
        dismissPanFired = true
        delegate?.userWordPanelDidTouchDown(self)
        delegate?.userWordPanelDidRequestDismiss(self)
    }

    private var dismissPanFired = false
    private static let dismissPanThreshold: CGFloat = 18

    /// 新手势开始时重置触发标记；方向由位移判断（慢速上滑也要能触发）
    override func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
        dismissPanFired = false
        return true
    }

    // MARK: - UITableViewDataSource

    func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int {
        state.words.count
    }

    func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let cell =
            tableView.dequeueReusableCell(withIdentifier: UserWordCell.reuseIdentifier, for: indexPath)
            as! UserWordCell
        guard state.words.indices.contains(indexPath.row) else { return cell }
        let word = state.words[indexPath.row]
        cell.configure(
            word,
            landscape: state.landscape,
            sideInset: sideInset,
            onTap: { [weak self] in
                guard let self else { return }
                self.delegate?.userWordPanelDidTouchDown(self)
                self.delegate?.userWordPanel(self, didSelect: word)
            },
            onDelete: { [weak self] in
                guard let self else { return }
                self.delegate?.userWordPanelDidTouchDown(self)
                self.delegate?.userWordPanel(self, didDelete: word)
            })
        return cell
    }

    // MARK: - UITableViewDelegate

    func tableView(_ tableView: UITableView, heightForRowAt indexPath: IndexPath) -> CGFloat {
        rowHeight
    }

}

/// 一行词条：主行是词本身（保留大小写），副行是编码。
final class UserWordCell: UITableViewCell {
    static let reuseIdentifier = "UserWordCell"

    private let card = SwipeCardView()
    private let titleLabel = UILabel()
    private let subtitleLabel = UILabel()
    private let reveal = SwipeRevealHelper()

    private var onDelete: (() -> Void)?

    var sideInset: CGFloat = 0 {
        didSet { if sideInset != oldValue { setNeedsLayout() } }
    }

    override init(style: UITableViewCell.CellStyle, reuseIdentifier: String?) {
        super.init(style: style, reuseIdentifier: reuseIdentifier)
        selectionStyle = .none
        backgroundColor = .clear
        contentView.backgroundColor = .clear

        reveal.install(contentView: contentView, card: card)
        reveal.onStateChanged = { [weak self] in self?.setNeedsLayout() }
        card.onTap = { [weak self] in self?.reveal.handleCardTap() }
        contentView.addSubview(card)

        titleLabel.numberOfLines = 1
        titleLabel.lineBreakMode = .byTruncatingTail
        titleLabel.textColor = KeyboardTheme.keyText
        card.addSubview(titleLabel)

        subtitleLabel.numberOfLines = 1
        subtitleLabel.lineBreakMode = .byTruncatingTail
        subtitleLabel.textColor = KeyboardTheme.secondaryText
        card.addSubview(subtitleLabel)

        isAccessibilityElement = true
        accessibilityTraits = .button
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func prepareForReuse() {
        super.prepareForReuse()
        reveal.close()
        reveal.apply(actions: [])
        reveal.onCardTap = nil
        onDelete = nil
    }

    func configure(
        _ word: IMEUserWord,
        landscape: Bool,
        sideInset: CGFloat,
        onTap: @escaping () -> Void,
        onDelete: @escaping () -> Void
    ) {
        self.sideInset = sideInset
        self.onDelete = onDelete
        reveal.onCardTap = onTap
        reveal.apply(actions: [
            RevealAction(title: "删除", confirmedTitle: "确认删除", isDestructive: true, width: 76) {
                onDelete()
            },
        ])

        titleLabel.text = word.text
        titleLabel.font = .systemFont(ofSize: landscape ? 13 : 14, weight: .medium)
        subtitleLabel.text = "编码 \(word.code)"
        subtitleLabel.font = .systemFont(ofSize: landscape ? 10.5 : 11)
        accessibilityLabel = "\(word.text)，编码 \(word.code)"
        accessibilityHint = "点按插入。左滑露出删除按钮"
        accessibilityCustomActions = [
            UIAccessibilityCustomAction(name: "删除") { [weak self] _ in
                self?.onDelete?()
                return true
            }
        ]
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let side = sideInset
        let box = contentView.bounds
        let baseFrame = CGRect(
            x: side, y: 0,
            width: max(0, box.width - side * 2), height: max(0, box.height - 6))
        card.frame = reveal.layout(cardFrame: baseFrame, contentWidth: box.width, sideInset: side)

        let width = card.bounds.width
        let height = card.bounds.height
        let padX: CGFloat = 12
        let textWidth = max(0, width - padX * 2)
        let titleHeight = ceil(titleLabel.font.lineHeight)
        let subtitleHeight = ceil(subtitleLabel.font.lineHeight)
        let total = titleHeight + subtitleHeight
        let top = max(0, floor((height - total) / 2))
        titleLabel.frame = CGRect(x: padX, y: top, width: textWidth, height: titleHeight)
        subtitleLabel.frame = CGRect(
            x: padX, y: titleLabel.frame.maxY, width: textWidth, height: subtitleHeight)
    }
}
