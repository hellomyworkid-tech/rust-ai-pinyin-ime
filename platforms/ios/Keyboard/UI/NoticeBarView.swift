import UIKit

/// 空闲时顶栏中间的提示条（KeyboardNotice）：点文字去 App，能关的右端有 ×。有提示要显示时才创建。
final class NoticeBarView: UIView {
    /// 点了提示，上面还没有跳转层（没开「允许完全访问」，或键盘刚出来还没装上）
    var onTap: (() -> Void)?
    var onClose: (() -> Void)?
    var onTouchDown: (() -> Void)?

    /// 选完词，候选栏的位置上马上换成提示条。紧跟着的一下多半是连点候选，不能因此跳去 App 或关掉提示
    static let touchLockout: CFTimeInterval = 0.8

    private let message = UIControl()
    private let icon = UIImageView()
    private let label = UILabel()
    private let closeButton = UIButton(type: .system)
    private var link: AuxLinkHostControlling?
    private var notice: KeyboardNotice?
    private var shownAt = CACurrentMediaTime()

    override var isHidden: Bool {
        didSet { if oldValue, !isHidden { shownAt = CACurrentMediaTime() } }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        layer.cornerRadius = 8
        layer.cornerCurve = .continuous
        setPressed(false)

        message.isAccessibilityElement = true
        message.accessibilityTraits = .button
        message.accessibilityIdentifier = "keyboardNotice"
        message.addAction(UIAction { [weak self] _ in self?.setPressed(true) }, for: .touchDown)
        message.addAction(UIAction { [weak self] _ in self?.setPressed(false) },
                          for: [.touchUpInside, .touchUpOutside, .touchCancel])
        message.addAction(UIAction { [weak self] _ in self?.onTap?() }, for: .touchUpInside)
        addSubview(message)

        icon.image = KeyboardSymbolCache.image(named: "arrow.down.circle.fill", pointSize: 14)
        icon.tintColor = KeyboardTheme.pinnedText
        icon.contentMode = .center
        message.addSubview(icon)

        label.font = .systemFont(ofSize: 13, weight: .medium)
        label.textColor = KeyboardTheme.pinnedText
        label.adjustsFontSizeToFitWidth = true
        label.minimumScaleFactor = 0.75
        message.addSubview(label)

        closeButton.setImage(KeyboardSymbolCache.image(named: "xmark", pointSize: 11, weight: .medium), for: .normal)
        closeButton.tintColor = KeyboardTheme.pinnedText
        closeButton.accessibilityLabel = "不再提示这次更新"
        closeButton.accessibilityIdentifier = "keyboardNoticeClose"
        closeButton.addAction(UIAction { [weak self] _ in self?.onClose?() }, for: .touchUpInside)
        addSubview(closeButton)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func show(_ newNotice: KeyboardNotice) {
        guard newNotice != notice else { return }
        notice = newNotice
        label.text = newNotice.text
        message.accessibilityLabel = newNotice.text
        closeButton.isHidden = !newNotice.isDismissible
        link?.update(destination: newNotice.destination, isInteractive: true,
                     accessibilityLabel: newNotice.text, accessibilityValue: "", onPressChanged: linkPressed)
        setNeedsLayout()
    }

    // MARK: - 排布

    private static let labelX: CGFloat = 29
    private var closeWidth: CGFloat { closeButton.isHidden ? 0 : 34 }
    private var labelTrailing: CGFloat { closeButton.isHidden ? 10 : closeWidth }

    /// 按能用的宽度换文字：全文放不下用短的，短的也放不下返回 nil（先不显示）。返回提示条该有的宽度
    func fit(_ width: CGFloat) -> CGFloat? {
        guard let notice else { return nil }
        let room = width - Self.labelX - labelTrailing
        let smallest = label.font.withSize(label.font.pointSize * label.minimumScaleFactor)
        guard let text = [notice.text, notice.shortText].first(where: {
            ceil(($0 as NSString).size(withAttributes: [.font: smallest]).width) <= room
        }) else { return nil }
        label.text = text
        return min(width, Self.labelX + ceil(label.intrinsicContentSize.width) + labelTrailing)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let height = bounds.height
        message.frame = CGRect(x: 0, y: 0, width: max(0, bounds.width - closeWidth), height: height)
        icon.frame = CGRect(x: 8, y: 0, width: 17, height: height)
        label.frame = CGRect(x: Self.labelX, y: 0, width: max(0, bounds.width - Self.labelX - labelTrailing), height: height)
        closeButton.frame = CGRect(x: message.frame.maxX, y: 0, width: closeWidth, height: height)
        link?.viewController.view.frame = message.frame
    }

    // MARK: - 点按

    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
        guard let hit = super.hitTest(point, with: event) else { return nil }
        return CACurrentMediaTime() - shownAt < Self.touchLockout ? self : hit
    }

    private func setPressed(_ pressed: Bool) {
        backgroundColor = pressed ? KeyboardTheme.panelCardPressed : KeyboardTheme.panelAccentFill
        if pressed { onTouchDown?() }
    }

    private var linkPressed: (Bool) -> Void {
        { [weak self] in self?.setPressed($0) }
    }

    var hasLink: Bool { link != nil }

    /// 盖一层系统的 Link，点一下直接打开 App（开了「允许完全访问」才有用）。它在 AIPinyinAux.framework 里，
    /// 要加载 SwiftUI，所以由控制器等键盘闲下来再调用
    func installLink(in parent: UIViewController) {
        guard link == nil, let notice, let bridge = AuxBridgeLoader.shared() else { return }
        let host = bridge.makeLinkHost(destination: notice.destination, isInteractive: true,
                                       accessibilityLabel: notice.text, accessibilityValue: "",
                                       onPressChanged: linkPressed)
        parent.addChild(host.viewController)
        addSubview(host.viewController.view)
        host.viewController.didMove(toParent: parent)
        link = host
        message.isAccessibilityElement = false
        setNeedsLayout()
    }

    func removeLink() {
        guard let host = link?.viewController else { return }
        host.willMove(toParent: nil)
        host.view.removeFromSuperview()
        host.removeFromParent()
        link = nil
        message.isAccessibilityElement = true
    }
}
