import UIKit

protocol ClipboardPanelDelegate: AnyObject {
    /// 点了一条记录：把内容上屏
    func clipboardPanel(_ panel: ClipboardPanelView, didSelect text: String)
    func clipboardPanel(_ panel: ClipboardPanelView, didDelete id: UUID)
    /// 左滑里的「锁定 / 解锁」
    func clipboardPanel(_ panel: ClipboardPanelView, didTogglePin id: UUID)
    func clipboardPanelDidTapClear(_ panel: ClipboardPanelView)
    /// 在底部页脚上滑：收起面板（工具栏上的剪贴板键再点一次也能收起）
    func clipboardPanelDidRequestDismiss(_ panel: ClipboardPanelView)
    /// 任何点按都给一次触感（面板不知道按键音开没开，交给控制器）
    func clipboardPanelDidTouchDown(_ panel: ClipboardPanelView)
}

/// 剪贴板面板：只占按键区（工具栏留在上面），一条条记录上下滚动浏览。
///
/// 历史存在键盘自己的容器里（`ClipboardStore`）。系统剪贴板只在面板打开时读一次 ——
/// iOS 不允许键盘后台监听剪贴板，读一次就会弹一次「允许粘贴」，这是系统行为。
///
/// 布局要点：
/// - **列表左右留边距**，行是浮在背景上的圆角卡片，不贴着屏幕边（贴边时手指一滑就出屏）；
/// - 底部一条 30pt 的页脚放「共 N 条」和「清空」，不再像以前那样占一条整高的返回条 ——
///   收起面板靠工具栏上那颗剪贴板键再点一次，和语音面板一样；
/// - 行尾**不放常驻按钮**，左滑一次露出「锁定 / 删除」，列表更干净；
///   删除点一次变「确认删除」、再点一次才真删，不需要二次左滑。
///
/// 用离散的 `UISwipeGestureRecognizer` 只认横向滑动，竖向滚动照常走 `UITableView`；
/// 露出的按钮是普通 `UIButton`，点击命中可靠，同一时刻只展开一行。
final class ClipboardPanelView: UIView, UITableViewDataSource, UITableViewDelegate, UIGestureRecognizerDelegate {
    struct State: Equatable {
        var entries: [ClipboardEntry] = []
        var landscape = false
        /// 读取系统剪贴板失败时的提示（用户点了「不允许」，或者剪贴板本来就是空的）
        var hint: String?
    }

    weak var delegate: ClipboardPanelDelegate?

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
    private let countLabel = UILabel()
    private let clearButton = UIButton(type: .system)

    private var state = State()

    private static let portraitRowHeight: CGFloat = 58
    private static let landscapeRowHeight: CGFloat = 46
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
        tableView.register(ClipboardCell.self, forCellReuseIdentifier: ClipboardCell.reuseIdentifier)
        addSubview(tableView)

        emptyLabel.textAlignment = .center
        emptyLabel.numberOfLines = 0
        emptyLabel.font = .systemFont(ofSize: 13, weight: .regular)
        emptyLabel.textColor = KeyboardTheme.secondaryText
        addSubview(emptyLabel)

        addSubview(footer)
        footerTopLine.backgroundColor = KeyboardTheme.separator
        footer.addSubview(footerTopLine)

