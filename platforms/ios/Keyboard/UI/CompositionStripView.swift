import UIKit

protocol CompositionStripDelegate: AnyObject {
    func compositionStrip(_ strip: CompositionStripView, didTapSyllable index: Int, anchorX: CGFloat)
}

/// 候选栏上方的音节栏：按音节显示拼音，点哪个音节光标就移到哪；
/// 当前音节高亮，已选定的音节和整句预览里选定的字用强调色。
final class CompositionStripView: UIView, UIScrollViewDelegate {
    weak var delegate: CompositionStripDelegate?

    private let scrollView = TouchCancellingScrollView()
    private var chips: [SyllableChip] = []
    private let sentenceLabel = UILabel()
    private var model: CompositionModel?
    private var landscape = false
    private var prominent = false
    /// 编码字号设置（竖屏 pt，默认 14）
    private var fontSize = IMESettings.defaultSyllableFontSize
    private var alignedHighlight: Set<Int> = []
    /// 候选栏算好的音节栅格宽度：非空时用它替代字母自然宽，保证与词块行逐列对齐
    private var widthOverride: [CGFloat] = []
    /// 编码行被用户横向拖动时把位置同步给候选栏
    var onScroll: ((CGFloat) -> Void)?
    private var isSyncingOffset = false

    /// 由控制器把候选栏的滚动位置同步过来，不反向再打回编码行
    func setScrollOffset(_ x: CGFloat) {
        guard !isSyncingOffset else { return }
        isSyncingOffset = true
        scrollView.contentOffset.x = x
        isSyncingOffset = false
    }

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        // 不能只认 isDragging：抬手后的惯性滚动同样会改 contentOffset，
        // 不同步就会让编码行与候选行在快速滑动后错开。isSyncingOffset 已挡住回环。
        guard !isSyncingOffset else { return }
        onScroll?(scrollView.contentOffset.x)
    }

    /// 候选栏回写的最低列宽；变化时只重排 chip 位置，不动模型与高亮
    func applySyllableWidths(_ widths: [CGFloat]) {
        guard widthOverride != widths else { return }
        widthOverride = widths
        layoutContent()
    }

    /// 整句星语模式下词块行已经展示整句，音节行右侧的这句灰色预览就冗余了，藏掉省空间
    var showsSentence = true {
        didSet { if showsSentence != oldValue { layoutContent() } }
    }

    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        scrollView.showsHorizontalScrollIndicator = false
        scrollView.alwaysBounceHorizontal = false
        scrollView.delaysContentTouches = false
        scrollView.delegate = self
        scrollView.hideEdgeEffects()
        addSubview(scrollView)
        sentenceLabel.isAccessibilityElement = true
        scrollView.addSubview(sentenceLabel)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    /// 编码字号变化：清掉旧的列宽覆盖并按新字号重排（列宽会重新回写给词块行）
    func setFontSize(_ size: Int) {
        guard size != fontSize else { return }
        fontSize = size
        widthOverride = []
        layoutContent()
        setNeedsLayout()
    }

    func show(_ newModel: CompositionModel, landscape newLandscape: Bool, prominent newProminent: Bool = false) {
        let modelChanged = newModel != model
        guard modelChanged || newLandscape != landscape || newProminent != prominent else { return }
        if modelChanged { highlightSyllables(nil) }
        model = newModel
        landscape = newLandscape
        prominent = newProminent
        layoutContent()
    }

    /// 音节 chip 的实际宽度，交给词块行按覆盖音节对齐；只返回当前可见的音节。
    /// 用紧凑宽度：编码文字 + 4pt，避免同一词块内双拼字母被 +8pt 内边距撑宽。
    var alignedChipWidths: [CGFloat] {
        guard let model else { return [] }
        return chips.prefix(model.syllables.count).map(\.compactWidth)
    }

    /// 点词块时反查覆盖的音节并高亮；传 nil 清除
    func highlightSyllables(_ range: Range<Int>?) {
        let next = Set(range ?? 0..<0)
        guard next != alignedHighlight else { return }
        alignedHighlight = next
        for (i, chip) in chips.enumerated() {
            chip.alignedHighlight = alignedHighlight.contains(i)
        }
    }

    /// 点词块后把覆盖的首个音节滚进视野，与词块行的同步滚动配合
    func ensureVisibleSyllable(_ index: Int) {
        guard chips.indices.contains(index), !chips[index].isHidden else { return }
        let frame = chips[index].frame
        let visible = scrollView.bounds.width
        let maxOffset = max(0, scrollView.contentSize.width - visible)
        let target = max(0, min(frame.midX - visible / 2, maxOffset))
        scrollView.contentOffset.x = target
        onScroll?(target)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let frame = bounds.insetBy(dx: horizontalInset, dy: 0)
        if scrollView.frame != frame {
            scrollView.frame = frame
            layoutContent()
        }
    }

    /// 实际编码字号：竖屏直接用设置值，横屏沿用 0.85 比例；九宫格展开态保持原有放大比例
    private var resolvedFontSize: CGFloat {
        let base = CGFloat(fontSize)
        if prominent {
            return base * (landscape ? 1.0 : 16.5 / 14.0)
        }
        return base * (landscape ? 0.85 : 1.0)
    }

    private var font: UIFont {
        .systemFont(ofSize: resolvedFontSize, weight: .regular)
    }

    private func layoutContent() {
        guard let model else { return }
        let syllables = model.syllables
        while chips.count < syllables.count {
            let chip = SyllableChip()
            chip.addTarget(self, action: #selector(chipTapped(_:)), for: .touchUpInside)
            scrollView.addSubview(chip)
            chips.append(chip)
        }
        let height = scrollView.bounds.height
        var x: CGFloat = 8
        var focusFrame: CGRect?
        // 九宫格展开时音节条放大居中；普通模式保持与候选词块行等高，便于逐列对齐
        let prominentCap = ceil(resolvedFontSize * 1.9)
        let chipHeight = prominent ? min(prominentCap, max(1, height - 10)) : max(1, height - 2)
        let chipY = prominent ? floor((height - chipHeight) / 2) : 1
        for (i, chip) in chips.enumerated() {
            guard i < syllables.count else {
                chip.isHidden = true
                continue
            }
            let syllable = syllables[i]
            chip.isHidden = false
            chip.configure(syllable, index: i, font: font)
            // 候选栏回写的栅格已经是「紧凑编码宽 vs 词块摊分宽」取大者，直接用它，
            // 不要再 max(natural:+8)：否则同一词块内几个双拼编码又被 +8pt 撑开。
            let natural = chip.compactWidth
            let width = i < widthOverride.count ? max(natural, widthOverride[i]) : natural
            chip.frame = CGRect(x: x, y: chipY, width: width, height: chipHeight)
            if i == model.scrollFocusIndex { focusFrame = chip.frame }
            // 星语整句栅格对齐态（widthOverride 非空）使用与词块行一致的 2pt 间距，保持逐列对齐
            let gap: CGFloat = prominent ? 3 : (widthOverride.isEmpty ? 1 : NovaChipMetrics.alignedBlockGap)
            x += width + gap
        }

        // 整句预览：选定的字用强调色，其余灰色。整句星语模式下由词块行承担，这里不显示
        let sentenceVisible = showsSentence && !model.sentence.isEmpty
        if sentenceVisible {
            let sentence = NSMutableAttributedString()
            for part in model.sentence {
                let color = part.pinned ? KeyboardTheme.pinnedText : KeyboardTheme.secondaryText
                sentence.append(NSAttributedString(string: part.text, attributes: [.font: font, .foregroundColor: color]))
            }
            sentenceLabel.attributedText = sentence
            sentenceLabel.accessibilityLabel = "整句预览：" + sentence.string
            let sentenceWidth = ceil(sentence.size().width)
            sentenceLabel.frame = CGRect(x: x + 10, y: 0, width: sentenceWidth, height: height)
        }
        sentenceLabel.isHidden = !sentenceVisible
        let contentWidth = sentenceVisible
            ? x + 10 + ceil(sentenceLabel.attributedText?.size().width ?? 0) + 8
            : x + 8
        scrollView.contentSize = CGSize(width: contentWidth, height: height)

        // 让当前选中或正在句中改写的音节露出来；在句尾正常输入时停在末尾（刚打的字母处）
        let visible = scrollView.bounds.width
        let target = focusFrame.map { $0.midX - visible / 2 } ?? (x - visible + 8)
        let offset = max(0, min(target, max(0, contentWidth - visible)))
        scrollView.contentOffset.x = offset
        // 程序滚动（新输入跟到末尾 / 焦点音节居中）同样同步给候选词块行，两行保持逐列对齐
        onScroll?(offset)
    }

    /// 音节 chip 中心相对编码行自身的 X（扣除滚动偏移并计入左右 inset），供竖条备选栏对齐锚点
    private func syllableAnchorX(_ chip: SyllableChip) -> CGFloat {
        chip.frame.midX - scrollView.contentOffset.x + scrollView.frame.minX
    }

    @objc private func chipTapped(_ chip: SyllableChip) {
        delegate?.compositionStrip(self, didTapSyllable: chip.index,
                                   anchorX: syllableAnchorX(chip))
    }
}
