import UIKit

/// 列表行里的圆角卡片：负责按下高亮与点按回调。
///
/// 剪贴板、常用语与词条管理面板用 `SwipeRevealHelper` 处理左滑露出按钮，
/// 卡片只管「长什么样、按下去什么样、点一下干什么」。
///
/// 不用 `UITapGestureRecognizer` 是因为它和外层滚动视图的 `UIPanGestureRecognizer`
/// 会互相等待，快速点按时偶尔要点两下；直接处理 `touchesBegan/Ended` 最省事。
/// 手指按下后横向拖动会被系统左滑手势接走，系统随即发 `touchesCancelled`，
/// 高亮也就跟着撤掉，不会出现「滑完还亮着」。
final class SwipeCardView: UIView {
    var onTap: (() -> Void)?
    /// 正常底色 / 按下底色
    var normalColor: UIColor = KeyboardTheme.panelCard {
        didSet { if !isPressed { backgroundColor = normalColor } }
    }
    var pressedColor: UIColor = KeyboardTheme.panelCardPressed

    private var isPressed = false {
        didSet {
            guard isPressed != oldValue else { return }
            backgroundColor = isPressed ? pressedColor : normalColor
        }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = normalColor
        layer.cornerRadius = 8
        layer.cornerCurve = .continuous
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesBegan(touches, with: event)
        isPressed = true
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesEnded(touches, with: event)
        isPressed = false
        guard let touch = touches.first else { return }
        // 抬手时手指还在卡片上才算点中
        if bounds.contains(touch.location(in: self)) { onTap?() }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesCancelled(touches, with: event)
        isPressed = false
    }
}
