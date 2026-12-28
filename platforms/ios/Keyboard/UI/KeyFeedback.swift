import UIKit

/// 按键音和触感。
/// 按键音走 UIDevice.playInputClick()（需要根视图实现 UIInputViewAudioFeedback；第三方键盘只有开了完全访问才真的响）；
/// 触感只在开了完全访问且设置里打开时才用。
final class KeyFeedback {
    /// 冷启动尚未读入设置前默认静音，避免用户关了按键音时首帧极早触摸误响；读入设置后立即按真实开关同步
    private(set) var clickEnabled = false
    private(set) var hapticsEnabled = false
    private var generator: UIImpactFeedbackGenerator?
    private var style: IMESettings.HapticStyle = .system
    private var intensity: CGFloat = 0.45
    private var trackpadActivateGenerator: UIImpactFeedbackGenerator?
    private var trackpadStepGenerator: UISelectionFeedbackGenerator?
    private var deleteStepGenerator: UISelectionFeedbackGenerator?
    private var deleteBurstGenerator: UIImpactFeedbackGenerator?
    private weak var view: UIView?

    init(view: UIView) {
        self.view = view
    }

    func configure(settings: IMESettings, hasFullAccess: Bool) {
        clickEnabled = settings.keyClickSound
        hapticsEnabled = settings.haptics && hasFullAccess
        if style != settings.hapticStyle {
            style = settings.hapticStyle
            generator = nil
        }
        if !hapticsEnabled {
            generator = nil
            trackpadActivateGenerator = nil
            trackpadStepGenerator = nil
            deleteStepGenerator = nil
            deleteBurstGenerator = nil
        } else if generator == nil, let view {
            let impact: UIImpactFeedbackGenerator.FeedbackStyle
            switch style {
            case .system: impact = .light; intensity = 0.45
            case .light: impact = .light; intensity = 0.25
            case .medium: impact = .medium; intensity = 0.7
            case .heavy: impact = .heavy; intensity = 1
            }
            generator = UIImpactFeedbackGenerator(style: impact, view: view)
            generator?.prepare()
        }
    }

    func keyDown() {
        if clickEnabled { UIDevice.current.playInputClick() }
        guard hapticsEnabled, let generator else { return }
        generator.impactOccurred(intensity: intensity)
        generator.prepare()
    }

    /// 长按空格进入触控板光标控制时的触感确认
    func trackpadActivated() {
        guard hapticsEnabled, let view else { return }
        if trackpadActivateGenerator == nil {
            trackpadActivateGenerator = UIImpactFeedbackGenerator(style: .medium, view: view)
        }
        trackpadActivateGenerator?.impactOccurred()
        if trackpadStepGenerator == nil {
            trackpadStepGenerator = UISelectionFeedbackGenerator(view: view)
        }
        trackpadStepGenerator?.prepare()
    }

    /// 触控板滑动每移动一格光标时的细腻步进触感
    func trackpadStep() {
        guard hapticsEnabled, let view else { return }
        if trackpadStepGenerator == nil {
            trackpadStepGenerator = UISelectionFeedbackGenerator(view: view)
        }
        trackpadStepGenerator?.selectionChanged()
    }

    // MARK: - 删除键滑动

    /// 刚进入滑动删除：轻敲一下，告诉用户「现在滑的是删除量」
    func deleteSlideBegan() {
        guard hapticsEnabled, let view else { return }
        if deleteBurstGenerator == nil {
            deleteBurstGenerator = UIImpactFeedbackGenerator(style: .light, view: view)
        }
        deleteBurstGenerator?.impactOccurred()
        if deleteStepGenerator == nil {
            deleteStepGenerator = UISelectionFeedbackGenerator(view: view)
        }
        deleteStepGenerator?.prepare()
    }

    /// 滑动删除每删 / 还原一个字符的步进触感
    func deleteStep() {
        guard hapticsEnabled, let view else { return }
        if deleteStepGenerator == nil {
            deleteStepGenerator = UISelectionFeedbackGenerator(view: view)
        }
        deleteStepGenerator?.selectionChanged()
    }

    /// 上滑清空 / 下滑撤销整批的力度触感
    func deleteBurst() {
        guard hapticsEnabled, let view else { return }
        if deleteBurstGenerator == nil {
            deleteBurstGenerator = UIImpactFeedbackGenerator(style: .medium, view: view)
        }
        deleteBurstGenerator?.impactOccurred()
    }
}
