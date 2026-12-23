import UIKit

/// 键盘配色，浅色 / 深色自动切换。
///
/// 深浅只跟系统给键盘的界面风格走：输入框或 App 要求深色键盘时（例如主屏幕搜索），系统会把这个风格一起改成深色，
/// 键盘下方由系统画的那一条也是同一个来源，两边始终一致。
///
/// 不要拿 `textDocumentProxy.keyboardAppearance` 去覆盖它。App 进后台时系统会把 App 短暂切成深色（给多任务界面拍快照），
/// iOS 27.3 上这个值常常就停在那一刻的「深色」，回到前台也不更正，结果是在浅色 App 里按键区忽然变深、下方那一条还是浅的。
enum KeyboardTheme {
    private static func dynamic(light: UIColor, dark: UIColor) -> UIColor {
        UIColor { $0.userInterfaceStyle == .dark ? dark : light }
    }

    private static func rgb(_ r: CGFloat, _ g: CGFloat, _ b: CGFloat, _ a: CGFloat = 1) -> UIColor {
        UIColor(red: r / 255, green: g / 255, blue: b / 255, alpha: a)
    }

    /// 与系统在键盘下方画的那一条（地球键、麦克风）同色，衔接处看不出分界
    static let background = dynamic(light: rgb(224, 225, 232), dark: rgb(32, 32, 32))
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
}
