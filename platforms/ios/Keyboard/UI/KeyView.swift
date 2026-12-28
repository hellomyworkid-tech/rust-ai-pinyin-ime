import CoreText
import UIKit

enum KeyTypography {
    private static let fullWidthPunctuation: Set<Character> = [
        "，", "。", "、", "：", "；", "？", "！", "（", "）",
        "「", "」", "『", "』", "【", "】", "《", "》", "〈", "〉",
        "〔", "〕", "〖", "〗", "〘", "〙", "〚", "〛", "［", "］", "｛", "｝",
    ]

    private static var halfWidthFontCache: [Int: UIFont] = [:]

    /// 单字全角中文标点在苹方里默认占满 1em、墨迹偏左；开启半宽字距后裁掉右侧留白，在键帽与放大气泡里水平正居中
    static func font(ofSize size: CGFloat, weight: UIFont.Weight = .regular, for text: String?) -> UIFont {
        guard let text, text.count == 1, let ch = text.first, fullWidthPunctuation.contains(ch) else {
            return .systemFont(ofSize: size, weight: weight)
        }
        let cacheKey = Int((size * 10).rounded())
        if let cached = halfWidthFontCache[cacheKey] {
            return cached
        }
        let base = UIFont(name: "PingFangSC-Regular", size: size) ?? .systemFont(ofSize: size, weight: weight)
        let desc = base.fontDescriptor.addingAttributes([
            .featureSettings: [[
                UIFontDescriptor.FeatureKey.type: kTextSpacingType,
                UIFontDescriptor.FeatureKey.selector: kHalfWidthTextSelector,
            ]]
        ])
        let font = UIFont(descriptor: desc, size: size)
        halfWidthFontCache[cacheKey] = font
        return font
    }
}

/// 进程内复用常用 SF Symbols 图标，避免每次呼出与重排键位时重复向系统符号表查询
enum KeyboardSymbolCache {
    static let hasSpaceSymbol: Bool = UIImage(systemName: "space") != nil

    private struct Key: Hashable {
        let name: String
        let tenthsPointSize: Int
        let weightRaw: Int
    }

    private static var cache: [Key: UIImage] = [:]

    static func image(named name: String, pointSize: CGFloat, weight: UIImage.SymbolWeight = .regular) -> UIImage? {
        let key = Key(name: name, tenthsPointSize: Int((pointSize * 10).rounded()), weightRaw: weight.rawValue)
        if let cached = cache[key] {
            return cached
        }
        let config = UIImage.SymbolConfiguration(pointSize: pointSize, weight: weight)
        guard let image = UIImage(systemName: name, withConfiguration: config) else { return nil }
        cache[key] = image
        return image
    }
}

/// 一个键的外观。不接收触摸，触摸统一由 KeyboardView 处理（键缝里也能按到）。
final class KeyView: UIView {
    /// 键上显示什么
    struct Face: Equatable {
        var title: String?
        /// 双语切换键（中/En、En/中）右下角的副标识
        var badgeSuffix: String? = nil
        /// 键帽顶部的上划副符号提示（字母键会画在右上角）
        var subTitle: String? = nil
        /// 字母键下滑动作的 2 字短名（显示在字母下方）
        var downTitle: String? = nil
        /// 字母键专用布局：字母居中，上滑符号右上角，下滑短名在底部
        var letterKeyLayout = false
        var symbolName: String?
        var fontSize: CGFloat
        var subFontSize: CGFloat = 10.5
        var isFunction: Bool
        /// 回车键在发送、搜索等场景下用强调色
        var isProminent = false
        /// 上档键锁定 / 单次大写、当前语言等「开启」状态，用字母键底色
        var isOn = false
        /// 键帽右上角的小角标（空格键显示当前输入方案，如「全拼」「小鹤」）
        var cornerBadge: String? = nil
        var cornerBadgeFontSize: CGFloat = 9.5
        /// 键帽左上角的小角标（空格键显示当前模型短名，如「Qwen」「GPT-2」「Lite」；没开就不显示）
        var topLeadingBadge: String? = nil
        var topLeadingBadgeFontSize: CGFloat = 9.5
        /// 键帽右下角的小角标（空格键显示内存占用，如「86/177MB」；调试开关打开时才显示）
        var trailingBottomBadge: String? = nil
        var trailingBottomBadgeFontSize: CGFloat = 8.5
    }

