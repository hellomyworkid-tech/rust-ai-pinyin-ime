import UIKit

/// 键盘配色，浅色 / 深色自动切换
enum KeyboardTheme {
    static func overrideStyle(for appearance: UIKeyboardAppearance) -> UIUserInterfaceStyle {
        switch appearance {
        case .dark: return .dark
        case .light: return .light
        case .default: return .unspecified
        @unknown default: return .unspecified
        }
    }

    private static func dynamic(light: UIColor, dark: UIColor) -> UIColor {
        UIColor { $0.userInterfaceStyle == .dark ? dark : light }
    }

    private static func rgb(_ r: CGFloat, _ g: CGFloat, _ b: CGFloat, _ a: CGFloat = 1) -> UIColor {
        UIColor(red: r / 255, green: g / 255, blue: b / 255, alpha: a)
    }

    /// 与系统在键盘下方画的那一条（地球键、麦克风）同色，衔接处看不出分界
    static let background = dynamic(light: rgb(224, 225, 232), dark: rgb(32, 32, 32))
    /// 键盘根视图背景：接近透明（alpha 0.01），让按键浮在系统键盘模糊背景上，和系统原生键盘观感一致。
    /// **不能设成 `.clear` 或 alpha == 0**：iOS 对 UIInputView / UIView 的全透明背景会做命中测试（Hit-Testing）穿透优化，
    /// 触摸直接透传到底层宿主页面，键盘（含工具栏）会点不动。留 0.01 的不透明度即可避开这个优化。
    static let keyboardBackdrop = dynamic(
        light: rgb(224, 225, 232, 0.01), dark: rgb(32, 32, 32, 0.01))
    static let letterKey = dynamic(light: .white, dark: rgb(108, 108, 112))
    static let functionKey = dynamic(light: rgb(171, 176, 186), dark: rgb(70, 70, 74))
    /// 字母键按下时的颜色（同功能键）；功能键按下时变成字母键的颜色
    static let letterKeyPressed = functionKey
    static let functionKeyPressed = letterKey
    static let keyShadow = dynamic(light: rgb(136, 138, 142), dark: rgb(20, 20, 20))
    static let keyText = dynamic(light: .black, dark: .white)
    static let keyHintText = dynamic(light: rgb(118, 120, 128), dark: rgb(235, 235, 245, 0.62))
    static let secondaryText = dynamic(light: rgb(60, 60, 67, 0.7), dark: rgb(235, 235, 245, 0.65))
    static let accent = UIColor.systemBlue
    static let accentText = UIColor.white
    /// 已选定的字、AI 标记
    static let pinnedText = dynamic(light: rgb(0, 102, 214), dark: rgb(100, 170, 255))
    static let aiMarker = dynamic(light: rgb(175, 82, 222), dark: rgb(205, 130, 255))
    /// 首选候选的底色
    static let firstCandidateBackground = dynamic(light: rgb(255, 255, 255, 0.75), dark: rgb(255, 255, 255, 0.14))
    static let candidatePressed = dynamic(light: rgb(0, 0, 0, 0.12), dark: rgb(255, 255, 255, 0.2))
    static let separator = dynamic(light: rgb(0, 0, 0, 0.12), dark: rgb(255, 255, 255, 0.12))
    static let previewBackground = dynamic(light: .white, dark: rgb(120, 120, 124))
    /// 快捷设置面板里的卡片底色（未开启 / 已开启 / 选中模式）
    static let panelCard = dynamic(light: rgb(255, 255, 255, 0.56), dark: rgb(52, 52, 56))
    static let panelCardActive = dynamic(light: .white, dark: rgb(74, 76, 84))
    static let panelCardPressed = dynamic(light: rgb(198, 202, 212), dark: rgb(96, 98, 106))
    static let panelAccentFill = dynamic(light: rgb(0, 122, 255, 0.13), dark: rgb(10, 132, 255, 0.24))
    static let panelAccentBorder = dynamic(light: rgb(0, 122, 255, 0.55), dark: rgb(100, 170, 255, 0.65))
    /// 删除待二次确认时的卡片底色（浅红，和红色按钮呼应）
    static let destructiveSoft = dynamic(light: rgb(255, 59, 48, 0.13), dark: rgb(255, 69, 58, 0.24))
    /// 扇形菜单顶部状态胶囊底色（用不透明色，盖在候选文字上不透出来）
    static let arcFanStatusFill = dynamic(light: rgb(230, 240, 255), dark: rgb(34, 56, 96))
    /// 扇形菜单未高亮格的底色
    static let arcFanCell = dynamic(light: .white, dark: rgb(70, 70, 74))
    /// 折叠屏展开态左右分离键盘的半区托盘底色
    static let splitBankPlate = dynamic(light: rgb(210, 213, 222, 0.78), dark: rgb(46, 46, 50, 0.88))
    /// 九宫格左侧竖条（标点/音节筛选）与展开态候选面板底色
    static let t9RailBackground = dynamic(light: rgb(196, 200, 210, 0.92), dark: rgb(54, 54, 58, 0.96))
    static let t9PanelBackground = dynamic(light: rgb(236, 237, 242, 0.96), dark: rgb(46, 46, 50, 0.96))
    static let t9PanelRailBackground = dynamic(light: rgb(218, 220, 228, 0.96), dark: rgb(38, 38, 42, 0.98))
    /// 语音悬浮浮层：浅色通透冷霜玻璃、深色暗黑磨砂玻璃
    static let voiceBackdropScrim = dynamic(light: rgb(232, 236, 244, 0.42), dark: rgb(12, 13, 18, 0.56))
    static let voiceCapsuleBackground = dynamic(light: rgb(255, 255, 255, 0.88), dark: rgb(28, 29, 34, 0.88))
    static let voiceCapsuleBorder = dynamic(light: rgb(255, 255, 255, 0.95), dark: rgb(255, 255, 255, 0.14))
    static let voicePillBackground = dynamic(light: rgb(255, 255, 255, 0.72), dark: rgb(34, 35, 42, 0.78))
    static let voicePillBorder = dynamic(light: rgb(0, 0, 0, 0.08), dark: rgb(255, 255, 255, 0.12))
    static let voiceControlFill = dynamic(light: rgb(0, 122, 255, 0.12), dark: rgb(255, 255, 255, 0.12))
    static let voiceFinishHalo = dynamic(light: rgb(0, 122, 255, 0.20), dark: rgb(255, 255, 255, 0.18))
    static let voiceWaveActive = dynamic(light: rgb(0, 114, 245, 0.95), dark: rgb(92, 168, 255, 0.98))
    static let voiceWaveTrail = dynamic(light: rgb(60, 66, 82, 0.36), dark: rgb(235, 238, 248, 0.42))
    static let voiceRecordingDot = dynamic(light: rgb(255, 59, 48, 1.0), dark: rgb(255, 69, 58, 1.0))
    static let voicePausedDot = dynamic(light: rgb(255, 149, 0, 1.0), dark: rgb(255, 159, 10, 1.0))

