import UIKit

/// 扇形菜单顶部状态胶囊：实时显示当前高亮格的名称，落在空格 / 扇环外时提示「松手取消」。
///
/// 由 `KeyboardRootView` 挂在最上层，悬浮在键盘顶部中央：
/// - 空闲态、组合态都固定在键盘顶部条正中，并暂时藏掉工具栏原状态文字
///   （见 `IdleToolbarView.setStatusSuppressed`）；
/// - 组合态浮在音节栏 / 候选行之上，不被候选文字盖住（音节栏、候选栏在根视图里排在键盘之上）。
///
/// 自身不吃触摸，手势仍由 `KeyboardView` 统一处理。
final class SpaceArcFanStatusView: UIView {
    enum Content: Equatable {
        /// 命中某一格，显示该格的动作短名（与扇面格内文字一致）
        case action(String)
        /// 菜单已弹出但落在空格 / 扇环外 / 底行裁剪区：松手会取消
        case cancel

        var text: String {
            switch self {
            case .action(let title): return title
            case .cancel: return "松手取消"
            }
        }

        var accessibilityText: String {
            switch self {
            case .action(let title): return "扇形菜单当前高亮：\(title)"
            case .cancel: return "扇形菜单：松手取消"
            }
        }
    }

    static let height: CGFloat = 28
    /// 左右内边距（胶囊高度的一半作圆角，文字两侧留白）
    private static let horizontalPadding: CGFloat = 13
    private static let font = UIFont.systemFont(ofSize: 14, weight: .medium)

    private let label = UILabel()
    private var content: Content?

    override init(frame: CGRect) {
        super.init(frame: frame)
        isUserInteractionEnabled = false
        isHidden = true
        isAccessibilityElement = true
        accessibilityTraits = .staticText
        layer.cornerRadius = Self.height / 2
        layer.cornerCurve = .continuous
        layer.borderWidth = 1

        label.font = Self.font
        label.textAlignment = .center
        label.numberOfLines = 1
        // 单行：放不下时先略缩字号，再尾部截断，不换行
        label.adjustsFontSizeToFitWidth = true
        label.minimumScaleFactor = 0.85
        label.lineBreakMode = .byTruncatingTail
        label.allowsDefaultTighteningForTruncation = true
        addSubview(label)

        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (view: SpaceArcFanStatusView, _: UITraitCollection) in
            view.applyColors()
        }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    /// 胶囊尺寸：文字自然宽度加左右内边距；超过可用宽度就收窄到可用宽度。
    static func size(for content: Content, maxWidth: CGFloat) -> CGSize {
        let natural = ceil((content.text as NSString).size(withAttributes: [.font: font]).width)
        return CGSize(width: max(0, min(maxWidth, natural + horizontalPadding * 2)), height: height)
    }

    /// 更新内容；nil 表示隐藏（扇形菜单收起）。内容变化时做一次短淡入 + 从 0.96 的轻微放大。
    func setContent(_ newContent: Content?) {
        guard newContent != content else { return }
        let wasVisible = content != nil && !isHidden
        content = newContent
        layer.removeAllAnimations()
        guard let newContent else {
            isHidden = true
            return
        }
        label.text = newContent.text
        accessibilityLabel = newContent.accessibilityText
        applyColors()
        setNeedsLayout()
        isHidden = false
        if window != nil {
            alpha = wasVisible ? 0.55 : 0
            transform = CGAffineTransform(scaleX: 0.96, y: 0.96)
            UIView.animate(
                withDuration: 0.12, delay: 0,
                options: [.beginFromCurrentState, .allowUserInteraction, .curveEaseOut]
            ) {
                self.alpha = 1
                self.transform = .identity
            }
        } else {
            alpha = 1
            transform = .identity
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        label.frame = bounds.insetBy(dx: Self.horizontalPadding, dy: 0)
    }

    private func applyColors() {
        guard let content else { return }
        let fill: UIColor
        let border: UIColor
        let text: UIColor
        switch content {
        case .action:
            // 与扇面高亮格同一套强调蓝：浅蓝底 + 强调色描边 + 强调色文字
            fill = KeyboardTheme.arcFanStatusFill
            border = KeyboardTheme.panelAccentBorder
            text = KeyboardTheme.pinnedText
        case .cancel:
            // 中性胶囊：提醒松手不会执行任何动作
            fill = KeyboardTheme.panelCardActive
            border = KeyboardTheme.separator
            text = KeyboardTheme.secondaryText
        }
        layer.backgroundColor = fill.resolvedColor(with: traitCollection).cgColor
        layer.borderColor = border.resolvedColor(with: traitCollection).cgColor
        label.textColor = text
    }
}