    private let subLabel = UILabel()
    private let downLabel = UILabel()
    private let label = UILabel()
    private let icon = UIImageView()
    private let cornerLabel = UILabel()
    private let topLeadingLabel = UILabel()
    private let trailingBottomLabel = UILabel()
    private(set) var face: Face?

    /// 内存读数每秒变，单独更新右下角这一个角标，不触发整盘键面重配
    func setTrailingBottomBadge(_ text: String?) {
        guard let current = face, current.trailingBottomBadge != text else { return }
        var updated = current
        updated.trailingBottomBadge = text
        face = updated
        configureBadgeLabels(updated)
        setNeedsLayout()
    }

    var isPressed = false {
        didSet { if isPressed != oldValue { updateColors() } }
    }

    /// 长按空格进入光标触控板模式时隐去键帽字面（对齐原生 iOS 触控板视觉反馈），独立于 isHidden 避免刷新配置时恢复显示
    var isTrackpadDimmed = false {
        didSet {
            guard isTrackpadDimmed != oldValue else { return }
            let alpha: CGFloat = isTrackpadDimmed ? 0 : 1
            subLabel.alpha = alpha
            downLabel.alpha = alpha
            label.alpha = alpha
            icon.alpha = alpha
            cornerLabel.alpha = alpha
            topLeadingLabel.alpha = alpha
            trailingBottomLabel.alpha = alpha
        }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        isUserInteractionEnabled = false
        isAccessibilityElement = true
        accessibilityTraits = .keyboardKey
        layer.cornerRadius = 6
        layer.cornerCurve = .continuous
        layer.shadowOffset = CGSize(width: 0, height: 1)
        layer.shadowRadius = 0
        layer.shadowOpacity = 1

        subLabel.textAlignment = .center
        subLabel.adjustsFontSizeToFitWidth = true
        subLabel.minimumScaleFactor = 0.65
        subLabel.baselineAdjustment = .alignCenters

        downLabel.textAlignment = .center
        downLabel.adjustsFontSizeToFitWidth = true
        downLabel.minimumScaleFactor = 0.55
        downLabel.baselineAdjustment = .alignCenters
        downLabel.isHidden = true

        label.textAlignment = .center
        label.adjustsFontSizeToFitWidth = true
        label.minimumScaleFactor = 0.6
        label.baselineAdjustment = .alignCenters
        icon.contentMode = .center

        cornerLabel.textAlignment = .right
        cornerLabel.adjustsFontSizeToFitWidth = true
        cornerLabel.minimumScaleFactor = 0.7
        cornerLabel.baselineAdjustment = .alignCenters
        cornerLabel.isHidden = true

        topLeadingLabel.textAlignment = .left
        topLeadingLabel.adjustsFontSizeToFitWidth = true
        topLeadingLabel.minimumScaleFactor = 0.7
        topLeadingLabel.baselineAdjustment = .alignCenters
        topLeadingLabel.isHidden = true

        trailingBottomLabel.textAlignment = .right
        trailingBottomLabel.adjustsFontSizeToFitWidth = true
        trailingBottomLabel.minimumScaleFactor = 0.7
        trailingBottomLabel.baselineAdjustment = .alignCenters
        trailingBottomLabel.isHidden = true

        addSubview(subLabel)
        addSubview(downLabel)
        addSubview(label)
        addSubview(icon)
        addSubview(cornerLabel)
        addSubview(topLeadingLabel)
        addSubview(trailingBottomLabel)

        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (view: KeyView, _: UITraitCollection) in
            view.updateColors()
        }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func configure(_ newFace: Face, accessibilityLabel: String, accessibilityHint: String? = nil) {
        self.accessibilityLabel = accessibilityLabel
        self.accessibilityHint = accessibilityHint
        guard newFace != face else { return }
        let layoutChanged = newFace.subTitle != face?.subTitle
            || newFace.downTitle != face?.downTitle
            || newFace.letterKeyLayout != face?.letterKeyLayout
            || newFace.fontSize != face?.fontSize
            || newFace.subFontSize != face?.subFontSize
            || newFace.symbolName != face?.symbolName
            || newFace.cornerBadge != face?.cornerBadge
            || newFace.cornerBadgeFontSize != face?.cornerBadgeFontSize
            || newFace.topLeadingBadge != face?.topLeadingBadge
            || newFace.topLeadingBadgeFontSize != face?.topLeadingBadgeFontSize
            || newFace.trailingBottomBadge != face?.trailingBottomBadge
            || newFace.trailingBottomBadgeFontSize != face?.trailingBottomBadgeFontSize
        face = newFace

        subLabel.text = newFace.subTitle
        subLabel.isHidden = newFace.subTitle == nil
        if newFace.subTitle != nil {
            subLabel.font = KeyTypography.font(ofSize: newFace.subFontSize, weight: .regular, for: newFace.subTitle)
        }

        downLabel.text = newFace.downTitle
        downLabel.isHidden = newFace.downTitle == nil
        if let down = newFace.downTitle {
            downLabel.font = KeyTypography.font(ofSize: newFace.subFontSize, weight: .regular, for: down)
        }

        configureBadgeLabels(newFace)

        label.isHidden = newFace.title == nil
        if let name = newFace.symbolName,
           let image = KeyboardSymbolCache.image(named: name, pointSize: newFace.fontSize, weight: .regular) {
            icon.image = image
            icon.isHidden = false
        } else {
            icon.image = nil
            icon.isHidden = true
        }
        if layoutChanged { setNeedsLayout() }
        updateColors()
    }

