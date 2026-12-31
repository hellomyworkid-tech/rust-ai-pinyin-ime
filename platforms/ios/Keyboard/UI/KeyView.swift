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
        /// 键帽顶部的上划副符号提示
        var subTitle: String? = nil
        /// 双拼：标在字母下面的声母和韵母
        var shuangpin: ShuangpinKeymap.Key? = nil
        var symbolName: String?
        var fontSize: CGFloat
        var subFontSize: CGFloat = 10.5
        var isFunction: Bool
        /// 回车键在发送、搜索等场景下用强调色
        var isProminent = false
        /// 上档键锁定 / 单次大写、当前语言等「开启」状态，用字母键底色
        var isOn = false
    }

    private let subLabel = UILabel()
    private let label = UILabel()
    private let icon = UIImageView()
    /// 只有用双拼时才创建
    private var shuangpinLabel: UILabel?
    private(set) var face: Face?

    var isPressed = false {
        didSet { if isPressed != oldValue { updateColors() } }
    }

    /// 长按空格进入光标触控板模式时隐去键帽字面（对齐原生 iOS 触控板视觉反馈），独立于 isHidden 避免刷新配置时恢复显示
    var isTrackpadDimmed = false {
        didSet {
            guard isTrackpadDimmed != oldValue else { return }
            let alpha: CGFloat = isTrackpadDimmed ? 0 : 1
            subLabel.alpha = alpha
            label.alpha = alpha
            shuangpinLabel?.alpha = alpha
            icon.alpha = alpha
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

        label.textAlignment = .center
        label.adjustsFontSizeToFitWidth = true
        label.minimumScaleFactor = 0.6
        label.baselineAdjustment = .alignCenters
        icon.contentMode = .center
        addSubview(subLabel)
        addSubview(label)
        addSubview(icon)

        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (view: KeyView, _: UITraitCollection) in
            view.updateColors()
        }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func configure(_ newFace: Face, accessibilityLabel: String, accessibilityHint: String? = nil,
                   accessibilityValue: String? = nil) {
        self.accessibilityLabel = accessibilityLabel
        self.accessibilityHint = accessibilityHint
        self.accessibilityValue = accessibilityValue
        guard newFace != face else { return }
        let layoutChanged = (newFace.subTitle != nil) != (face?.subTitle != nil)
            || (newFace.shuangpin != nil) != (face?.shuangpin != nil)
            || newFace.fontSize != face?.fontSize
            || newFace.subFontSize != face?.subFontSize
            || newFace.symbolName != face?.symbolName
        face = newFace

        subLabel.text = newFace.subTitle
        subLabel.isHidden = newFace.subTitle == nil
        if newFace.subTitle != nil {
            subLabel.font = KeyTypography.font(ofSize: newFace.subFontSize, weight: .regular, for: newFace.subTitle)
        }

        if newFace.shuangpin != nil, shuangpinLabel == nil {
            shuangpinLabel = makeShuangpinLabel()
        }
        shuangpinLabel?.isHidden = newFace.shuangpin == nil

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

    private func makeShuangpinLabel() -> UILabel {
        let new = UILabel()
        new.textAlignment = .center
        new.adjustsFontSizeToFitWidth = true
        // 375 点宽的手机上「iang uang」要缩到七成多；窄体字越小字距越宽，不是按比例缩的。
        // 开了「放大显示」的手机只有 320 点宽，要缩到六成，每一点也大两成，看上去和 375 点宽的差不多
        new.minimumScaleFactor = 0.6
        new.baselineAdjustment = .alignCenters
        new.alpha = isTrackpadDimmed ? 0 : 1
        addSubview(new)
        return new
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let compact = bounds.height < 36
        if face?.shuangpin != nil {
            // 从上到下：上划符号（关掉上划时没有，高度让给字母）、字母、韵母
            let top: CGFloat = compact ? 0.5 : 1.5
            let subHeight: CGFloat = compact ? 9 : 12
            let finalsHeight: CGFloat = compact ? 9.5 : 11.5
            let width = max(0, bounds.width - 2)
            let hasSymbol = face?.subTitle != nil
            subLabel.frame = hasSymbol ? CGRect(x: 1, y: top, width: width, height: subHeight) : .zero
            let finalsTop = bounds.height - finalsHeight - (compact ? 0.5 : 2)
            shuangpinLabel?.frame = CGRect(x: 1, y: finalsTop, width: width, height: finalsHeight)
            let letterTop = hasSymbol ? top + subHeight - 1 : top
            label.frame = CGRect(x: 1, y: letterTop, width: width, height: max(0, finalsTop + 1 - letterTop))
        } else if face?.subTitle != nil {
            let subTop: CGFloat = compact ? 1.5 : 2.5
            let subHeight: CGFloat = compact ? 10 : 13
            subLabel.frame = CGRect(x: 2, y: subTop, width: max(0, bounds.width - 4), height: subHeight)
            let mainTop = round(bounds.height * (compact ? 0.26 : 0.22))
            label.frame = CGRect(x: 2, y: mainTop, width: max(0, bounds.width - 4),
                                 height: max(0, bounds.height - mainTop - 1))
        } else {
            subLabel.frame = .zero
            label.frame = bounds.insetBy(dx: 2, dy: 0)
        }
        icon.frame = bounds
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
        if let key = face.shuangpin {
            shuangpinLabel?.attributedText = shuangpinText(for: key, fontSize: face.subFontSize - 0.5, initialColor: foreground)
        }
        icon.tintColor = foreground
        layer.shadowColor = KeyboardTheme.keyShadow.resolvedColor(with: traitCollection).cgColor
    }

    /// 「zh ui ü」：声母和字母一个颜色，韵母浅一些。用窄体，最长的「iang uang」也在一行里
    private func shuangpinText(for key: ShuangpinKeymap.Key, fontSize: CGFloat, initialColor: UIColor) -> NSAttributedString {
        let text = NSMutableAttributedString()
        if let initial = key.initial {
            text.append(NSAttributedString(string: initial + " ", attributes: [
                .font: UIFont.systemFont(ofSize: fontSize, weight: .medium, width: .condensed),
                .foregroundColor: initialColor,
            ]))
        }
        text.append(NSAttributedString(string: key.finals.joined(separator: " "), attributes: [
            .font: UIFont.systemFont(ofSize: fontSize, weight: .regular, width: .condensed),
            .foregroundColor: KeyboardTheme.keyHintText,
        ]))
        return text
    }
}
