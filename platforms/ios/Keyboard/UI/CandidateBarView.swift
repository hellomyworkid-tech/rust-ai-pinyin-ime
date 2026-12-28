import UIKit

protocol CandidateBarDelegate: AnyObject {
    func candidateBar(_ bar: CandidateBarView, didSelect index: Int)
    /// 点常显备选：一次上屏，candidateIndex 是该候选在候选栏里的下标
    func candidateBar(_ bar: CandidateBarView, didPickAlternative alternativeIndex: Int,
                      forCandidate candidateIndex: Int)
    /// 长按候选：控制器震动一下并判断该词能否删（只有个人记忆可删）。
    /// 返回 true 才在候选项下方弹「删除」按钮让用户确认；系统词库词返回 false，只震动不弹。
    func candidateBar(_ bar: CandidateBarView, didLongPress index: Int) -> Bool
    /// 用户在弹出的「删除」按钮上点了确认：真正删掉这个词的个人记忆
    func candidateBar(_ bar: CandidateBarView, didConfirmDelete index: Int)
    /// 手指按在 / 离开候选上（期间到达的 AI 结果先不刷新）
    func candidateBar(_ bar: CandidateBarView, isTouching: Bool)
    /// 滑到了末尾，需要下一页
    func candidateBarNeedsMore(_ bar: CandidateBarView)
    func candidateBarDidToggleExpand(_ bar: CandidateBarView)
}

/// 横向滚动的候选栏，右侧是展开候选网格的按钮。候选格子复用。
final class CandidateBarView: UIView, UIScrollViewDelegate, UIGestureRecognizerDelegate {
    weak var delegate: CandidateBarDelegate?

    private let scrollView = TouchCancellingScrollView()
    private let expandButton = UIButton(type: .system)
    private let expandSeparator = UIView()
    /// 展开网格时候选栏位置上的提示
    private let summaryLabel = UILabel()
    private var cells: [CandidateCell] = []
    private var candidates: [IMECandidate] = []
    private var alternatives: [[IMECandidateAlternative]] = []
    private var hasMore = false
    private var landscape = false
    private var requestedMore = false
    /// 候选词字号设置（竖屏 pt，基准 20）
    private var fontSize = IMESettings.defaultCandidateFontSize

    /// 长按候选后弹出的「删除」确认按钮（盖在候选栏下方）。系统词库词不弹。
    private let deleteButton = UIButton(type: .system)
    private var deleteTargetIndex: Int?
    private var deleteAutoHideWork: DispatchWorkItem?

