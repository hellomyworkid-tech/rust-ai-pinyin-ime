import UIKit

protocol T9CandidatePanelDelegate: AnyObject {
    func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectCandidateAt index: Int)
    func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectIdleWord word: String)
    func t9CandidatePanel(_ panel: T9CandidatePanelView, didSelectSyllable syllable: IMET9Syllable)
    func t9CandidatePanel(_ panel: T9CandidatePanelView, isTouchingCandidate: Bool)
    func t9CandidatePanel(_ panel: T9CandidatePanelView, isTouchingIdleWord: Bool)
    func t9CandidatePanelNeedsMoreCandidates(_ panel: T9CandidatePanelView)
    func t9CandidatePanelDidTouchDown(_ panel: T9CandidatePanelView)
}

/// iPhone Duo 展开态九宫格专用的常驻多行候选与联想面板（置于九宫格键区另一侧）：
/// - 最左侧窄竖栏：输入中展示当前聚焦位置的 T9 候选音节筛选列表（点选锁定/解锁），空闲时保持静默底条；
/// - 右侧多行网格：输入中展示 4 行可纵向滚动候选池（带 AI 标记与按需加载更多）；空闲时展示结合上文 Bigram 的下一词联想与高频起手词。
final class T9CandidatePanelView: UIView, UICollectionViewDataSource, UICollectionViewDelegateFlowLayout {
    enum Content: Equatable {
        case idle(words: [String])
        case composing(candidates: [IMECandidate], batch: Int, hasMore: Bool, syllables: [IMET9Syllable])
    }

    weak var delegate: T9CandidatePanelDelegate?

    private let syllableRail = T9SideRailView()
    private let railDivider = UIView()
    private let layout = UICollectionViewFlowLayout()
    private lazy var collectionView = UICollectionView(frame: .zero, collectionViewLayout: layout)

    private var content: Content = .idle(words: [])
    private var landscape = false
    private var requestedMore = false
    private var cellWidths: [CGFloat] = []
    private var packedWidth: CGFloat = 0
    /// 空闲态按下联想项时锁定的下标与词条，防止异步重排在按下与松手之间替换目标词
    private var idleTouch: (item: Int, word: String)?
    /// 空闲态按住期间暂存的后续 `.idle` 更新，松手后再应用
    private var deferredContent: (Content, Bool)?
    private lazy var use = CandidateListUse(isAwayFromStart: { [weak self] in
        guard let self, !self.isHidden else { return false }
        return self.collectionView.contentOffset.y > self.rowHeight / 2
    }, report: { [weak self] inUse in
        guard let self else { return }
        self.delegate?.t9CandidatePanel(self, isTouchingCandidate: inUse)
    })
    private var touchesIgnoredUntil: TimeInterval = 0

    override var isHidden: Bool {
        didSet { if isHidden, !oldValue { use.reset() } }
    }

    /// 选完词，候选的位置上马上换成联想词。紧跟着的一下多半是连点候选，不能多打一个词
    func ignoreTouchesAfterPick() {
        touchesIgnoredUntil = CACurrentMediaTime() + IdleToolbarView.touchLockout
    }

    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
        guard let hit = super.hitTest(point, with: event) else { return nil }
        return CACurrentMediaTime() < touchesIgnoredUntil ? self : hit
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = KeyboardTheme.t9PanelBackground
        layer.cornerRadius = 10
        layer.cornerCurve = .continuous
        clipsToBounds = true
        layer.borderWidth = 1.0 / max(1.0, traitCollection.displayScale)
        updateBorderColor()

        syllableRail.isEmbedded = true
        syllableRail.onTouchDown = { [weak self] in
            guard let self else { return }
            self.delegate?.t9CandidatePanelDidTouchDown(self)
        }
        syllableRail.onSelectSyllable = { [weak self] option in
            guard let self else { return }
            self.delegate?.t9CandidatePanel(self, didSelectSyllable: option)
        }
        addSubview(syllableRail)