        // 页脚上滑收起：和 iOS 系统键盘的候选栏下拉收起同一手感。
        // 注册在 footer 上（整个页脚都能起手），和「清空」按钮的 tap 不冲突（方向不同）。
        let dismissPan = UIPanGestureRecognizer(
            target: self, action: #selector(handleFooterPan(_:)))
        dismissPan.delegate = self
        // 不吞掉「清空」按钮的 tap：pan 没达到收起阈值时按钮照常响应
        dismissPan.cancelsTouchesInView = false
        footer.addGestureRecognizer(dismissPan)

        dismissGrabber.backgroundColor = KeyboardTheme.separator
        dismissGrabber.isUserInteractionEnabled = false
        footer.addSubview(dismissGrabber)

        countLabel.font = .systemFont(ofSize: 12)
        countLabel.textColor = KeyboardTheme.secondaryText
        footer.addSubview(countLabel)

        // 清空是破坏性操作：点两次才执行（键盘扩展里弹不出确认框），和「清空记忆」同一个套路
        clearButton.setTitle("清空", for: .normal)
        clearButton.titleLabel?.font = .systemFont(ofSize: 12.5)
        clearButton.tintColor = KeyboardTheme.secondaryText
        clearButton.accessibilityLabel = "清空剪贴板历史"
        clearButton.addAction(UIAction { [weak self] _ in
            guard let self else { return }
            self.delegate?.clipboardPanelDidTouchDown(self)
            if self.clearArmed {
                self.disarmClear()
                self.delegate?.clipboardPanelDidTapClear(self)
            } else {
                self.armClear()
            }
        }, for: .touchUpInside)
        footer.addSubview(clearButton)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    // MARK: - 清空的二次确认

    private var clearArmed = false
    private var clearDisarmWork: DispatchWorkItem?

    /// 有锁定项时按钮要说明「锁定项会留下」，否则用户以为清干净了
    private var hasPinned: Bool { state.entries.contains(where: \.pinned) }

    private func armClear() {
        clearArmed = true
        clearButton.setTitle(hasPinned ? "确认清空（保留锁定）" : "确认清空", for: .normal)
        clearButton.tintColor = .systemRed
        clearButton.accessibilityLabel = hasPinned ? "确认清空，锁定的记录会保留" : "确认清空剪贴板历史"
        // 标题变长了，得让底栏按新文字重新算按钮宽度（不重排的话按钮还停在「清空」的 48pt 上，
        // 文字会被系统按中间截断显示成「确认…保留锁定」）
        setNeedsLayout()
        clearDisarmWork?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.disarmClear()
        }
        clearDisarmWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 3, execute: work)
    }

    private func disarmClear() {
        clearDisarmWork?.cancel()
        clearDisarmWork = nil
        clearArmed = false
        clearButton.setTitle("清空", for: .normal)
        clearButton.tintColor = KeyboardTheme.secondaryText
        clearButton.accessibilityLabel = hasPinned ? "清空剪贴板历史，锁定的记录会保留" : "清空剪贴板历史"
        setNeedsLayout()
    }

    // MARK: - 内容

    func apply(_ newState: State) {
        guard newState != state else { return }
        state = newState
        if newState.entries.isEmpty { disarmClear() }
        clearButton.accessibilityLabel =
            hasPinned ? "清空剪贴板历史，锁定的记录会保留" : "清空剪贴板历史"
        setNeedsLayout()
        tableView.reloadData()
    }

    var rowHeight: CGFloat {
        state.landscape ? Self.landscapeRowHeight : Self.portraitRowHeight
    }

    /// 横竖屏切换：只改行高，不重新读剪贴板（读一次就会弹一次系统确认）
    func setLandscape(_ landscape: Bool) {
        guard state.landscape != landscape else { return }
        state.landscape = landscape
        setNeedsLayout()
        tableView.reloadData()
    }

    private func updateEmptyState() {
        if !state.entries.isEmpty {
            emptyLabel.isHidden = true
            return
        }
        emptyLabel.isHidden = false
        emptyLabel.text = state.hint ?? "剪贴板是空的\n复制点文字再来看看"
    }

    private var sideInset: CGFloat { Self.sideMargin + horizontalInset }

    override func layoutSubviews() {
        super.layoutSubviews()
        let footerHeight = Self.footerHeight
        let listFrame = CGRect(
            x: 0, y: 0, width: bounds.width, height: max(0, bounds.height - footerHeight))
        if tableView.frame != listFrame { tableView.frame = listFrame }
        // 转屏 / 分屏改了左右安全区：可见 cell 的左右边距跟着变
        let side = sideInset
        for indexPath in tableView.indexPathsForVisibleRows ?? [] {
            (tableView.cellForRow(at: indexPath) as? ClipboardCell)?.sideInset = side
        }
        emptyLabel.frame = listFrame.insetBy(dx: max(side, 24), dy: 0)
        updateEmptyState()

        footer.frame = CGRect(
            x: 0, y: bounds.height - footerHeight, width: bounds.width, height: footerHeight)
        footerTopLine.frame = CGRect(
            x: side, y: 0, width: max(0, bounds.width - side * 2),
            height: 1 / max(1, traitCollection.displayScale))
        // 按当前标题实际宽度给按钮留位：「确认清空（保留锁定）」比「清空」宽得多，
        // 写死宽度容易把字挤掉（系统默认按中间截断）
        let clearTitle = clearButton.title(for: .normal) ?? ""
        let clearFont = clearButton.titleLabel?.font ?? .systemFont(ofSize: 12.5)
        let clearTextWidth = (clearTitle as NSString)
            .size(withAttributes: [.font: clearFont]).width
        let clearWidth = max(48, ceil(clearTextWidth) + 14)
        clearButton.frame = CGRect(
            x: bounds.width - side - clearWidth, y: 0, width: clearWidth, height: footerHeight)
        // 条数文字不能压到清空按钮上：按钮变宽时同步收窄左边这块
        countLabel.frame = CGRect(
            x: side + 2, y: 0, width: max(0, clearButton.frame.minX - 8 - (side + 2)),
            height: footerHeight)
        let pinnedCount = state.entries.filter(\.pinned).count
        countLabel.text = pinnedCount > 0
            ? "共 \(state.entries.count) 条 · \(pinnedCount) 条锁定"
            : "共 \(state.entries.count) 条"
        clearButton.isHidden = state.entries.isEmpty

        // 小横条放在页脚正中（「共 N 条」和「清空」之间），和上滑热点同一块区域
        let grabberWidth: CGFloat = 44
        let grabberHeight = max(3, 1 / max(1, traitCollection.displayScale) * 3)
        dismissGrabber.frame = CGRect(
            x: (bounds.width - grabberWidth) / 2,
            y: (footerHeight - grabberHeight) / 2,
            width: grabberWidth, height: grabberHeight)
        dismissGrabber.layer.cornerRadius = grabberHeight / 2
    }

    // MARK: - 页脚上滑收起

    /// 上滑超过阈值就收起面板。只认「向上」且位移够大，避免和「清空」按钮的点击冲突：
    /// 点击位移几乎为 0，不会触发；横滑也不触发。触发后给一次触感。
    @objc private func handleFooterPan(_ gesture: UIPanGestureRecognizer) {
        guard gesture.state == .ended || gesture.state == .changed else { return }
        let translation = gesture.translation(in: footer)
        guard translation.y <= -Self.dismissPanThreshold else { return }
        // 一次手势只触发一次，-ended 之后不要重复发
        guard !dismissPanFired else { return }
        dismissPanFired = true
        delegate?.clipboardPanelDidTouchDown(self)
        delegate?.clipboardPanelDidRequestDismiss(self)
    }

    private var dismissPanFired = false
    private static let dismissPanThreshold: CGFloat = 18

    /// 新手势开始时重置触发标记。方向判定交给 handleFooterPan 里的位移判断：
    /// 这里若按初始速度筛，慢速上滑会被挡掉；而点「清空」几乎不产生位移，本来就不会误触发。
    override func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
        dismissPanFired = false
        return true
    }

    // MARK: - UITableViewDataSource

    func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int {
        state.entries.count
    }

    func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let cell =
            tableView.dequeueReusableCell(
                withIdentifier: ClipboardCell.reuseIdentifier, for: indexPath) as! ClipboardCell
        guard state.entries.indices.contains(indexPath.row) else { return cell }
        let entry = state.entries[indexPath.row]
        cell.configure(
            entry,
            landscape: state.landscape,
            sideInset: sideInset,
            onTap: { [weak self] in
                guard let self else { return }
                self.delegate?.clipboardPanelDidTouchDown(self)
                self.delegate?.clipboardPanel(self, didSelect: entry.text)
            },
            onTogglePin: { [weak self] in
                guard let self else { return }
                self.delegate?.clipboardPanelDidTouchDown(self)
                self.delegate?.clipboardPanel(self, didTogglePin: entry.id)
            },
            onDelete: { [weak self] in
                guard let self else { return }
                self.delegate?.clipboardPanelDidTouchDown(self)
                self.delegate?.clipboardPanel(self, didDelete: entry.id)
            })
        return cell
    }

    // MARK: - UITableViewDelegate

    func tableView(_ tableView: UITableView, heightForRowAt indexPath: IndexPath) -> CGFloat {
        rowHeight
    }

}