    // 星语整句候选：语义色与 Windows 端 cand_theme.rs 同源（nova_block_color + theme.cc）：
    // pinned→绿、corrected→紫、uncertain→橙、普通→蓝、focused→黄底黑字；饱和底色 + 白字。
    // 界面只按 flag 取色，不用置信度算颜色。
    static let novaBlue = dynamic(light: rgb(0x2f, 0x6f, 0xde), dark: rgb(0x3f, 0x82, 0xf0))
    static let novaPurple = dynamic(light: rgb(0x7b, 0x48, 0xd8), dark: rgb(0x93, 0x62, 0xea))
    static let novaOrange = dynamic(light: rgb(0xd2, 0x66, 0x24), dark: rgb(0xe0, 0x7d, 0x38))
    static let novaGreen = dynamic(light: rgb(0x1f, 0x9d, 0x6b), dark: rgb(0x2c, 0xb4, 0x7c))
    static let novaChipText = dynamic(light: .white, dark: .white)
    static let novaFocusFill = dynamic(light: rgb(0xf5, 0xc5, 0x18), dark: rgb(0xe6, 0xb6, 0x12))
    static let novaFocusText = dynamic(light: rgb(0x01, 0x01, 0x01), dark: rgb(0x14, 0x10, 0x04))
    static let novaOverlayFill = dynamic(light: rgb(248, 248, 252), dark: rgb(42, 42, 46))
    static let novaChoiceFill = dynamic(light: .white, dark: rgb(70, 70, 74))
    static let novaShareText = dynamic(light: rgb(120, 120, 128), dark: rgb(158, 158, 166))
    /// 短词内联备选的小圆角块底色：中性灰 + 白字，对齐电脑端 dim 备选与截图效果。
    static let novaAltFill = dynamic(light: rgb(0x9a, 0x9a, 0xa0), dark: rgb(0x5f, 0x5f, 0x66))
    /// 竖条备选栏当前页深色卡片（对齐 PC 版深灰备选格与参考图黑色圆角块）。
    static let novaStripMainFill = dynamic(light: rgb(38, 38, 42), dark: rgb(28, 28, 32))
    static let novaStripMainText = dynamic(light: .white, dark: .white)
    /// 竖条备选栏前后页半透明预览卡片。
    static let novaStripPreviewFill = dynamic(light: rgb(120, 120, 128, 0.42), dark: rgb(160, 160, 168, 0.34))
    static let novaStripPreviewText = dynamic(light: rgb(60, 60, 66), dark: rgb(225, 225, 232))
}
