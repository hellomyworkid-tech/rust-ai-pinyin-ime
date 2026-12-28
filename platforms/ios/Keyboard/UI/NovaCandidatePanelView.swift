import UIKit

/// 星语整句候选的词块行。候选行高度不变，词块横向滚动；点词块把该块的备选交给浮层。
protocol NovaCandidatePanelDelegate: AnyObject {
    func novaPanel(_ panel: NovaCandidatePanelView, didTapBlock index: Int, anchorX: CGFloat)
    /// 点音节局部候选（此时面板画的是候选表，不是整句词块）：下标即 pager 里的候选下标
    func novaPanel(_ panel: NovaCandidatePanelView, didSelectLocalCandidate index: Int)
    /// 点短词的内联备选：直接上屏该备选，不弹浮层
    func novaPanel(_ panel: NovaCandidatePanelView, didPickInlineAlternative index: Int)
    /// 长按词块：控制器震动并判断该词是不是个人记忆（只有个人记忆可删）。
    /// 返回 true 才在词块下方弹「删除」按钮让用户确认；系统词库词返回 false，只震动不弹。
    func novaPanel(_ panel: NovaCandidatePanelView, didLongPressBlock index: Int) -> Bool
    /// 用户在弹出的「删除」按钮上点了确认：真正删掉这个词块的个人记忆
    func novaPanel(_ panel: NovaCandidatePanelView, didConfirmDeleteBlock index: Int)
}

extension NovaCandidatePanelDelegate {
    func novaPanel(_ panel: NovaCandidatePanelView, didSelectLocalCandidate index: Int) {}
    func novaPanel(_ panel: NovaCandidatePanelView, didPickInlineAlternative index: Int) {}
    func novaPanel(_ panel: NovaCandidatePanelView, didLongPressBlock index: Int) -> Bool { false }
    func novaPanel(_ panel: NovaCandidatePanelView, didConfirmDeleteBlock index: Int) {}
}

/// 备选浮层：盖住音节行 + 候选行，键盘高度不变。点空白处收起，点格子选备选。
protocol NovaChoiceOverlayDelegate: AnyObject {
    func novaChoiceOverlay(_ overlay: NovaChoiceOverlayView, didPick alternativeIndex: Int,
                           candidateIndex: Int, blockIndex: Int)
    func novaChoiceOverlayDidDismiss(_ overlay: NovaChoiceOverlayView)
}

private func novaPercent(_ confidence: Float) -> String {
    String(format: "%.0f%%", max(0, min(1, confidence)) * 100)
}

/// 星语词块与备选按钮共用的宽度规则。
/// 宽度只由「文字宽度 / 百分比宽度」里较大的那个加左右各 5pt 决定；
/// 原来词块用 max(42, …) 兜底，单字被撑到 42pt，左右各空 12pt，
/// 而两字词组按内容算只有 5pt，看起来单字边距明显偏宽。
/// 这里只保留一个防空文本塌缩的小下限，不再给单字额外留白。
enum NovaChipMetrics {
    /// 整句长词块行（与音节栅格对齐）里相邻词块之间的水平间距。
    /// 编码行音节栅格使用同一间距，两行才能逐列对齐。
    static let alignedBlockGap: CGFloat = 2

    static func width(text: String, share: String, font: UIFont, shareFont: UIFont,
                      horizontalPadding: CGFloat = 10, minimum: CGFloat = 32) -> CGFloat {
        let textWidth = (text as NSString).size(withAttributes: [.font: font]).width
        let shareWidth = (share as NSString).size(withAttributes: [.font: shareFont]).width
        return max(minimum, ceil(max(textWidth, shareWidth)) + horizontalPadding)
    }

    /// 星语整句模式下短词内联备选的显示条件：整句只有一个词块、1-4 字、该词长合计数量 > 1、至少 1 个备选即内联。
    /// 注意：经典候选栏 `CandidateCell.showsInlineAlternatives` 仍保持「2-3 个备选」口径，两者不再共用条件。
    static func showsInlineAlternatives(block: IMECandidateBlock, blockCount: Int,
                                        settings: IMESettings = IMESettings()) -> Bool {
        guard blockCount == 1 else { return false }
        return inlineAlternativeLimit(forTextLength: block.text.count, settings: settings) > 0
            && !block.alternatives.isEmpty
    }

    /// 星语整句模式某词长的内联显示合计数量（首选 + 备选，默认单字 8 / 双字 7 / 三字 5 / 四字 4），
    /// 可在快捷设置「内联数量」页调节；其它长度返回 0（不内联）。
    static func inlineAlternativeTotal(forTextLength count: Int,
                                       settings: IMESettings = IMESettings()) -> Int {
        switch count {
        case 1: return settings.novaInlineSingleTotal
        case 2: return settings.novaInlineDoubleTotal
        case 3: return settings.novaInlineTripleTotal
        case 4: return settings.novaInlineQuadTotal
        default: return 0
        }
    }

    /// 星语整句模式内联常显的备选上限（不含首选）= 合计数量 - 1。
    /// 合计设为 1 时上限为 0（该词长不内联）；其它长度返回 0（不内联）。
    static func inlineAlternativeLimit(forTextLength count: Int,
                                       settings: IMESettings = IMESettings()) -> Int {
        let total = inlineAlternativeTotal(forTextLength: count, settings: settings)
        return max(0, total - 1)
    }
}

