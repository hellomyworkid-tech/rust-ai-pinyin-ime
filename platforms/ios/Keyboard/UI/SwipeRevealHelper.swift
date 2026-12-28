import UIKit

/// 左滑露出的一颗按钮。
///
/// `confirmedTitle` 用于删除这种破坏性动作：第一次点只把按钮文案换成它（不执行），
/// 再点一次才回调 `handler`。其它动作点一次立即执行。
struct RevealAction {
    let title: String
    let confirmedTitle: String?
    let isDestructive: Bool
    let width: CGFloat
    let handler: () -> Void

    init(
        title: String,
        confirmedTitle: String? = nil,
        isDestructive: Bool = false,
        width: CGFloat = 64,
        handler: @escaping () -> Void
    ) {
        self.title = title
        self.confirmedTitle = confirmedTitle
        self.isDestructive = isDestructive
        self.width = width
        self.handler = handler
    }
}

/// 列表行的「左滑一次露出按钮，删除变确认删除，再点确认」交互。
///
/// 统一约定（剪贴板 / 常用语 / 词条管理）：
/// 1. 左滑一次露出按钮，按钮常驻，不再需要二次左滑；
/// 2. 点「删除」后按钮原地变成「确认删除」，再点才真删；
/// 3. 点卡片、右滑或别处左滑会把按钮收起，待确认态同时作废。
///
/// 用离散的 `UISwipeGestureRecognizer` 而不是自己接管 pan：横向滑动才触发，
/// 竖向列表滚动不受影响；按钮由 UIKit 的普通 `UIButton` 承担，点击命中可靠。
final class SwipeRevealHelper: NSObject, UIGestureRecognizerDelegate {
    /// 当前展开的那一行。同一时刻只允许一行露出按钮。
    private static weak var openHelper: SwipeRevealHelper?

    private weak var contentView: UIView?
    private weak var card: UIView?
    private var buttons: [UIButton] = []
    private var actions: [RevealAction] = []
    private var installed = false
    private var armedIndex: Int?

    /// 卡片点按回调：未展开时交给业务；已展开时先收起按钮，不误触上屏。
    var onCardTap: (() -> Void)?
    /// 展开/收起后通知 cell 重新布局。
    var onStateChanged: (() -> Void)?

    private(set) var isRevealed = false

    func install(contentView: UIView, card: UIView) {
        guard !installed else { return }
        installed = true
        self.contentView = contentView
        self.card = card
        contentView.clipsToBounds = true

        let reveal = UISwipeGestureRecognizer(target: self, action: #selector(reveal))
        reveal.direction = .left
        reveal.delegate = self
        contentView.addGestureRecognizer(reveal)

        let collapse = UISwipeGestureRecognizer(target: self, action: #selector(collapse))
        collapse.direction = .right
        collapse.delegate = self
        contentView.addGestureRecognizer(collapse)
    }

    /// 每次 cell configure 时刷新按钮文案与回调（锁定/编辑/删除的标题会随数据变化）。
    func apply(actions: [RevealAction]) {
        guard let contentView else { return }
        self.actions = actions
        if buttons.count != actions.count {
            buttons.forEach { $0.removeFromSuperview() }
            buttons = actions.indices.map { index in
                let button = UIButton(type: .system)
                button.tag = index
                button.titleLabel?.font = .systemFont(ofSize: 12.5, weight: .medium)
                button.tintColor = .white
                button.addTarget(self, action: #selector(tapButton(_:)), for: .touchUpInside)
                if let card {
                    contentView.insertSubview(button, belowSubview: card)
                } else {
                    contentView.addSubview(button)
                }
                return button
            }
        }
        refreshButtons()
    }

    /// cell 的 `layoutSubviews` 把算好的卡片基准 frame 传进来，返回展开时左移后的 frame。
    func layout(cardFrame: CGRect, contentWidth: CGFloat, sideInset: CGFloat) -> CGRect {
        var right = contentWidth - sideInset
        for index in actions.indices.reversed() {
            let width = actions[index].width
            let button = buttons[index]
            button.frame = CGRect(
                x: right - width, y: 0, width: width, height: cardFrame.height)
            button.isHidden = !isRevealed
            right -= width
        }
        guard isRevealed else { return cardFrame }
        var revealed = cardFrame
        revealed.origin.x -= actions.reduce(0) { $0 + $1.width }
        return revealed
    }

    /// 卡片被点：展开时只收起按钮，不触发上屏。
    func handleCardTap() {
        if isRevealed {
            close()
        } else {
            onCardTap?()
        }
    }

    func close() {
        guard isRevealed else { return }
        isRevealed = false
        armedIndex = nil
        if Self.openHelper === self { Self.openHelper = nil }
        refreshButtons()
        onStateChanged?()
    }

    // MARK: - 手势

    @objc private func reveal() {
        guard !isRevealed, !actions.isEmpty else { return }
        Self.openHelper?.close()
        isRevealed = true
        armedIndex = nil
        Self.openHelper = self
        refreshButtons()
        onStateChanged?()
    }

    @objc private func collapse() {
        close()
    }

    func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer,
        shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
    ) -> Bool {
        // 列表自身的竖向 pan 不应被这颗横向 swipe 掐掉
        true
    }

    // MARK: - 按钮

    @objc private func tapButton(_ button: UIButton) {
        let index = button.tag
        guard isRevealed, actions.indices.contains(index) else { return }
        let action = actions[index]
        if action.isDestructive && armedIndex != index {
            // 第一次点：按钮原地变「确认删除」，不执行、也不收起
            armedIndex = index
            refreshButtons()
            return
        }
        close()
        action.handler()
    }

    private func refreshButtons() {
        for index in actions.indices {
            let button = buttons[index]
            let action = actions[index]
            let armed = armedIndex == index
            let title = armed ? (action.confirmedTitle ?? "确认删除") : action.title
            button.setTitle(title, for: .normal)
            button.accessibilityLabel = title
            button.backgroundColor = action.isDestructive
                ? (armed ? UIColor(red: 0.62, green: 0, blue: 0, alpha: 1) : .systemRed)
                : KeyboardTheme.accent
        }
    }
}
