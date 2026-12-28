import UIKit

/// 星语词块向下展开的竖条备选栏（对齐 PC 版「焦点块下方竖线引出备选格」的交互）。
/// 点词块 / 在词块上下滑后从词块位置向下展开：中间一列为当前页（每页 6 行，宽度随候选字数自适应），
/// 左右两侧半透明渐隐显示上一页 / 下一页候选；在竖条上左右滑动或点左右预览列翻页；
/// 点空白按键区或再次点已展开词块收起；短词内联常显备选不受影响。
protocol NovaVerticalAltStripDelegate: AnyObject {
    func novaVerticalAltStrip(_ strip: NovaVerticalAltStripView, didPick alt: IMECandidateAlternative,
                              alternativeIndex: Int)
    func novaVerticalAltStripDidDismiss(_ strip: NovaVerticalAltStripView)
}

final class NovaVerticalAltStripView: UIView {
    weak var delegate: NovaVerticalAltStripDelegate?

    private static let pageSize = 6
    private static let rowHeight: CGFloat = 40
    private static let rowGap: CGFloat = 4
    private static let columnGap: CGFloat = 8
    /// 被点词块与竖条之间的连线/留白，尽量紧凑，让竖条贴近词块
    private static let topGap: CGFloat = 5

    private let stem = UIView()
    private let carousel = UIView()
    private let mainColumn = ColumnView(isMain: true)
    private let prevColumn = ColumnView(isMain: false)
    private let nextColumn = ColumnView(isMain: false)
    private let gradientMask = CAGradientLayer()