/// 一行剪贴板记录：正文（最多两行）+ 时间。锁定项在左侧带一把小锁。
///
/// 左滑一次露出「锁定 / 解锁」「删除」按钮；删除点一次变「确认删除」、再点才真删。
/// 卡片本身只负责显示、按下高亮、点一下上屏。
final class ClipboardCell: UITableViewCell {
    static let reuseIdentifier = "ClipboardCell"

    private let card = SwipeCardView()
    private let entryLabel = UILabel()
    private let timeLabel = UILabel()
    private let lockIcon = UIImageView()
    private let sourceLabel = UILabel()
    private let reveal = SwipeRevealHelper()

    private var onTogglePin: (() -> Void)?
    private var onDelete: (() -> Void)?
    private var pinned = false
    /// 来自其他设备的条目显示来源（PC / iOS），本机条目不显示
    private var sourceBadge: String?

    /// 列表左右边距（含分屏 / 横屏安全区），由面板在布局时同步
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

        lockIcon.image = KeyboardSymbolCache.image(named: "lock.fill", pointSize: 10)
        lockIcon.tintColor = KeyboardTheme.pinnedText
        lockIcon.contentMode = .center
        lockIcon.isHidden = true
        card.addSubview(lockIcon)

        entryLabel.numberOfLines = 2
        entryLabel.lineBreakMode = .byTruncatingTail
        entryLabel.textColor = KeyboardTheme.keyText
        card.addSubview(entryLabel)