/// 音节 ↔ 词块映射。引擎保证 1 音节 = 生成句里的 1 个汉字，词块的 start/end 是字符下标，
/// 因此 syllable i 落在 start <= i < end 的词块里；这里只做 UI 对齐，不改引擎数据。
struct NovaBlockAlignment {
    struct Covered {
        let start: Int
        let end: Int
    }

    private let covered: [Covered]
    private let syllableToBlock: [Int?]

    init(blocks: [IMECandidateBlock], syllableCount: Int) {
        var ranges: [Covered] = []
        var map = Array<Int?>(repeating: nil, count: syllableCount)
        for (i, block) in blocks.enumerated() {
            let s = max(0, block.start)
            let e = min(max(s, block.end), syllableCount)
            ranges.append(Covered(start: s, end: e))
            guard e > s else { continue }
            for ch in s..<e where ch < map.count { map[ch] = i }
        }
        covered = ranges
        syllableToBlock = map
    }

    func block(forSyllable syllable: Int) -> Int? {
        guard syllable >= 0, syllable < syllableToBlock.count else { return nil }
        return syllableToBlock[syllable]
    }

    func syllables(forBlock block: Int) -> Range<Int>? {
        guard block >= 0, block < covered.count else { return nil }
        let r = covered[block]
        return r.start < r.end ? r.start..<r.end : nil
    }
}

final class NovaChip: UIControl {
    let textLabel = UILabel()
    let shareLabel = UILabel()
    /// 局部音节选词时没有模型置信度，隐藏百分数，只留候选文字
    var showsShare = true

    override init(frame: CGRect) {
        super.init(frame: frame)
        isMultipleTouchEnabled = true
        layer.cornerRadius = 6
        layer.borderWidth = 0.5
        layer.borderColor = KeyboardTheme.separator.cgColor
        textLabel.textAlignment = .center
        shareLabel.textAlignment = .center
        // 对齐音节栅格后单音节块约 25pt，"100%" 在 10pt 下略超宽，允许百分数自适应缩小
        shareLabel.adjustsFontSizeToFitWidth = true
        shareLabel.minimumScaleFactor = 0.65
        addSubview(textLabel)
        addSubview(shareLabel)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    func configure(_ block: IMECandidateBlock, font: UIFont, shareFont: UIFont,
                   forceFocus: Bool = false) {
        textLabel.text = block.text
        textLabel.font = font
        shareLabel.text = novaPercent(block.confidence)
        shareLabel.font = shareFont
        // 照 Windows 端 cand_ui.rs 的 nova_block_color + theme.cc：pinned→绿、corrected→紫、
        // uncertain→橙、普通→蓝；focused 单独用黄底黑字（不改语义色，只覆盖绘制底色）。
        // 饱和底色配白字（nova_chip_text），share 是白字半透明，不再是深灰。
        let focused = block.focused || forceFocus
        let fg = focused ? KeyboardTheme.novaFocusText : KeyboardTheme.novaChipText
        textLabel.textColor = fg
        shareLabel.textColor = fg.withAlphaComponent(0.8)
        if focused {
            backgroundColor = KeyboardTheme.novaFocusFill
        } else if block.pinned {
            backgroundColor = KeyboardTheme.novaGreen
        } else if block.corrected {
            backgroundColor = KeyboardTheme.novaPurple
        } else if block.uncertain {
            backgroundColor = KeyboardTheme.novaOrange
        } else {
            backgroundColor = KeyboardTheme.novaBlue
        }
        // 饱和底色不需要描边；focus 用同色边避免毛边
        layer.borderColor = backgroundColor?.cgColor
        accessibilityLabel = showsShare
            ? "\(block.text)，置信度 \(novaPercent(block.confidence))"
            : block.text
        setNeedsLayout()
    }

    static func preferredWidth(for block: IMECandidateBlock, font: UIFont, shareFont: UIFont,
                               showsShare: Bool = true) -> CGFloat {
        // 概率挪到词块下方第二行（词块加高），宽度只由文字决定，不再为百分比预留横向空间。
        // 否则百分比会把单字块撑到 30pt+，同一词块内几个编码字母也跟着被撑开。
        NovaChipMetrics.width(text: block.text, share: "", font: font, shareFont: shareFont)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let h = bounds.height
        // 概率固定占下方第二行，紧贴候选文字（间距 0）；整组垂直居中。
        // 文字 label 的 lineHeight 自带下行留白，再叠间距会让文字与概率看着离得远、词块显得高。
        let textHeight = ceil(textLabel.font.lineHeight)
        let shareHeight = ceil(shareLabel.font.lineHeight)
        let gap: CGFloat = 0
        let showShare = showsShare && h >= textHeight + gap + shareHeight
        if showShare {
            let top = max(0, (h - (textHeight + gap + shareHeight)) / 2)
            textLabel.frame = CGRect(x: 3, y: top, width: bounds.width - 6, height: textHeight)
            shareLabel.frame = CGRect(x: 3, y: top + textHeight + gap,
                                      width: bounds.width - 6, height: shareHeight)
        } else {
            textLabel.frame = CGRect(x: 3, y: 0, width: bounds.width - 6, height: h)
        }
        shareLabel.isHidden = !showShare
    }
}

final class NovaCandidatePanelView: UIView, UIScrollViewDelegate {
    weak var delegate: NovaCandidatePanelDelegate?