    static let expandButtonWidth: CGFloat = 44

    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        scrollView.showsHorizontalScrollIndicator = false
        scrollView.showsVerticalScrollIndicator = false
        scrollView.alwaysBounceHorizontal = true
        scrollView.delaysContentTouches = false
        scrollView.delegate = self
        scrollView.hideEdgeEffects()
        addSubview(scrollView)
        let pullDown = UISwipeGestureRecognizer(target: self, action: #selector(expandBySwipe))
        pullDown.direction = .down
        pullDown.delegate = self
        scrollView.addGestureRecognizer(pullDown)

        summaryLabel.text = "全部候选"
        summaryLabel.font = .systemFont(ofSize: 15, weight: .medium)
        summaryLabel.textColor = KeyboardTheme.secondaryText
        addSubview(summaryLabel)
        expandSeparator.backgroundColor = KeyboardTheme.separator
        addSubview(expandSeparator)
        expandButton.tintColor = KeyboardTheme.keyText
        expandButton.accessibilityLabel = "展开候选"
        expandButton.addAction(UIAction { [weak self] _ in
            guard let self else { return }
            self.delegate?.candidateBarDidToggleExpand(self)
        }, for: .touchUpInside)
        addSubview(expandButton)

        deleteButton.setTitle("删除这个词", for: .normal)
        deleteButton.titleLabel?.font = .systemFont(ofSize: 13, weight: .semibold)
        deleteButton.tintColor = .systemRed
        deleteButton.backgroundColor = KeyboardTheme.destructiveSoft
        deleteButton.layer.cornerRadius = 8
        deleteButton.layer.cornerCurve = .continuous
        deleteButton.isHidden = true
        deleteButton.accessibilityLabel = "删除这个词的个人记忆"
        deleteButton.addTarget(self, action: #selector(confirmDeleteTapped), for: .touchUpInside)
        addSubview(deleteButton)

        setExpanded(false)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    // 横向滚动的 pan 会先于 swipe 识别，不让它吞掉下拉手势。
    func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer,
                           shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer) -> Bool {
        otherGestureRecognizer === scrollView.panGestureRecognizer
    }

    @objc private func expandBySwipe() {
        guard !scrollView.isHidden, !candidates.isEmpty else { return }
        hideDeleteButton()
        delegate?.candidateBarDidToggleExpand(self)
    }

    func setExpanded(_ expanded: Bool) {
        expandButton.setImage(
            KeyboardSymbolCache.image(named: expanded ? "chevron.up" : "chevron.down", pointSize: 15, weight: .semibold),
            for: .normal
        )
        expandButton.accessibilityLabel = expanded ? "收起候选" : "展开候选"
        scrollView.isHidden = expanded
        summaryLabel.isHidden = !expanded
    }

    /// 候选词字号变化：重算每格宽度并重排（字号已由根视图按设置钳制过）
    func setFontSize(_ size: Int) {
        guard size != fontSize else { return }
        fontSize = size
        layoutCells()
    }

    /// 显示候选。列表没变就什么都不做；第一项变了（新输入）就滚回开头
    func show(_ newCandidates: [IMECandidate],
              alternatives newAlternatives: [[IMECandidateAlternative]] = [],
              hasMore newHasMore: Bool, landscape newLandscape: Bool) {
        hasMore = newHasMore
        requestedMore = false
        guard newCandidates != candidates || newAlternatives != alternatives
                || newLandscape != landscape else { return }
        hideDeleteButton()
        let restart = newCandidates.first != candidates.first || newCandidates.count < candidates.count
        candidates = newCandidates
        alternatives = newAlternatives
        landscape = newLandscape
        expandButton.isHidden = newCandidates.isEmpty
        expandSeparator.isHidden = newCandidates.isEmpty
        layoutCells()
        if restart { scrollView.contentOffset = .zero }
    }

    /// 删除按钮伸出候选栏 bounds 下方（盖在按键区上方）。UIKit 命中测试先用父视图 bounds
    /// 判断，触点落在候选栏外面就不会再测子视图，点击会穿到下面的字母键；这里显式放行删除按钮。
    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
        if !deleteButton.isHidden, deleteButton.frame.contains(point) {
            return deleteButton
        }
        return super.hitTest(point, with: event)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let buttonX = bounds.maxX - Self.expandButtonWidth - horizontalInset
        expandButton.frame = CGRect(x: buttonX, y: 0, width: Self.expandButtonWidth, height: bounds.height)
        expandSeparator.frame = CGRect(x: buttonX, y: bounds.height * 0.25, width: 1 / max(1, traitCollection.displayScale),
                                       height: bounds.height * 0.5)
        let newFrame = CGRect(x: horizontalInset, y: 0, width: buttonX - horizontalInset, height: bounds.height)
        summaryLabel.frame = newFrame.insetBy(dx: 12, dy: 0)
        if scrollView.frame != newFrame {
            scrollView.frame = newFrame
            layoutCells()
        }
    }