        timeLabel.font = .systemFont(ofSize: 10.5)
        timeLabel.textColor = KeyboardTheme.secondaryText
        timeLabel.textAlignment = .right
        card.addSubview(timeLabel)

        sourceLabel.font = .systemFont(ofSize: 9.5, weight: .medium)
        sourceLabel.textColor = KeyboardTheme.accent
        sourceLabel.backgroundColor = KeyboardTheme.panelAccentFill
        sourceLabel.layer.cornerRadius = 4
        sourceLabel.layer.cornerCurve = .continuous
        sourceLabel.textAlignment = .center
        sourceLabel.clipsToBounds = true
        sourceLabel.isHidden = true
        card.addSubview(sourceLabel)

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
        onTogglePin = nil
        onDelete = nil
        sourceBadge = nil
        sourceLabel.text = nil
    }

    func configure(
        _ entry: ClipboardEntry,
        landscape: Bool,
        sideInset: CGFloat,
        onTap: @escaping () -> Void,
        onTogglePin: @escaping () -> Void,
        onDelete: @escaping () -> Void
    ) {
        self.sideInset = sideInset
        self.pinned = entry.pinned
        self.onTogglePin = onTogglePin
        self.onDelete = onDelete
        reveal.onCardTap = onTap
        // 顺序：锁定在内侧、删除在最右（和原来的 trailing swipe actions 一致）
        reveal.apply(actions: [
            RevealAction(title: entry.pinned ? "解锁" : "锁定", width: 64) { onTogglePin() },
            RevealAction(title: "删除", confirmedTitle: "确认删除", isDestructive: true, width: 76) {
                onDelete()
            },
        ])

        entryLabel.text = entry.text
        entryLabel.font = .systemFont(ofSize: landscape ? 12.5 : 13.5)
        timeLabel.text = Self.timeText(entry.date)
        sourceBadge = entry.source == "Windows" ? "PC" : nil
        sourceLabel.text = sourceBadge
        lockIcon.isHidden = !entry.pinned
        // 锁定的行底色稍微提亮一点，一眼能看出它不会被清掉
        card.normalColor = entry.pinned ? KeyboardTheme.panelCardActive : KeyboardTheme.panelCard
        accessibilityLabel = entry.text
        accessibilityHint = entry.pinned
            ? "已锁定，「清空」不会删掉它。左滑可以解锁或删除"
            : "左滑可以锁定或删除"
        if let sourceBadge {
            accessibilityHint = "来自 \(sourceBadge)。" + (accessibilityHint ?? "")
        }
        // 按钮在左滑露出的区域里，读屏摸不到 —— 用自定义动作把它们暴露出来。
        // 这里直接删，不再走「点两次」：VoiceOver 的自定义动作本身就要先上下选、
        // 再双击执行，已经是两步了，再加一层只会让人删不掉
        accessibilityCustomActions = [
            UIAccessibilityCustomAction(name: entry.pinned ? "解锁" : "锁定") { [weak self] _ in
                self?.onTogglePin?()
                return true
            },
            UIAccessibilityCustomAction(name: "删除") { [weak self] _ in
                self?.onDelete?()
                return true
            },
        ]
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        // 卡片在 cell 内留左右边距、底部留 6pt 行距（坐标都在 cell / card 里算）
        let side = sideInset
        let box = contentView.bounds
        let baseFrame = CGRect(
            x: side, y: 0,
            width: max(0, box.width - side * 2), height: max(0, box.height - 6))
        card.frame = reveal.layout(cardFrame: baseFrame, contentWidth: box.width, sideInset: side)

        let width = card.bounds.width
        let height = card.bounds.height
        let padX: CGFloat = 10
        let timeWidth: CGFloat = 36
        let badgeWidth: CGFloat = sourceBadge == nil ? 0 : 28
        let badgeGap: CGFloat = badgeWidth > 0 ? 4 : 0
        let trailingWidth = timeWidth + badgeWidth + badgeGap
        let lockWidth: CGFloat = lockIcon.isHidden ? 0 : 16
        lockIcon.frame = CGRect(x: padX, y: 0, width: lockWidth, height: height)
        timeLabel.frame = CGRect(
            x: width - padX - timeWidth, y: 0, width: timeWidth, height: height)
        if badgeWidth > 0 {
            sourceLabel.frame = CGRect(
                x: width - padX - timeWidth - badgeGap - badgeWidth,
                y: max(0, (height - 16) / 2), width: badgeWidth, height: 16)
        }
        let textX = padX + lockWidth + (lockIcon.isHidden ? 0 : 2)
        entryLabel.frame = CGRect(
            x: textX, y: 4, width: max(0, width - padX - trailingWidth - 6 - textX),
            height: max(0, height - 8))
    }

    /// 时间只精确到分钟，跨天换成日期：够区分「刚才复制的」和「昨天的」
    private static func timeText(_ date: Date) -> String {
        let calendar = Calendar.current
        if calendar.isDateInToday(date) {
            let formatter = DateFormatter()
            formatter.dateFormat = "HH:mm"
            return formatter.string(from: date)
        }
        if calendar.isDateInYesterday(date) { return "昨天" }
        let formatter = DateFormatter()
        formatter.dateFormat = "M/d"
        return formatter.string(from: date)
    }
}