    private let scroll = TouchCancellingScrollView()
    private var chips: [NovaChip] = []
    /// 短词内联备选按钮：紧跟词块行，点一下直接上屏，不弹浮层
    private var inlineAltButtons: [UIButton] = []
    /// 首选与内联备选之间的灰色竖条（不是全角字符，避免字体差异）
    private let inlineSeparator = UIView()
    private var inlineAlternatives: [IMECandidateAlternative] = []
    private var blocks: [IMECandidateBlock] = []
    /// 点音节改字时面板改画候选文字表（不是首选整句的词块）
    private var localCandidateTexts: [String]?
    private var landscape = false
    private var fontScale: CGFloat = 1
    /// 是否显示模型概率（置信度百分比），由设置 `showCandidateProbability` 控制
    private var showsConfidence = true
    private var openedBlock: Int?
    /// 音节 ↔ 词块映射：词块宽度按覆盖的音节 chip 宽度对齐
    private var alignment = NovaBlockAlignment(blocks: [], syllableCount: 0)
    private var syllableWidths: [CGFloat] = []
    /// 点音节时临时高亮对应词块；引擎自己的 focused 仍然优先
    private var alignedFocusBlock: Int?
    /// 扇形滑格预览：把某个词块临时显示成备选文字（只改显示，不落库）
    private var previewBlock: Int?
    private var previewText: String?
    /// 按候选内容补足后的音节栅格宽度，回写给编码行使两行共用同一套列宽
    private var resolvedSyllableWidths: [CGFloat] = []
    var onSyllableWidthsChanged: (([CGFloat]) -> Void)?
    /// 候选栏被用户横向拖动时通知控制器，同步编码行的滚动位置
    var onScroll: ((CGFloat) -> Void)?
    /// 长按词块后弹出的「删除」确认按钮（盖在按键区上方）。系统词库词不弹。
    private let deleteButton = UIButton(type: .system)
    private var deleteTargetBlock: Int?
    private var deleteAutoHideWork: DispatchWorkItem?
    private var isSyncingOffset = false
    /// 内容/列宽变化后需要重新计算滚动位置（长整句自动跟到末尾、焦点块居中）
    private var pendingAutoFollow = false
    private var hasLaidOut = false

    /// 由控制器把编码行的滚动位置同步过来，不反向再打回候选栏
    func setScrollOffset(_ x: CGFloat) {
        guard !isSyncingOffset else { return }
        // 点音节改字时面板画的是该音节的候选表，与整句音节栅格无关，不跟随编码行滚动
        guard localCandidateTexts == nil else { return }
        isSyncingOffset = true
        scroll.contentOffset.x = x
        isSyncingOffset = false
    }