    private func layoutCells() {
        while cells.count < candidates.count {
            let cell = CandidateCell()
            cell.addTarget(self, action: #selector(cellTouchDown(_:)), for: .touchDown)
            cell.addTarget(self, action: #selector(cellTouchUpInside(_:)), for: .touchUpInside)
            cell.addTarget(self, action: #selector(cellTouchEnded(_:)), for: [.touchUpOutside, .touchCancel])
            // 长按删词：0.55 秒不动才算长按，正常点选（<0.3 秒）不会误触。
            // 手势识别成功后 UIControl 的触摸被取消，不会再把这次长按当成选词
            let longPress = UILongPressGestureRecognizer(target: self, action: #selector(cellLongPress(_:)))
            longPress.minimumPressDuration = 0.55
            cell.addGestureRecognizer(longPress)
            scrollView.addSubview(cell)
            cells.append(cell)
        }
        var x: CGFloat = 4
        let height = scrollView.bounds.height
        for (i, cell) in cells.enumerated() {
            guard i < candidates.count else {
                cell.isHidden = true
                continue
            }
            let isFirst = i == 0
            let alts = alternatives.indices.contains(i) ? alternatives[i] : []
            let width = CandidateCell.width(
                for: candidates[i], isFirst: isFirst, landscape: landscape, alternatives: alts,
                fontSize: fontSize)
            cell.isHidden = false
            cell.configure(
                candidates[i], index: i, isFirst: isFirst, landscape: landscape,
                alternatives: alts,
                onAlternative: { [weak self] altIndex in
                    guard let self else { return }
                    self.delegate?.candidateBar(
                        self, didPickAlternative: altIndex, forCandidate: i)
                },
                fontSize: fontSize)
            cell.frame = CGRect(x: x, y: 0, width: width, height: height)
            x += width
        }
        scrollView.contentSize = CGSize(width: x + 4, height: height)
    }

    @objc private func cellTouchDown(_ cell: CandidateCell) {
        hideDeleteButton()
        delegate?.candidateBar(self, isTouching: true)
    }

    @objc private func cellTouchUpInside(_ cell: CandidateCell) {
        // 先选，再松开「正在触摸」：压着的 AI 刷新不能抢在选词之前改掉下标
        hideDeleteButton()
        delegate?.candidateBar(self, didSelect: cell.index)
        delegate?.candidateBar(self, isTouching: false)
    }

    @objc private func cellTouchEnded(_ cell: CandidateCell) {
        delegate?.candidateBar(self, isTouching: false)
    }

    @objc private func cellLongPress(_ gesture: UILongPressGestureRecognizer) {
        guard gesture.state == .began, let cell = gesture.view as? CandidateCell else { return }
        // 先松开「正在触摸」，让删完之后的刷新不被压着的 AI 结果挡住
        delegate?.candidateBar(self, isTouching: false)
        // 控制器负责震动 + 判断是不是个人记忆；系统词库词返回 false，只震动不弹按钮
        guard let delegate, delegate.candidateBar(self, didLongPress: cell.index) else { return }
        deleteTargetIndex = cell.index
        showDeleteButton(below: cell)
    }

    /// 在长按的候选项正下方弹「删除」按钮，2.4 秒无操作自动收起
    private func showDeleteButton(below cell: CandidateCell) {
        deleteAutoHideWork?.cancel()
        let work = DispatchWorkItem { [weak self] in self?.hideDeleteButton() }
        deleteAutoHideWork = work
        let cellRect = scrollView.convert(cell.frame, to: self)
        let width: CGFloat = 104
        let height: CGFloat = 32
        let x = min(max(cellRect.midX - width / 2, 4), bounds.maxX - width - 4)
        deleteButton.frame = CGRect(x: x, y: cellRect.maxY + 3, width: width, height: height)
        deleteButton.isHidden = false
        bringSubviewToFront(deleteButton)
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.4, execute: work)
    }

    private func hideDeleteButton() {
        deleteAutoHideWork?.cancel()
        deleteAutoHideWork = nil
        deleteTargetIndex = nil
        deleteButton.isHidden = true
    }

    @objc private func confirmDeleteTapped() {
        guard let index = deleteTargetIndex else { return }
        hideDeleteButton()
        delegate?.candidateBar(self, didConfirmDelete: index)
    }

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        if !deleteButton.isHidden { hideDeleteButton() }
        guard hasMore, !requestedMore else { return }
        let remaining = scrollView.contentSize.width - scrollView.contentOffset.x - scrollView.bounds.width
        if remaining < scrollView.bounds.width / 2 {
            requestedMore = true
            delegate?.candidateBarNeedsMore(self)
        }
    }
}

/// 手指按在候选上也能拖动滚动（UIScrollView 默认不取消 UIControl 上的触摸）
final class TouchCancellingScrollView: UIScrollView {
    override func touchesShouldCancel(in view: UIView) -> Bool {
        true
    }
}