    private var items: [IMECandidateAlternative] = []
    private var page = 0
    private var anchorX: CGFloat = 0
    private var fontScale: CGFloat = 1
    var landscape = false {
        didSet { if landscape != oldValue { setNeedsLayout() } }
    }
    private var showsConfidence = true
    /// 本次备选池是否强制隐藏百分比（点编码展开的单字候选无置信度）
    private var hidesConfidence = false
    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    /// 三列共用的左右滑动手势（在竖条任意位置滑动都能翻页）
    private lazy var swipeLeft = UISwipeGestureRecognizer(target: self, action: #selector(swipedLeft))
    private lazy var swipeRight = UISwipeGestureRecognizer(target: self, action: #selector(swipedRight))
    private lazy var tap = UITapGestureRecognizer(target: self, action: #selector(tapped))

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .clear
        isHidden = true
        isMultipleTouchEnabled = false

        stem.backgroundColor = KeyboardTheme.novaFocusFill
        addSubview(stem)

        carousel.layer.mask = gradientMask
        carousel.clipsToBounds = true
        addSubview(carousel)
        carousel.addSubview(prevColumn)
        carousel.addSubview(mainColumn)
        carousel.addSubview(nextColumn)

        for col in [mainColumn, prevColumn, nextColumn] {
            col.onTappedRow = { [weak self] index in
                guard let self else { return }
                if col.isMain {
                    let global = self.page * Self.pageSize + index
                    guard self.items.indices.contains(global) else { return }
                    self.delegate?.novaVerticalAltStrip(self, didPick: self.items[global],
                                                         alternativeIndex: global)
                } else {
                    self.flip(col === self.prevColumn ? -1 : 1)
                }
            }
        }

        swipeLeft.direction = .left
        swipeRight.direction = .right
        addGestureRecognizer(swipeLeft)
        addGestureRecognizer(swipeRight)
        tap.cancelsTouchesInView = false
        addGestureRecognizer(tap)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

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

    /// 展开竖条。`pool` 为完整备选池（未分页），`anchor` 为被点词块/音节中心的 X 坐标。
    /// `hideConfidence` 用于点编码展开的单字候选（无置信度，避免出现无意义的 0%）。
    func show(_ pool: [IMECandidateAlternative], anchor: CGFloat, inset: CGFloat,
              hideConfidence: Bool = false) {
        items = pool
        anchorX = anchor
        horizontalInset = inset
        hidesConfidence = hideConfidence
        page = 0
        isHidden = pool.isEmpty
        setNeedsLayout()
    }

    func close() {
        isHidden = true
        items = []
    }

    @objc private func swipedLeft() { flip(1) }
    @objc private func swipedRight() { flip(-1) }

    private func flip(_ delta: Int) {
        let pages = max(1, (items.count + Self.pageSize - 1) / Self.pageSize)
        let next = max(0, min(pages - 1, page + delta))
        guard next != page else { return }
        page = next
        setNeedsLayout()
    }

    @objc private func tapped(_ recognizer: UITapGestureRecognizer) {
        let point = recognizer.location(in: self)
        // 点中任意候选列交给列内按钮处理；点在空白按键区则收起
        let inCarousel = carousel.frame.contains(point)
        if inCarousel {
            let local = carousel.convert(point, from: self)
            if mainColumn.frame.contains(local) || prevColumn.frame.contains(local)
                || nextColumn.frame.contains(local) {
                return
            }
        }
        delegate?.novaVerticalAltStripDidDismiss(self)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        guard !items.isEmpty else { return }
        let pages = max(1, (items.count + Self.pageSize - 1) / Self.pageSize)
        page = min(page, pages - 1)

        // 竖条可用高度 = 自身 frame 高度（从候选行下缘到键盘底边）。
        // 6 行 + 行间距 + 顶部连线必须不超过可用高度，否则最底下一行会被键盘底边裁掉（横屏更矮，尤其要夹住）。
        let top = Self.topGap
        let bottomPad: CGFloat = 6
        let rowGap = Self.rowGap
        let usableH = max(0, bounds.height - top - bottomPad)
        let rowH = min(Self.rowHeight * max(0.9, fontScale),
                       (usableH - rowGap * CGFloat(Self.pageSize - 1)) / CGFloat(Self.pageSize))
        // 行高被压缩时字号同步收敛，避免横屏字被裁；字号真源与候选栏一致（竖屏=设置值、横屏=设置值×0.85）
        let textSize = min(
            NovaCandidatePanelView.candidateFontPointSize(fontScale: fontScale, landscape: landscape),
            rowH * 0.52)
        let shareSize = min(8 * fontScale, rowH * 0.28)
        let font = UIFont.systemFont(ofSize: textSize, weight: .medium)
        let shareFont = UIFont.monospacedDigitSystemFont(ofSize: shareSize, weight: .regular)
        let inset = horizontalInset

        func slice(_ p: Int) -> [IMECandidateAlternative] {
            guard p >= 0 && p < pages else { return [] }
            let start = p * Self.pageSize
            return Array(items[start..<min(start + Self.pageSize, items.count)])
        }
        let mainItems = slice(page)
        let prevItems = slice(page - 1)
        let nextItems = slice(page + 1)

        // 列宽随候选字数自适应。开概率时额外预留百分比宽度，保证文字不被挤成省略号；
        // 关概率时不预留百分比空间，列宽贴合文字，避免右侧大片留白。
        let allVisible = mainItems + prevItems + nextItems
        var textMax: CGFloat = 0
        for alt in allVisible {
            let w = (alt.text as NSString).size(withAttributes: [.font: font]).width
            textMax = max(textMax, w)
        }
        let showConf = showsConfidence && !hidesConfidence
        let shareReserve: CGFloat = showConf ? 40 : 0
        let columnWidth = min(bounds.width - inset * 2 - 16,
                              max(showConf ? 104 : 64,
                                  ceil(textMax) + 28 + shareReserve))
        let gap = Self.columnGap
        let carouselWidth = columnWidth * 3 + gap * 2
        let carouselX = min(max(0, anchorX - carouselWidth / 2),
                            max(0, bounds.width - carouselWidth))
        let carouselHeight = rowH * CGFloat(Self.pageSize)
            + rowGap * CGFloat(Self.pageSize - 1)
        let carouselFrame = CGRect(x: carouselX, y: top, width: carouselWidth,
                                   height: carouselHeight)
        if carousel.frame != carouselFrame { carousel.frame = carouselFrame }
        gradientMask.frame = carousel.bounds
        gradientMask.colors = [
            UIColor.black.withAlphaComponent(0).cgColor,
            UIColor.black.withAlphaComponent(1).cgColor,
            UIColor.black.withAlphaComponent(1).cgColor,
            UIColor.black.withAlphaComponent(0).cgColor,
        ]
        gradientMask.locations = [0, 0.34, 0.66, 1]
        gradientMask.startPoint = CGPoint(x: 0, y: 0.5)
        gradientMask.endPoint = CGPoint(x: 1, y: 0.5)

        // 连接词块与竖条的细竖线
        let stemX = carouselX + gap + columnWidth + columnWidth / 2
        stem.frame = CGRect(x: stemX - 1, y: 0, width: 2, height: top)

        prevColumn.frame = CGRect(x: 0, y: 0, width: columnWidth, height: carouselHeight)
        mainColumn.frame = CGRect(x: columnWidth + gap, y: 0, width: columnWidth, height: carouselHeight)
        nextColumn.frame = CGRect(x: (columnWidth + gap) * 2, y: 0, width: columnWidth, height: carouselHeight)

        prevColumn.configure(prevItems, page: page - 1, font: font, shareFont: shareFont,
                             rowHeight: rowH, rowGap: rowGap, showsShare: showConf)
        mainColumn.configure(mainItems, page: page, font: font, shareFont: shareFont,
                             rowHeight: rowH, rowGap: rowGap, showsShare: showConf)
        nextColumn.configure(nextItems, page: page + 1, font: font, shareFont: shareFont,
                             rowHeight: rowH, rowGap: rowGap, showsShare: showConf)
    }

    /// 一列备选格。主列深色卡片白字，前后页预览列半透明渐隐。
    private final class ColumnView: UIView {
        let isMain: Bool
        var onTappedRow: ((Int) -> Void)?
        private var rows: [RowButton] = []

        init(isMain: Bool) {
            self.isMain = isMain
            super.init(frame: .zero)
            backgroundColor = .clear
        }
        required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

        func configure(_ items: [IMECandidateAlternative], page: Int, font: UIFont,
                       shareFont: UIFont, rowHeight: CGFloat, rowGap: CGFloat, showsShare: Bool) {
            isHidden = items.isEmpty
            while rows.count < items.count {
                let index = rows.count
                let row = RowButton()
                row.addAction(UIAction { [weak self] _ in self?.onTappedRow?(index) },
                              for: .touchUpInside)
                addSubview(row)
                rows.append(row)
            }
            for (i, row) in rows.enumerated() {
                guard i < items.count else {
                    row.isHidden = true
                    continue
                }
                row.isHidden = false
                row.configure(items[i], number: i + 1, font: font, shareFont: shareFont,
                              showsShare: showsShare, isMain: isMain)
                row.frame = CGRect(x: 0, y: CGFloat(i) * (rowHeight + rowGap),
                                   width: bounds.width, height: rowHeight)
            }
        }

        private final class RowButton: UIButton {
            private let numberLabel = UILabel()
            private let textLabel = UILabel()
            private let shareLabel = UILabel()

            override init(frame: CGRect) {
                super.init(frame: frame)
                numberLabel.font = .systemFont(ofSize: 11, weight: .regular)
                numberLabel.textAlignment = .center
                textLabel.font = .systemFont(ofSize: 17, weight: .medium)
                shareLabel.font = .monospacedDigitSystemFont(ofSize: 8, weight: .regular)
                shareLabel.textAlignment = .right
                addSubview(numberLabel)
                addSubview(textLabel)
                addSubview(shareLabel)
            }
            required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

            func configure(_ alt: IMECandidateAlternative, number: Int, font: UIFont,
                           shareFont: UIFont, showsShare: Bool, isMain: Bool) {
                let fill = isMain ? KeyboardTheme.novaStripMainFill : KeyboardTheme.novaStripPreviewFill
                let fg = isMain ? KeyboardTheme.novaStripMainText : KeyboardTheme.novaStripPreviewText
                backgroundColor = fill
                layer.cornerRadius = isMain ? 8 : 6
                clipsToBounds = true
                numberLabel.textColor = fg.withAlphaComponent(isMain ? 0.6 : 0.5)
                numberLabel.font = font.withSize(11)
                textLabel.textColor = fg
                textLabel.font = font
                shareLabel.textColor = fg.withAlphaComponent(isMain ? 0.75 : 0.5)
                shareLabel.font = shareFont
                numberLabel.text = "\(number)"
                textLabel.text = alt.text
                shareLabel.text = showsShare ? String(format: "%.0f%%", max(0, min(1, alt.confidence)) * 100) : ""
                shareLabel.isHidden = !showsShare
            }

            override func layoutSubviews() {
                super.layoutSubviews()
                let h = bounds.height
                numberLabel.frame = CGRect(x: 4, y: 0, width: 18, height: h)
                // 概率固定占右侧 36pt，文字区按剩余宽度铺开；关概率时文字区占满右侧
                let shareW: CGFloat = shareLabel.isHidden ? 0 : 36
                textLabel.frame = CGRect(x: 24, y: 0,
                                         width: max(0, bounds.width - 24 - shareW - 4), height: h)
                shareLabel.frame = CGRect(x: bounds.width - shareW - 4, y: 0,
                                          width: shareW, height: h)
            }
        }
    }
}