    /// 程序设置滚动位置；`notify` 为 true 时把新位置同步给编码行（自动跟随/焦点滚动用）
    private func applyScrollOffset(_ x: CGFloat, notify: Bool) {
        isSyncingOffset = true
        scroll.contentOffset.x = x
        isSyncingOffset = false
        if notify { onScroll?(x) }
    }

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        // 抬手后的惯性滚动同样会改 contentOffset，只认 isDragging 会让两行在快滑后错开。
        guard !isSyncingOffset else { return }
        onScroll?(scrollView.contentOffset.x)
    }

    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .clear
        scroll.showsHorizontalScrollIndicator = false
        scroll.alwaysBounceHorizontal = true
        scroll.delaysContentTouches = false
        scroll.delegate = self
        scroll.hideEdgeEffects()
        addSubview(scroll)
        // 首选与内联备选之间的灰色竖条：固定 3pt 宽、圆角，视觉上贴住首选块右侧
        inlineSeparator.backgroundColor = KeyboardTheme.novaShareText
        inlineSeparator.layer.cornerRadius = 1.5
        inlineSeparator.isHidden = true
        scroll.addSubview(inlineSeparator)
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
        isMultipleTouchEnabled = true
    }

    /// 删除按钮伸出候选栏 bounds 下方（盖在按键区上方），UIKit 命中测试会先用父视图 bounds
    /// 裁剪掉子视图，导致点击穿到下面的字母键；这里显式放行删除按钮。
    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
        if !deleteButton.isHidden, deleteButton.frame.contains(point) {
            return deleteButton
        }
        return super.hitTest(point, with: event)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    /// 候选词字号设置（竖屏 pt，基准 20）→ 缩放系数
    static func fontScale(forCandidateFontSize size: Int) -> CGFloat {
        CGFloat(size) / CGFloat(IMESettings.defaultCandidateFontSize)
    }

    /// 星语候选词实际字号，与经典候选 `CandidateCell.font` 完全一致：
    /// 竖屏 = 设置值（fontScale × 20）、横屏 = 设置值 × 0.85（fontScale × 17）。
    /// 由设置值统一决定，两种候选样式不再有各自的基准字号。
    static func candidateFontPointSize(fontScale: CGFloat, landscape: Bool) -> CGFloat {
        fontScale * (landscape ? 17 : 20)
    }

    func setFontScale(_ scale: CGFloat) {
        guard scale != fontScale else { return }
        fontScale = scale
        setNeedsLayout()
    }

    /// 候选概率显示开关：关掉后词块与备选只留文字、不再为百分比留宽
    func setShowsConfidence(_ shows: Bool) {
        guard shows != showsConfidence else { return }
        showsConfidence = shows
        setNeedsLayout()
    }

    /// `openedBlock` 是正在展开备选的词块下标；同一次 render 里保留它，避免点开后立刻被重绘关掉
    /// `inlineAlts` 是首个词块要内联显示的短词备选：只在单块短词、有备选时由控制器按词长截断后传入。
    func show(_ newBlocks: [IMECandidateBlock], landscape newLandscape: Bool, openedBlock: Int?,
              alignment newAlignment: NovaBlockAlignment? = nil,
              syllableWidths newWidths: [CGFloat] = [],
              inlineAlts: [IMECandidateAlternative] = []) {
        let changed = localCandidateTexts != nil || blocks != newBlocks || landscape != newLandscape
            || openedBlock != self.openedBlock
            || syllableWidths != newWidths
            || inlineAlternatives != inlineAlts
            || (previewBlock != nil && previewBlock != openedBlock)
        // 整句内容变化（打字、换候选、旋转等）时重新跟随滚动；仅展开/收起某个词块的备选
        // （openedBlock 单独变化）或编码列宽微调时保持当前滚动位置，不打断用户。
        let follow = localCandidateTexts != nil || blocks != newBlocks || landscape != newLandscape
            || inlineAlternatives != inlineAlts
        localCandidateTexts = nil
        blocks = newBlocks
        landscape = newLandscape
        self.openedBlock = openedBlock
        alignment = newAlignment ?? NovaBlockAlignment(blocks: newBlocks, syllableCount: 0)
        syllableWidths = newWidths
        inlineAlternatives = inlineAlts
        if previewBlock != nil && previewBlock != openedBlock {
            previewBlock = nil
            previewText = nil
        }
        if changed { hideDeleteButton() }
        if follow { pendingAutoFollow = true }
        if changed { setNeedsLayout() }
    }

    /// 点音节改字时显示整张候选表：无百分数、点格按 pager 下标选词。
    func showLocalCandidates(_ texts: [String], landscape newLandscape: Bool) {
        let changed = localCandidateTexts != texts || landscape != newLandscape
        localCandidateTexts = texts
        blocks = []
        landscape = newLandscape
        alignment = NovaBlockAlignment(blocks: [], syllableCount: 0)
        syllableWidths = []
        alignedFocusBlock = nil
        openedBlock = nil
        previewBlock = nil
        previewText = nil
        inlineAlternatives = []
        if changed {
            hideDeleteButton()
            pendingAutoFollow = true
            setNeedsLayout()
        }
    }

    /// 扇形候选态滑格预览：把某个词块临时显示成备选文字（只改显示，不落库）；nil 还原
    func preview(block: Int?, text: String?) {
        guard previewBlock != block || previewText != text else { return }
        previewBlock = block
        previewText = text
        setNeedsLayout()
    }

    /// 点音节 → 临时高亮它所属的词块（引擎 focused 仍优先）
    func highlightBlock(forSyllable syllable: Int?) {
        let target = syllable.flatMap { alignment.block(forSyllable: $0) }
        guard alignedFocusBlock != target else { return }
        alignedFocusBlock = target
        setNeedsLayout()
    }

    /// 把词块滚到可视区；与音节行的自动跟随配合，焦点对始终可见
    func ensureVisibleBlock(_ index: Int) {
        guard chips.indices.contains(index), !chips[index].isHidden else { return }
        layoutIfNeeded()
        let frame = chips[index].frame
        let visible = scroll.bounds.width
        let maxOffset = max(0, scroll.contentSize.width - visible)
        let target = frame.midX - visible / 2
        applyScrollOffset(max(0, min(target, maxOffset)), notify: true)
    }

    func ensureVisibleBlock(forSyllable syllable: Int) {
        guard let block = alignment.block(forSyllable: syllable) else { return }
        ensureVisibleBlock(block)
    }

    /// 点词块时反查它覆盖的音节，供音节行高亮
    func coveredSyllables(forBlock block: Int) -> Range<Int>? {
        alignment.syllables(forBlock: block)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let inset = horizontalInset
        let frame = bounds.insetBy(dx: inset, dy: 0)
        if scroll.frame != frame { scroll.frame = frame }
        let count = localCandidateTexts?.count ?? blocks.count
        while chips.count < count {
            let chip = NovaChip()
            chip.addTarget(self, action: #selector(chipTapped(_:)), for: .touchUpInside)
            // 词块下滑也展开竖条备选栏（与点击词块同一路径，控制器按展开态 toggle 收起）
            let down = UISwipeGestureRecognizer(target: self, action: #selector(chipSwipedDown(_:)))
            down.direction = .down
            chip.addGestureRecognizer(down)
            // 长按删词：0.55 秒不动才算长按；手势成功后 UIControl 的触摸被取消，不会误选词块
            let longPress = UILongPressGestureRecognizer(target: self, action: #selector(chipLongPress(_:)))
            longPress.minimumPressDuration = 0.55
            chip.addGestureRecognizer(longPress)
            scroll.addSubview(chip)
            chips.append(chip)
        }
        // 内联备选按钮：按需创建，点一下直接上屏（不弹浮层）
        let inlineActive = localCandidateTexts == nil && openedBlock == nil && !inlineAlternatives.isEmpty
        while inlineAltButtons.count < inlineAlternatives.count {
            let button = UIButton(type: .system)
            button.addTarget(self, action: #selector(inlineAltTapped(_:)), for: .touchUpInside)
            scroll.addSubview(button)
            inlineAltButtons.append(button)
        }
        let rowHeight = max(1, bounds.height - 4)
        let font = UIFont.systemFont(
            ofSize: Self.candidateFontPointSize(fontScale: fontScale, landscape: landscape),
            weight: .medium)
        // 概率字号调小（竖屏基准 8pt / 横屏 7pt），降低词块整体高度，弱化数字干扰
        let shareBase: CGFloat = landscape ? 7 : 8
        let shareFont = UIFont.monospacedDigitSystemFont(ofSize: shareBase * fontScale, weight: .regular)
        // 短词内联备选时隐藏百分比（截图里首选"测试"只有文字），并走紧凑布局：
        // 备选按钮不对应任何音节，不能参与栅格对齐，否则编码行会被撑乱；短词一屏放得下。
        // 概率显示开关只影响百分比本身，不改变整句词块与编码行的栅格对齐。
        let isSentenceBlocks = localCandidateTexts == nil
        let blockMode = isSentenceBlocks && !inlineActive
        let shareVisible = showsConfidence && blockMode
        // 首选块（含内联备选态）始终按音节栅格对齐，与编码行逐列对齐；
        // 仅「竖条 + 备选排」排在栅格外、不参与对齐，避免三字短词内联时编码与候选错位。
        let alignedMode = isSentenceBlocks && !syllableWidths.isEmpty
        // 有音节宽度数据时整行按音节栅格对齐。关键：候选词宽度以「能显示下文字 + 百分比」为准，
        // 音节栅格反向补足到同样宽度——不能反过来把词块压成编码字母宽（双拼单音节仅约 25pt，
        // 汉字加百分比放不下，会被截成 ced... / …）。全拼字母多、双拼字母少，都由这个下限兜住。
        let gap: CGFloat = alignedMode ? NovaChipMetrics.alignedBlockGap : 3

        // 第一遍：算出每块的内容最小宽，并按覆盖关系把宽度需求摊回到音节栅格。
        // 一个块覆盖 N 个音节就分到 N 个音节上，栅格各列取 max(原编码宽, 摊到的内容宽)，
        // 两行用同一套栅格 → 起点、每列宽、块边界都一致，天然对齐。
        var chipWidths = [CGFloat]()
        for i in 0..<count {
            let shown = self.shownBlock(at: i)
            chipWidths.append(NovaChip.preferredWidth(for: shown, font: font, shareFont: shareFont,
                                                      showsShare: shareVisible))
        }
        var grid = syllableWidths
        if alignedMode {
            for (i, minWidth) in chipWidths.enumerated() {
                guard let range = alignment.syllables(forBlock: i),
                      range.upperBound <= grid.count, range.lowerBound < range.upperBound else { continue }
                let syllables = range.upperBound - range.lowerBound
                let perSyllable = minWidth / CGFloat(syllables)
                for s in range.lowerBound..<range.upperBound {
                    grid[s] = max(grid[s], perSyllable)
                }
            }
        }
        if grid != resolvedSyllableWidths {
            resolvedSyllableWidths = grid
            if alignedMode { onSyllableWidthsChanged?(grid) }
        }

        // 第二遍：按补足后的栅格摆放词块，块宽 = 覆盖音节宽之和 + 音节间隙数。
        var x: CGFloat = 8
        for (i, chip) in chips.enumerated() {
            guard i < count else {
                chip.isHidden = true
                continue
            }
            chip.isHidden = false
            let shown = self.shownBlock(at: i)
            chip.showsShare = shareVisible
            chip.configure(shown, font: font, shareFont: shareFont,
                           forceFocus: i == alignedFocusBlock)
            var width = chipWidths[i]
            if alignedMode, let range = alignment.syllables(forBlock: i),
               range.upperBound <= grid.count, range.lowerBound < range.upperBound {
                var aligned: CGFloat = 0
                for s in range.lowerBound..<range.upperBound { aligned += grid[s] }
                aligned += CGFloat(range.upperBound - range.lowerBound - 1) * NovaChipMetrics.alignedBlockGap
                width = max(width, aligned)
            }
            chip.frame = CGRect(x: x, y: 2, width: width, height: rowHeight)
            chip.layer.opacity = localCandidateTexts == nil && openedBlock != nil && openedBlock != i
                ? 0.55 : 1
            x += width + gap
        }

        // 短词内联备选（对齐截图）：首选词块后跟一条灰色竖条 + 若干灰底白字圆角备选块，
        // 与首选同高；点一下直接上屏，不弹浮层、不挡编码行。
        if inlineActive {
            inlineSeparator.isHidden = false
            let sepHeight = min(24, max(1, rowHeight - 8))
            inlineSeparator.frame = CGRect(x: x + 3, y: 2 + (rowHeight - sepHeight) / 2,
                                           width: 3, height: sepHeight)
            x = inlineSeparator.frame.maxX + 5
            for (i, button) in inlineAltButtons.enumerated() {
                guard i < inlineAlternatives.count else {
                    button.isHidden = true
                    continue
                }
                button.isHidden = false
                let alt = inlineAlternatives[i]
                button.tag = i
                button.setTitle(alt.text, for: .normal)
                button.titleLabel?.font = font
                button.tintColor = KeyboardTheme.novaChipText
                button.backgroundColor = KeyboardTheme.novaAltFill
                button.layer.cornerRadius = 6
                button.layer.cornerCurve = .continuous
                button.accessibilityLabel = "备选 \(i + 1)：\(alt.text)"
                // 与首选词块用同一套宽度规则（左右各 5pt、最小 32pt），边距一致
                let w = NovaChipMetrics.width(text: alt.text, share: "", font: font, shareFont: shareFont)
                button.frame = CGRect(x: x, y: 2, width: w, height: rowHeight)
                x += w + 3
            }
        } else {
            inlineSeparator.isHidden = true
            for button in inlineAltButtons { button.isHidden = true }
        }
        // 与编码行末尾留白一致（8pt），两行滚到末尾时偏移完全相同，列对齐不会错开
        scroll.contentSize = CGSize(width: max(scroll.bounds.width, x + 8),
                                    height: scroll.bounds.height)

        // 滚动跟随：长整句超出屏幕时自动往左滚到末尾，让最后一批候选词块始终可见；
        // 局部候选表 / 短词内联备选保持从最左侧开始显示（首选不被挤出屏幕）；
        // 有焦点词块时让它居中，与编码行跟随焦点音节保持同一偏移。
        // 首次布局也按当前内容摆到正确位置（初始即长句时直接显示末尾）
        if !hasLaidOut {
            hasLaidOut = true
            pendingAutoFollow = true
        }
        let visible = scroll.bounds.width
        let maxOffset = max(0, scroll.contentSize.width - visible)
        let drivesStripScroll = blockMode
        if pendingAutoFollow {
            pendingAutoFollow = false
            let focusIndex = blocks.firstIndex(where: { $0.focused }) ?? alignedFocusBlock
            let target: CGFloat
            if localCandidateTexts != nil || inlineActive {
                target = 0
            } else if openedBlock != nil {
                // 备选浮层打开时保持用户点选时的位置，不抢滚动
                target = scroll.contentOffset.x
            } else if let focusIndex, chips.indices.contains(focusIndex),
                      !chips[focusIndex].isHidden {
                target = chips[focusIndex].frame.midX - visible / 2
            } else {
                target = maxOffset
            }
            applyScrollOffset(max(0, min(target, maxOffset)), notify: drivesStripScroll)
        } else {
            let clamped = max(0, min(scroll.contentOffset.x, maxOffset))
            if clamped != scroll.contentOffset.x {
                applyScrollOffset(clamped, notify: drivesStripScroll)
            }
        }
    }

    @objc private func inlineAltTapped(_ button: UIButton) {
        guard inlineAlternatives.indices.contains(button.tag) else { return }
        delegate?.novaPanel(self, didPickInlineAlternative: button.tag)
    }

    /// 当前下标要显示的块（考虑局部候选表与扇形预览），布局两遍共用，避免重复构造。
    private func shownBlock(at i: Int) -> IMECandidateBlock {
        if let texts = localCandidateTexts, i < texts.count {
            let text = texts[i]
            return IMECandidateBlock(text: text, start: 0, end: text.count, confidence: 0,
                                     pinned: false, focused: false, corrected: false,
                                     uncertain: false, alternatives: [])
        }
        guard i < blocks.count else {
            return IMECandidateBlock(text: "", start: 0, end: 0, confidence: 0,
                                     pinned: false, focused: false, corrected: false,
                                     uncertain: false, alternatives: [])
        }
        let block = blocks[i]
        if i == previewBlock, let text = previewText {
            return IMECandidateBlock(text: text, start: block.start, end: block.end,
                                     confidence: block.confidence, pinned: block.pinned,
                                     focused: block.focused, corrected: block.corrected,
                                     uncertain: block.uncertain, alternatives: block.alternatives)
        }
        return block
    }

    /// 词块中心相对面板自身的 X（扣除滚动偏移并计入左右 inset），供竖条备选栏对齐锚点
    private func blockAnchorX(_ chip: NovaChip) -> CGFloat {
        chip.frame.midX - scroll.contentOffset.x + scroll.frame.minX
    }

    @objc private func chipTapped(_ chip: NovaChip) {
        guard let index = chips.firstIndex(of: chip) else { return }
        feedbackLight()
        if localCandidateTexts != nil {
            delegate?.novaPanel(self, didSelectLocalCandidate: index)
        } else if blocks.indices.contains(index) {
            delegate?.novaPanel(self, didTapBlock: index, anchorX: blockAnchorX(chip))
        }
    }

    @objc private func chipSwipedDown(_ gesture: UISwipeGestureRecognizer) {
        guard let chip = gesture.view as? NovaChip, let index = chips.firstIndex(of: chip) else { return }
        feedbackLight()
        if localCandidateTexts == nil && blocks.indices.contains(index) {
            delegate?.novaPanel(self, didTapBlock: index, anchorX: blockAnchorX(chip))
        }
    }

    @objc private func chipLongPress(_ gesture: UILongPressGestureRecognizer) {
        guard gesture.state == .began, let chip = gesture.view as? NovaChip,
              let index = chips.firstIndex(of: chip) else { return }
        // 只在整句词块行启用长按删词；点音节改字时的局部候选表不做
        guard localCandidateTexts == nil, blocks.indices.contains(index) else { return }
        hideDeleteButton()
        // 控制器负责震动 + 判断是不是个人记忆；系统词库词返回 false，只震动不弹按钮
        guard let delegate, delegate.novaPanel(self, didLongPressBlock: index) else { return }
        deleteTargetBlock = index
        showDeleteButton(below: chip)
    }

    /// 在长按的词块正下方弹「删除」按钮，2.4 秒无操作自动收起
    private func showDeleteButton(below chip: NovaChip) {
        deleteAutoHideWork?.cancel()
        let work = DispatchWorkItem { [weak self] in self?.hideDeleteButton() }
        deleteAutoHideWork = work
        let chipRect = scroll.convert(chip.frame, to: self)
        let width: CGFloat = 104
        let height: CGFloat = 32
        let x = min(max(chipRect.midX - width / 2, 4), bounds.maxX - width - 4)
        deleteButton.frame = CGRect(x: x, y: chipRect.maxY + 3, width: width, height: height)
        deleteButton.isHidden = false
        bringSubviewToFront(deleteButton)
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.4, execute: work)
    }

    private func hideDeleteButton() {
        deleteAutoHideWork?.cancel()
        deleteAutoHideWork = nil
        deleteTargetBlock = nil
        deleteButton.isHidden = true
    }

    @objc private func confirmDeleteTapped() {
        guard let index = deleteTargetBlock else { return }
        hideDeleteButton()
        delegate?.novaPanel(self, didConfirmDeleteBlock: index)
    }

    /// 面板自己不持有音频 / 触感对象，点词块的反馈由控制器统一给；这里只留扩展点避免 UIKit 警告
    private func feedbackLight() {}
}

final class NovaChoiceButton: UIControl {
    let textLabel = UILabel()
    let shareLabel = UILabel()
    /// 候选概率显示开关（关闭时隐藏百分比，只留文字）
    var showsShare = true

    override init(frame: CGRect) {
        super.init(frame: frame)
        // 与普通候选块同款圆角/描边，不再是大号卡片
        layer.cornerRadius = 6
        layer.borderWidth = 0.5
        layer.borderColor = KeyboardTheme.novaBlue.cgColor
        backgroundColor = KeyboardTheme.novaBlue
        textLabel.textAlignment = .center
        shareLabel.textAlignment = .center
        addSubview(textLabel)
        addSubview(shareLabel)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    func configure(_ alternative: IMECandidateAlternative, font: UIFont, shareFont: UIFont, selected: Bool) {
        textLabel.text = alternative.text
        textLabel.font = font
        shareLabel.text = novaPercent(alternative.confidence)
        shareLabel.font = shareFont
        // 照主词块行：普通蓝底白字，focus 黄底黑字，间距和边框也一致
        let fg = selected ? KeyboardTheme.novaFocusText : KeyboardTheme.novaChipText
        textLabel.textColor = fg
        shareLabel.textColor = fg.withAlphaComponent(0.8)
        backgroundColor = selected ? KeyboardTheme.novaFocusFill : KeyboardTheme.novaBlue
        layer.borderColor = backgroundColor?.cgColor
        accessibilityLabel = showsShare
            ? "\(alternative.text)，置信度 \(novaPercent(alternative.confidence))"
            : alternative.text
        setNeedsLayout()
    }

    static func preferredWidth(for alternative: IMECandidateAlternative, font: UIFont,
                               shareFont: UIFont, showsShare: Bool = true) -> CGFloat {
        // 与主词块一致：概率显示在下方第二行，宽度只按文字算。
        NovaChipMetrics.width(text: alternative.text, share: "", font: font, shareFont: shareFont)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let h = bounds.height
        // 与主词块一致：概率在文字下方第二行，紧贴文字（间距 0），整组垂直居中。
        let textHeight = ceil(textLabel.font.lineHeight)
        let shareHeight = ceil(shareLabel.font.lineHeight)
        let gap: CGFloat = 0
        let showShare = showsShare && h >= textHeight + gap + shareHeight
        if showShare {
            let top = max(0, (h - (textHeight + gap + shareHeight)) / 2)
            textLabel.frame = CGRect(x: 3, y: top, width: bounds.width - 6, height: textHeight)
            shareLabel.frame = CGRect(x: 3, y: top + textHeight + gap,
                                      width: bounds.width - 6, height: shareHeight)
        } else {
            textLabel.frame = CGRect(x: 3, y: 0, width: bounds.width - 6, height: h)
        }
        shareLabel.isHidden = !showShare
    }
}

final class NovaChoiceOverlayView: UIView, UIScrollViewDelegate {
    weak var delegate: NovaChoiceOverlayDelegate?

    private let dismissButton = UIButton(type: .custom)
    private let scroll = TouchCancellingScrollView()
    private var buttons: [NovaChoiceButton] = []
    private var alternatives: [IMECandidateAlternative] = []
    private var candidateIndex = 0
    private var blockIndex = 0
    private var highlightedIndex = 0
    private var landscape = false
    private var fontScale: CGFloat = 1
    /// 候选概率显示开关（关闭后备选按钮隐藏百分比）
    private var showsConfidence = true

    /// 候选行高度，由根视图同步；备选按钮只占这一行，不再铺满音节行 + 候选行。
    var rowHeight: CGFloat = 40 {
        didSet { if rowHeight != oldValue { setNeedsLayout() } }
    }

    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    func setFontScale(_ scale: CGFloat) {
        guard scale != fontScale else { return }
        fontScale = scale
        setNeedsLayout()
    }

    func setShowsConfidence(_ shows: Bool) {
        guard shows != showsConfidence else { return }
        showsConfidence = shows
        setNeedsLayout()
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = KeyboardTheme.novaOverlayFill
        dismissButton.setTitle("收起", for: .normal)
        dismissButton.titleLabel?.font = .systemFont(ofSize: 12, weight: .medium)
        dismissButton.setTitleColor(KeyboardTheme.secondaryText, for: .normal)
        dismissButton.addTarget(self, action: #selector(dismissTapped), for: .touchUpInside)
        addSubview(dismissButton)
        scroll.showsHorizontalScrollIndicator = false
        scroll.alwaysBounceHorizontal = true
        scroll.delaysContentTouches = false
        scroll.delegate = self
        scroll.hideEdgeEffects()
        addSubview(scroll)
        isHidden = true
        isMultipleTouchEnabled = true
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    func show(_ newAlternatives: [IMECandidateAlternative], candidate: Int, block: Int,
              highlighted: Int, landscape newLandscape: Bool) {
        alternatives = newAlternatives
        candidateIndex = candidate
        blockIndex = block
        highlightedIndex = highlighted
        landscape = newLandscape
        isHidden = newAlternatives.isEmpty
        setNeedsLayout()
    }

    func close() {
        isHidden = true
    }

    @objc private func dismissTapped() {
        delegate?.novaChoiceOverlayDidDismiss(self)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let inset = horizontalInset
        // 浮层仍盖住音节行 + 候选行，但备选按钮只占候选行那一条，和普通候选块同高同宽。
        let candidateHeight = min(max(0, rowHeight), bounds.height)
        let buttonHeight = max(1, candidateHeight - 4)
        let buttonY = max(0, bounds.height - candidateHeight + 2)
        // 右侧留一条「收起」热区：滚动视图铺满时点空白只会滚，关不掉浮层
        let closeWidth: CGFloat = 48
        let frame = CGRect(x: inset, y: 0,
                           width: max(0, bounds.width - inset * 2 - closeWidth),
                           height: bounds.height)
        if scroll.frame != frame { scroll.frame = frame }
        dismissButton.frame = CGRect(x: frame.maxX, y: bounds.height - candidateHeight,
                                     width: max(0, bounds.width - frame.maxX),
                                     height: candidateHeight)
        while buttons.count < alternatives.count {
            let index = buttons.count
            let button = NovaChoiceButton()
            button.addAction(UIAction { [weak self] _ in
                guard let self else { return }
                self.delegate?.novaChoiceOverlay(self, didPick: index,
                                                 candidateIndex: self.candidateIndex,
                                                 blockIndex: self.blockIndex)
            }, for: .touchUpInside)
            scroll.addSubview(button)
            buttons.append(button)
        }
        // 字号、内边距、间距全部对齐 NovaChip，保证一行能放下同样多的候选项。
        let font = UIFont.systemFont(
            ofSize: NovaCandidatePanelView.candidateFontPointSize(fontScale: fontScale, landscape: landscape),
            weight: .medium)
        let shareBase: CGFloat = landscape ? 7 : 8
        let shareFont = UIFont.monospacedDigitSystemFont(ofSize: shareBase * fontScale, weight: .regular)
        var x: CGFloat = 8
        for (i, button) in buttons.enumerated() {
            guard i < alternatives.count else {
                button.isHidden = true
                continue
            }
            button.isHidden = false
            button.showsShare = showsConfidence
            button.configure(alternatives[i], font: font, shareFont: shareFont,
                             selected: i == highlightedIndex)
            let width = NovaChoiceButton.preferredWidth(
                for: alternatives[i], font: font, shareFont: shareFont, showsShare: showsConfidence)
            button.frame = CGRect(x: x, y: buttonY, width: width, height: buttonHeight)
            x += width + 3
        }
        scroll.contentSize = CGSize(width: max(scroll.bounds.width, x + 5), height: scroll.bounds.height)
    }
}
