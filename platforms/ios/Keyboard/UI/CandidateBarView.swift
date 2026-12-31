import UIKit

protocol CandidateBarDelegate: AnyObject {
    func candidateBar(_ bar: CandidateBarView, didSelect index: Int)
    /// 候选栏正被用着 / 用完了（期间到达的 AI 结果先不刷新），见 CandidateListUse
    func candidateBar(_ bar: CandidateBarView, isTouching: Bool)
    /// 滑到了末尾，需要下一页
    func candidateBarNeedsMore(_ bar: CandidateBarView)
    func candidateBarDidToggleExpand(_ bar: CandidateBarView)
}

/// 横向滚动的候选栏，右侧是展开候选网格的按钮。候选格子复用。
final class CandidateBarView: UIView, UIScrollViewDelegate {
    weak var delegate: CandidateBarDelegate?

    private let scrollView: UIScrollView
    private let expandButton = UIButton(type: .system)
    private let expandSeparator = UIView()
    /// 展开网格时候选栏位置上的提示
    private let summaryLabel = UILabel()
    private var cells: [CandidateCell] = []
    private var candidates: [IMECandidate] = []
    private var batch = 0
    private var hasMore = false
    private var landscape = false
    private var requestedMore = false
    private lazy var use = CandidateListUse(isAwayFromStart: { [weak self] in
        // 第一个候选已经滑出去大半
        guard let self, !self.isHidden, let first = self.cells.first else { return false }
        return self.scrollView.contentOffset.x > first.frame.midX
    }, report: { [weak self] inUse in
        guard let self else { return }
        self.delegate?.candidateBar(self, isTouching: inUse)
    })

    static let expandButtonWidth: CGFloat = 44

    override var isHidden: Bool {
        didSet { if isHidden, !oldValue { use.reset() } }
    }

    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    override convenience init(frame: CGRect) {
        self.init(frame: frame, scrollView: TouchCancellingScrollView())
    }

    /// 测试里可以换上假的滚动区
    init(frame: CGRect, scrollView: UIScrollView) {
        self.scrollView = scrollView
        super.init(frame: frame)
        scrollView.showsHorizontalScrollIndicator = false
        scrollView.showsVerticalScrollIndicator = false
        scrollView.alwaysBounceHorizontal = true
        scrollView.delaysContentTouches = false
        scrollView.delegate = self
        addSubview(scrollView)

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
        setExpanded(false)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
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

    /// 显示候选。换了一批（见 InputController.candidateBatch），或者第一项变了，就滚回开头
    func show(_ newCandidates: [IMECandidate], batch newBatch: Int, hasMore newHasMore: Bool, landscape newLandscape: Bool) {
        hasMore = newHasMore
        requestedMore = false
        let restart = newBatch != batch || newCandidates.first != candidates.first
        batch = newBatch
        if newCandidates != candidates || newLandscape != landscape {
            candidates = newCandidates
            landscape = newLandscape
            expandButton.isHidden = newCandidates.isEmpty
            expandSeparator.isHidden = newCandidates.isEmpty
            layoutCells()
        }
        if restart { use.restart(scrollView) }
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
            let width = CandidateCell.width(for: candidates[i], isFirst: isFirst, landscape: landscape)
            cell.isHidden = false
            cell.configure(candidates[i], index: i, isFirst: isFirst, landscape: landscape)
            cell.frame = CGRect(x: x, y: 0, width: width, height: height)
            x += width
        }
        scrollView.contentSize = CGSize(width: x + 4, height: height)
    }

    @objc private func cellTouchDown(_ cell: CandidateCell) {
        use.press()
    }

    @objc private func cellTouchUpInside(_ cell: CandidateCell) {
        // 先选，再松开：压着的 AI 刷新不能抢在选词之前改掉下标
        delegate?.candidateBar(self, didSelect: cell.index)
        use.release()
    }

    @objc private func cellTouchEnded(_ cell: CandidateCell) {
        use.releaseLater()
    }

    func scrollViewWillBeginDragging(_ scrollView: UIScrollView) {
        use.beginScrolling()
    }

    func scrollViewDidEndDragging(_ scrollView: UIScrollView, willDecelerate decelerate: Bool) {
        if !decelerate { use.endScrolling() }
    }

    func scrollViewDidEndDecelerating(_ scrollView: UIScrollView) {
        use.endScrolling()
    }

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        guard hasMore, !requestedMore else { return }
        let remaining = scrollView.contentSize.width - scrollView.contentOffset.x - scrollView.bounds.width
        if remaining < scrollView.bounds.width / 2 {
            requestedMore = true
            delegate?.candidateBarNeedsMore(self)
        }
    }
}

/// 键盘里各种窄条共用的滚动区：
/// - 手指按在候选上也能拖动滚动（UIScrollView 默认不取消 UIControl 上的触摸）；
/// - 创建时就关掉系统的边缘模糊，用的地方不必各自记着关（空闲联想曾漏关，整行字都糊了）。
final class TouchCancellingScrollView: UIScrollView {
    override init(frame: CGRect) {
        super.init(frame: frame)
        hideEdgeEffects()
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func touchesShouldCancel(in view: UIView) -> Bool {
        true
    }
}
