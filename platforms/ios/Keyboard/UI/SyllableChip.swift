import UIKit

/// 音节栏里的一个音节
final class SyllableChip: UIControl {
    private let label = UILabel()
    /// 高亮背景只包住「文字宽 + 固定左右 padding」，不随栅格列宽伸缩。
    /// 栅格列宽由候选词块摊分而来、各列不等宽；若把底色铺满整个 chip，
    /// 不同位置的编码高亮左右留白就会忽宽忽窄。
    private let highlightView = UIView()
    /// 高亮在文字两侧各留的固定内边距
    private static let highlightPadding: CGFloat = 4
    private(set) var index = 0
    private var isActive = false
    /// 点候选词块时反查覆盖的音节，用淡蓝底 + 描边高亮（不改变引擎的 active 状态）
    var alignedHighlight = false {
        didSet { if alignedHighlight != oldValue { updateBackground() } }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        highlightView.layer.cornerRadius = 4
        highlightView.layer.cornerCurve = .continuous
        highlightView.isHidden = true
        highlightView.isUserInteractionEnabled = false
        addSubview(highlightView)
        label.textAlignment = .center
        addSubview(label)
        isAccessibilityElement = true
        accessibilityTraits = .button
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func configure(_ syllable: CompositionModel.Syllable, index: Int, font: UIFont) {
        self.index = index
        isActive = syllable.isActive
        label.font = font
        label.text = syllable.code
        label.textColor = syllable.isActive ? KeyboardTheme.accentText
            : (syllable.isPinned ? KeyboardTheme.pinnedText : KeyboardTheme.keyText)
        accessibilityLabel = "音节 \(syllable.code)" + (syllable.isPinned ? "，已选定" : "")
        // 当前点着的音节标成「已选中」（读屏和 UI 测试据此知道选的是哪个）
        accessibilityTraits = syllable.isActive ? [.button, .selected] : .button
        updateBackground()
        setNeedsLayout()
    }

    var preferredWidth: CGFloat {
        let text = (label.text ?? "") as NSString
        return ceil(text.size(withAttributes: [.font: label.font as Any]).width) + 8
    }

    /// 星语整句栅格对齐用：只留 4pt 内边距。原来的 +8pt 会被回写成每列下限，
    /// 同一词块内几个双拼编码（如 ds / bu / ds）之间就被撑得很宽，和候选字块对不上。
    var compactWidth: CGFloat {
        let text = (label.text ?? "") as NSString
        return ceil(text.size(withAttributes: [.font: label.font as Any]).width) + 4
    }

    override var isHighlighted: Bool {
        didSet { updateBackground() }
    }

    private func updateBackground() {
        // chip 自身始终透明，底色/描边画在定宽高亮视图上，避免包裹边距随列宽变化
        backgroundColor = .clear
        layer.borderWidth = 0
        if isActive {
            highlightView.backgroundColor = KeyboardTheme.accent
            highlightView.layer.borderWidth = 0
            highlightView.isHidden = false
        } else if alignedHighlight {
            highlightView.backgroundColor = KeyboardTheme.panelAccentFill
            highlightView.layer.borderWidth = 0.5
            highlightView.layer.borderColor = KeyboardTheme.panelAccentBorder.cgColor
            highlightView.isHidden = false
        } else if isHighlighted {
            highlightView.backgroundColor = KeyboardTheme.candidatePressed
            highlightView.layer.borderWidth = 0
            highlightView.isHidden = false
        } else {
            highlightView.isHidden = true
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        label.frame = bounds
        let text = (label.text ?? "") as NSString
        let textWidth = ceil(text.size(withAttributes: [.font: label.font as Any]).width)
        // 高亮宽度只由文字 + 两侧固定 padding 决定，并夹在 chip 宽内；
        // 居中摆放，保证点词块与点编码两种高亮边距一致、且与列宽无关。
        let highlightWidth = min(bounds.width, textWidth + Self.highlightPadding * 2)
        highlightView.frame = CGRect(x: (bounds.width - highlightWidth) / 2,
                                     y: 0,
                                     width: highlightWidth,
                                     height: bounds.height)
    }
}