    /// 三个角标的文字 / 字体 / 显隐。configure 和 setTrailingBottomBadge 共用
    private func configureBadgeLabels(_ face: Face) {
        cornerLabel.text = face.cornerBadge
        cornerLabel.isHidden = face.cornerBadge == nil
        if let badge = face.cornerBadge {
            cornerLabel.font = KeyTypography.font(
                ofSize: face.cornerBadgeFontSize, weight: .medium, for: badge)
        }

        topLeadingLabel.text = face.topLeadingBadge
        topLeadingLabel.isHidden = face.topLeadingBadge == nil
        if let badge = face.topLeadingBadge {
            topLeadingLabel.font = KeyTypography.font(
                ofSize: face.topLeadingBadgeFontSize, weight: .medium, for: badge)
        }

        trailingBottomLabel.text = face.trailingBottomBadge
        trailingBottomLabel.isHidden = face.trailingBottomBadge == nil
        if let badge = face.trailingBottomBadge {
            trailingBottomLabel.font = KeyTypography.font(
                ofSize: face.trailingBottomBadgeFontSize, weight: .regular, for: badge)
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        if face?.letterKeyLayout == true {
            // 字母键：字母始终在键内垂直居中；上滑符号贴右上角；下滑动作短名贴底部。
            // 角标与下滑文字只占角落，不影响字母的居中位置。
            label.frame = bounds.insetBy(dx: 2, dy: 0)
            if let up = face?.subTitle {
                let font = KeyTypography.font(
                    ofSize: face?.subFontSize ?? 9.5, weight: .regular, for: up)
                let size = (up as NSString).size(withAttributes: [.font: font])
                let w = min(bounds.width * 0.5, ceil(size.width) + 1)
                let h = min(ceil(size.height), bounds.height * 0.32)
                subLabel.textAlignment = .right
                subLabel.frame = CGRect(x: max(1, bounds.width - w - 2), y: 0.5, width: w, height: h)
            } else {
                subLabel.frame = .zero
            }
            if let down = face?.downTitle {
                let font = KeyTypography.font(
                    ofSize: face?.subFontSize ?? 9.5, weight: .regular, for: down)
                let size = (down as NSString).size(withAttributes: [.font: font])
                let h = min(ceil(size.height), bounds.height * 0.28)
                downLabel.frame = CGRect(
                    x: 2, y: max(0, bounds.height - h - 0.5),
                    width: max(0, bounds.width - 4), height: h)
            } else {
                downLabel.frame = .zero
            }
        } else if face?.subTitle != nil {
            subLabel.textAlignment = .center
            downLabel.frame = .zero
            let compact = bounds.height < 36
            let subTop: CGFloat = compact ? 1.5 : 2.5
            let subHeight: CGFloat = compact ? 10 : 13
            subLabel.frame = CGRect(x: 2, y: subTop, width: max(0, bounds.width - 4), height: subHeight)
            let mainTop = round(bounds.height * (compact ? 0.26 : 0.22))
            label.frame = CGRect(x: 2, y: mainTop, width: max(0, bounds.width - 4),
                                 height: max(0, bounds.height - mainTop - 1))
        } else {
            subLabel.textAlignment = .center
            subLabel.frame = .zero
            downLabel.frame = .zero
            label.frame = bounds.insetBy(dx: 2, dy: 0)
        }
        icon.frame = bounds
        let top: CGFloat = bounds.height < 36 ? 1.5 : 3
        // 右上角：方案短名
        if let badge = face?.cornerBadge {
            let size = (badge as NSString).size(withAttributes: [
                .font: KeyTypography.font(
                    ofSize: face?.cornerBadgeFontSize ?? 9.5, weight: .medium, for: badge),
            ])
            let badgeWidth = min(bounds.width * 0.5, ceil(size.width) + 2)
            let badgeHeight = ceil(size.height)
            cornerLabel.frame = CGRect(
                x: max(1, bounds.width - badgeWidth - 4), y: top,
                width: badgeWidth, height: badgeHeight)
        } else {
            cornerLabel.frame = .zero
        }
        // 左上角：模型短名
        if let badge = face?.topLeadingBadge {
            let size = (badge as NSString).size(withAttributes: [
                .font: KeyTypography.font(
                    ofSize: face?.topLeadingBadgeFontSize ?? 9.5, weight: .medium, for: badge),
            ])
            let badgeWidth = min(bounds.width * 0.5, ceil(size.width) + 2)
            let badgeHeight = ceil(size.height)
            topLeadingLabel.frame = CGRect(x: 4, y: top, width: badgeWidth, height: badgeHeight)
        } else {
            topLeadingLabel.frame = .zero
        }
        // 右下角：内存读数
        if let badge = face?.trailingBottomBadge {
            let size = (badge as NSString).size(withAttributes: [
                .font: KeyTypography.font(
                    ofSize: face?.trailingBottomBadgeFontSize ?? 8.5, weight: .regular, for: badge),
            ])
            let badgeWidth = min(bounds.width * 0.5, ceil(size.width) + 2)
            let badgeHeight = ceil(size.height)
            let bottom: CGFloat = bounds.height < 36 ? 1.5 : 2.5
            trailingBottomLabel.frame = CGRect(
                x: max(4, bounds.width - badgeWidth - 4),
                y: bounds.height - badgeHeight - bottom,
                width: badgeWidth, height: badgeHeight)
        } else {
            trailingBottomLabel.frame = .zero
        }
        layer.shadowPath = UIBezierPath(roundedRect: bounds, cornerRadius: layer.cornerRadius).cgPath
    }

    private func updateColors() {
        guard let face else { return }
        let background: UIColor
        let foreground: UIColor
        if face.isProminent && !isPressed {
            background = KeyboardTheme.accent
            foreground = KeyboardTheme.accentText
        } else if face.isFunction {
            background = (isPressed || face.isOn) ? KeyboardTheme.functionKeyPressed : KeyboardTheme.functionKey
            foreground = KeyboardTheme.keyText
        } else {
            background = isPressed ? KeyboardTheme.letterKeyPressed : KeyboardTheme.letterKey
            foreground = KeyboardTheme.keyText
        }
        backgroundColor = background
        subLabel.textColor = KeyboardTheme.keyHintText
        downLabel.textColor = KeyboardTheme.keyHintText
        cornerLabel.textColor = KeyboardTheme.keyHintText
        topLeadingLabel.textColor = KeyboardTheme.keyHintText
        trailingBottomLabel.textColor = KeyboardTheme.keyHintText
        if let title = face.title, let suffix = face.badgeSuffix {
            let text = NSMutableAttributedString(
                string: title,
                attributes: [
                    .font: UIFont.systemFont(ofSize: face.fontSize, weight: .regular),
                    .foregroundColor: foreground,
                ]
            )
            text.append(NSAttributedString(
                string: suffix,
                attributes: [
                    .font: UIFont.systemFont(ofSize: face.subFontSize, weight: .regular),
                    .foregroundColor: KeyboardTheme.keyHintText,
                    .baselineOffset: -2,
                ]
            ))
            label.attributedText = text
        } else {
            label.attributedText = nil
            label.text = face.title
            label.font = KeyTypography.font(ofSize: face.fontSize, weight: .regular, for: face.title)
            label.textColor = foreground
        }
        icon.tintColor = foreground
        layer.shadowColor = KeyboardTheme.keyShadow.resolvedColor(with: traitCollection).cgColor
    }
}