        railDivider.backgroundColor = KeyboardTheme.separator
        railDivider.isUserInteractionEnabled = false
        addSubview(railDivider)

        layout.minimumInteritemSpacing = 0
        layout.minimumLineSpacing = 0
        collectionView.backgroundColor = .clear
        collectionView.dataSource = self
        collectionView.delegate = self
        collectionView.alwaysBounceVertical = true
        collectionView.showsVerticalScrollIndicator = false
        collectionView.delaysContentTouches = false
        collectionView.hideEdgeEffects()
        collectionView.register(CandidateGridCell.self, forCellWithReuseIdentifier: CandidateGridCell.reuseIdentifier)
        addSubview(collectionView)

        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.updateBorderColor()
        }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func apply(_ newContent: Content, landscape newLandscape: Bool) {
        if idleTouch != nil, case .idle = newContent {
            deferredContent = (newContent, newLandscape)
            return
        }
        deferredContent = nil
        requestedMore = false
        guard newContent != content || newLandscape != landscape else { return }
        let shouldResetScroll: Bool
        switch (content, newContent) {
        case (.composing(let oldCands, let oldBatch, _, _), .composing(let newCands, let newBatch, _, _)):
            shouldResetScroll = oldBatch != newBatch || oldCands.first != newCands.first
        case (.idle(let oldWords), .idle(let newWords)):
            shouldResetScroll = oldWords.first != newWords.first
        default:
            shouldResetScroll = true
        }
        content = newContent
        landscape = newLandscape

        switch newContent {
        case .idle:
            syllableRail.apply(.empty, landscape: newLandscape)
        case .composing(_, _, _, let syllables):
            syllableRail.apply(syllables.isEmpty ? .empty : .syllables(syllables), landscape: newLandscape)
        }
        pack()
        collectionView.reloadData()
        if shouldResetScroll { use.restart(collectionView) }
    }

    private func updateBorderColor() {
        layer.borderColor = KeyboardTheme.separator.resolvedColor(with: traitCollection).cgColor
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let hairline = 1.0 / max(1.0, traitCollection.displayScale)
        layer.borderWidth = hairline
        let railWidth = min(58, max(44, floor(bounds.width * 0.145)))
        syllableRail.frame = CGRect(x: 0, y: 0, width: railWidth, height: bounds.height)
        railDivider.frame = CGRect(x: railWidth, y: 0, width: hairline, height: bounds.height)
        let gridX = railWidth + hairline
        let gridFrame = CGRect(x: gridX, y: 0, width: max(0, bounds.width - gridX), height: bounds.height)
        if collectionView.frame != gridFrame {
            collectionView.frame = gridFrame
            pack()
            layout.invalidateLayout()
        }
    }

    private var columnCount: Int {
        collectionView.bounds.width >= 320 ? 5 : 4
    }

    private var rowHeight: CGFloat {
        let h = collectionView.bounds.height
        guard h > 0 else { return landscape ? 38 : 48 }
        return max(36, floor(h / 4.0))
    }

    private func pack() {
        let available = collectionView.bounds.width
        packedWidth = available
        guard available > 0 else {
            cellWidths = []
            return
        }
        let cols = columnCount
        let unit = available / CGFloat(cols)
        let needed: [CGFloat]
        switch content {
        case .idle(let words):
            let font = UIFont.systemFont(ofSize: landscape ? 15 : 17, weight: .regular)
            needed = words.map { word in
                ceil((word as NSString).size(withAttributes: [.font: font]).width) + 18
            }
        case .composing(let candidates, _, _, _):
            needed = candidates.map { CandidateCell.width(for: $0, isFirst: true, landscape: landscape) }
        }
        let spans = GridPacking.spans(neededWidths: needed, unit: unit, columns: cols)
        cellWidths = spans.map { floor(CGFloat($0) * unit) }
    }

    private var itemCount: Int {
        switch content {
        case .idle(let words): return words.count
        case .composing(let candidates, _, _, _): return candidates.count
        }
    }

    // MARK: - UICollectionView

    func collectionView(_ collectionView: UICollectionView, numberOfItemsInSection section: Int) -> Int {
        itemCount
    }

    func collectionView(_ collectionView: UICollectionView, cellForItemAt indexPath: IndexPath) -> UICollectionViewCell {
        let cell = collectionView.dequeueReusableCell(withReuseIdentifier: CandidateGridCell.reuseIdentifier, for: indexPath)
        if let gridCell = cell as? CandidateGridCell {
            switch content {
            case .idle(let words):
                if indexPath.item < words.count {
                    gridCell.configureWord(words[indexPath.item], landscape: landscape)
                }
            case .composing(let candidates, _, _, _):
                if indexPath.item < candidates.count {
                    gridCell.configure(candidates[indexPath.item], isFirst: indexPath.item == 0, landscape: landscape)
                }
            }
        }
        return cell
    }

    func collectionView(_ collectionView: UICollectionView, layout collectionViewLayout: UICollectionViewLayout,
                        sizeForItemAt indexPath: IndexPath) -> CGSize {
        if packedWidth != collectionView.bounds.width || cellWidths.count != itemCount {
            pack()
        }
        let width = indexPath.item < cellWidths.count ? cellWidths[indexPath.item] : collectionView.bounds.width
        return CGSize(width: max(1, width), height: rowHeight)
    }

    func collectionView(_ collectionView: UICollectionView, didSelectItemAt indexPath: IndexPath) {
        if let touch = idleTouch {
            guard touch.item == indexPath.item else { return }
            if case .idle = content {
                delegate?.t9CandidatePanel(self, didSelectIdleWord: touch.word)
            }
            return
        }
        switch content {
        case .idle(let words):
            guard indexPath.item < words.count else { return }
            delegate?.t9CandidatePanel(self, didSelectIdleWord: words[indexPath.item])
        case .composing(let candidates, _, _, _):
            guard indexPath.item < candidates.count else { return }
            delegate?.t9CandidatePanel(self, didSelectCandidateAt: indexPath.item)
        }
    }

    func collectionView(_ collectionView: UICollectionView, didHighlightItemAt indexPath: IndexPath) {
        delegate?.t9CandidatePanelDidTouchDown(self)
        switch content {
        case .composing:
            use.press()
        case .idle(let words):
            guard idleTouch == nil, indexPath.item < words.count else { return }
            idleTouch = (indexPath.item, words[indexPath.item])
            delegate?.t9CandidatePanel(self, isTouchingIdleWord: true)
        }
    }

    func collectionView(_ collectionView: UICollectionView, didUnhighlightItemAt indexPath: IndexPath) {
        // 取消高亮发生在 didSelect 之前，晚一拍再松开，保证选词先于压着的 AI 刷新
        if case .composing = content { use.releaseLater() }
        if idleTouch?.item == indexPath.item {
            DispatchQueue.main.async { [weak self] in
                guard let self, self.idleTouch?.item == indexPath.item else { return }
                self.idleTouch = nil
                self.delegate?.t9CandidatePanel(self, isTouchingIdleWord: false)
                if let (pendingContent, pendingLandscape) = self.deferredContent {
                    self.deferredContent = nil
                    self.apply(pendingContent, landscape: pendingLandscape)
                }
            }
        }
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

    func collectionView(_ collectionView: UICollectionView, willDisplay cell: UICollectionViewCell,
                        forItemAt indexPath: IndexPath) {
        guard case .composing(let candidates, _, let hasMore, _) = content,
              hasMore,
              !requestedMore,
              indexPath.item >= candidates.count - columnCount else { return }
        requestedMore = true
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.delegate?.t9CandidatePanelNeedsMoreCandidates(self)
        }
    }
}
