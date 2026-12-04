import UIKit

/// 点击工具栏麦克风按钮后，在按键区原位展开的离线语音输入面板。
/// 顶部隐藏挂载 1×1 `captureContainer` 承载 Aux 提供的 `WKWebView` 收音容器；
/// 失败且需要前往主 App 下载模型或授权时，通过 `AuxBridgeLoader.shared()?.makeLinkHost` 覆盖原生 SwiftUI `Link`。
final class VoiceInputPanelView: UIView {
    struct State: Equatable {
        var phase: VoiceInputController.Phase = .idle
        var transcript = ""
        var landscape = false
    }

    private static let voiceSettingsURL = URL(string: "aipinyin://voice")!

    let captureContainer: UIView = {
        let view = UIView(frame: CGRect(x: 0, y: 0, width: 1, height: 1))
        view.backgroundColor = .clear
        view.isUserInteractionEnabled = false
        return view
    }()

    private let transcriptLabel = UILabel()
    private let haloView = UIView()
    private let micButton = UIButton(type: .system)
    private let statusLabel = UILabel()
    private let cancelButton = UIButton(type: .system)
    private let finishButton = UIButton(type: .system)
    private let openAppButton = UIButton(type: .system)

    private var openAppLinkHost: AuxLinkHostControlling?
    private var state = State()

    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    var onFinish: (() -> Void)?
    var onCancel: (() -> Void)?

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = KeyboardTheme.background

        addSubview(captureContainer)

        transcriptLabel.font = .systemFont(ofSize: 20, weight: .regular)
        transcriptLabel.textAlignment = .center
        transcriptLabel.numberOfLines = 3
        transcriptLabel.lineBreakMode = .byTruncatingHead
        addSubview(transcriptLabel)

        haloView.backgroundColor = KeyboardTheme.panelAccentFill
        haloView.isUserInteractionEnabled = false
        addSubview(haloView)

        micButton.backgroundColor = KeyboardTheme.accent
        micButton.tintColor = KeyboardTheme.accentText
        micButton.addAction(UIAction { [weak self] _ in
            guard let self else { return }
            if case .failed = self.state.phase { return }
            self.onFinish?()
        }, for: .touchUpInside)
        addSubview(micButton)

        statusLabel.font = .systemFont(ofSize: 13, weight: .regular)
        statusLabel.textColor = KeyboardTheme.secondaryText
        statusLabel.textAlignment = .center
        statusLabel.numberOfLines = 3
        statusLabel.lineBreakMode = .byWordWrapping
        addSubview(statusLabel)

        styleActionButton(cancelButton, prominent: false)
        cancelButton.addAction(UIAction { [weak self] _ in self?.onCancel?() }, for: .touchUpInside)
        addSubview(cancelButton)

        styleActionButton(finishButton, prominent: true)
        finishButton.setTitle("完成", for: .normal)
        finishButton.addAction(UIAction { [weak self] _ in self?.onFinish?() }, for: .touchUpInside)
        addSubview(finishButton)

        styleActionButton(openAppButton, prominent: true)
        openAppButton.setTitle("去 App 设置", for: .normal)
        openAppButton.isHidden = true
        addSubview(openAppButton)

        apply(state)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func installLinkHost(in parent: UIViewController) {
        guard openAppLinkHost == nil, let bridge = AuxBridgeLoader.shared() else { return }
        let host = bridge.makeLinkHost(
            destination: Self.voiceSettingsURL,
            isInteractive: false,
            accessibilityLabel: "去 App 设置",
            accessibilityValue: "打开 AI 拼音 App 配置语音模型或麦克风权限",
            onPressChanged: { [weak self] pressed in
                self?.openAppButton.alpha = pressed ? 0.72 : 1.0
            }
        )
        let vc = host.viewController
        parent.addChild(vc)
        addSubview(vc.view)
        vc.didMove(toParent: parent)
        openAppLinkHost = host
        syncLinkHost()
    }

    func removeLinkHost() {
        guard let host = openAppLinkHost else { return }
        let vc = host.viewController
        vc.willMove(toParent: nil)
        vc.view.removeFromSuperview()
        vc.removeFromParent()
        openAppLinkHost = nil
    }

    func apply(_ newState: State) {
        state = newState
        let isLandscape = newState.landscape

        switch newState.phase {
        case .idle, .preparing:
            showActiveUI(
                status: "正在准备…",
                micSymbol: "mic.fill",
                micEnabled: true,
                finishEnabled: true
            )
        case .listening:
            showActiveUI(
                status: "正在聆听 · 本机离线识别",
                micSymbol: "mic.fill",
                micEnabled: true,
                finishEnabled: true
            )
        case .finalizing:
            showActiveUI(
                status: "正在识别…",
                micSymbol: "waveform",
                micEnabled: false,
                finishEnabled: false
            )
            resetHalo()
        case .polishing:
            showActiveUI(
                status: "AI 整理中…（点完成跳过）",
                micSymbol: "sparkles",
                micEnabled: true,
                finishEnabled: true
            )
            resetHalo()
        case .failed(let failure):
            transcriptLabel.isHidden = true
            haloView.isHidden = true
            resetHalo()

            micButton.isEnabled = false
            micButton.backgroundColor = KeyboardTheme.panelCardActive
            micButton.tintColor = KeyboardTheme.secondaryText
            micButton.setImage(
                KeyboardSymbolCache.image(named: "mic.slash", pointSize: isLandscape ? 20 : 26),
                for: .normal
            )
            micButton.accessibilityLabel = "语音输入不可用"

            statusLabel.text = failure.message
            statusLabel.textColor = KeyboardTheme.keyText

            cancelButton.setTitle("返回键盘", for: .normal)
            finishButton.isHidden = true
            openAppButton.isHidden = !failure.showsOpenAppLink
        }

        syncLinkHost()
        setNeedsLayout()
    }

    func setLevel(_ level: Float) {
        guard case .listening = state.phase else { return }
        let clamped = max(0, min(CGFloat(level) * 6, 0.6))
        let scale = 1.0 + clamped
        UIView.animate(
            withDuration: 0.08,
            delay: 0,
            options: [.beginFromCurrentState, .allowUserInteraction, .curveEaseOut]
        ) {
            self.haloView.transform = CGAffineTransform(scaleX: scale, y: scale)
        }
    }

    private func showActiveUI(
        status: String,
        micSymbol: String,
        micEnabled: Bool,
        finishEnabled: Bool
    ) {
        let isLandscape = state.landscape
        transcriptLabel.isHidden = false
        if state.transcript.isEmpty {
            transcriptLabel.text = "请开始说话"
            transcriptLabel.textColor = KeyboardTheme.secondaryText
        } else {
            transcriptLabel.text = state.transcript
            transcriptLabel.textColor = KeyboardTheme.keyText
        }

        haloView.isHidden = false
        micButton.isEnabled = micEnabled
        micButton.backgroundColor = KeyboardTheme.accent
        micButton.tintColor = KeyboardTheme.accentText
        micButton.setImage(
            KeyboardSymbolCache.image(named: micSymbol, pointSize: isLandscape ? 20 : 26),
            for: .normal
        )
        micButton.accessibilityLabel = "完成语音输入"

        statusLabel.text = status
        statusLabel.textColor = KeyboardTheme.secondaryText

        cancelButton.setTitle("取消", for: .normal)
        finishButton.isHidden = false
        finishButton.isEnabled = finishEnabled
        finishButton.alpha = finishEnabled ? 1.0 : 0.55
        openAppButton.isHidden = true
    }

    private func resetHalo() {
        haloView.transform = .identity
    }

    private func styleActionButton(_ button: UIButton, prominent: Bool) {
        button.titleLabel?.font = .systemFont(ofSize: 15, weight: prominent ? .semibold : .medium)
        button.layer.cornerRadius = 10
        button.layer.cornerCurve = .continuous
        if prominent {
            button.backgroundColor = KeyboardTheme.accent
            button.setTitleColor(KeyboardTheme.accentText, for: .normal)
        } else {
            button.backgroundColor = KeyboardTheme.panelCardActive
            button.setTitleColor(KeyboardTheme.keyText, for: .normal)
        }
    }

    private func syncLinkHost() {
        guard let host = openAppLinkHost else { return }
        let visible = !openAppButton.isHidden
        host.viewController.view.isHidden = !visible
        host.update(
            destination: Self.voiceSettingsURL,
            isInteractive: visible,
            accessibilityLabel: "去 App 设置",
            accessibilityValue: "打开 AI 拼音 App 配置语音模型或麦克风权限",
            onPressChanged: { [weak self] pressed in
                self?.openAppButton.alpha = pressed ? 0.72 : 1.0
            }
        )
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        captureContainer.frame = CGRect(x: 0, y: 0, width: 1, height: 1)

        let sidePad = horizontalInset + 16
        let contentWidth = max(0, bounds.width - sidePad * 2)
        let isLandscape = state.landscape
        let bottomPad: CGFloat = isLandscape ? 8 : 14
        let buttonHeight: CGFloat = isLandscape ? 36 : 42
        let buttonY = max(0, bounds.height - bottomPad - buttonHeight)
        let buttonGap: CGFloat = 12
        let halfButtonW = max(0, (contentWidth - buttonGap) / 2)

        if !finishButton.isHidden {
            cancelButton.frame = CGRect(x: sidePad, y: buttonY, width: halfButtonW, height: buttonHeight)
            finishButton.frame = CGRect(x: cancelButton.frame.maxX + buttonGap, y: buttonY, width: halfButtonW, height: buttonHeight)
            openAppButton.frame = .zero
        } else if !openAppButton.isHidden {
            cancelButton.frame = CGRect(x: sidePad, y: buttonY, width: halfButtonW, height: buttonHeight)
            openAppButton.frame = CGRect(x: cancelButton.frame.maxX + buttonGap, y: buttonY, width: halfButtonW, height: buttonHeight)
            finishButton.frame = .zero
        } else {
            let singleW = min(contentWidth, 200)
            cancelButton.frame = CGRect(
                x: (bounds.width - singleW) / 2,
                y: buttonY,
                width: singleW,
                height: buttonHeight
            )
            finishButton.frame = .zero
            openAppButton.frame = .zero
        }

        if let linkView = openAppLinkHost?.viewController.view {
            linkView.frame = openAppButton.frame
            bringSubviewToFront(linkView)
        }

        let diameter: CGFloat = isLandscape ? 48 : 64
        let topZoneHeight = max(0, buttonY - (isLandscape ? 6 : 10))
        let isFailed: Bool
        if case .failed = state.phase { isFailed = true } else { isFailed = false }

        if isFailed {
            let statusSize = statusLabel.sizeThatFits(CGSize(width: contentWidth, height: 72))
            let spacing: CGFloat = isLandscape ? 6 : 10
            let groupH = diameter + spacing + statusSize.height
            let groupTop = max(6, (topZoneHeight - groupH) / 2)
            micButton.frame = CGRect(
                x: (bounds.width - diameter) / 2,
                y: groupTop,
                width: diameter,
                height: diameter
            )
            micButton.layer.cornerRadius = diameter / 2
            statusLabel.frame = CGRect(
                x: sidePad,
                y: micButton.frame.maxY + spacing,
                width: contentWidth,
                height: min(statusSize.height, max(0, buttonY - micButton.frame.maxY - spacing - 4))
            )
        } else {
            let topPad: CGFloat = isLandscape ? 4 : 8
            let statusH: CGFloat = 18
            let statusY = max(topPad + diameter, buttonY - (isLandscape ? 6 : 10) - statusH)
            statusLabel.frame = CGRect(x: sidePad, y: statusY, width: contentWidth, height: statusH)

            let micY = max(topPad, statusY - (isLandscape ? 6 : 10) - diameter)
            micButton.frame = CGRect(
                x: (bounds.width - diameter) / 2,
                y: micY,
                width: diameter,
                height: diameter
            )
            micButton.layer.cornerRadius = diameter / 2

            let haloDiameter = diameter + (isLandscape ? 14 : 18)
            haloView.bounds = CGRect(x: 0, y: 0, width: haloDiameter, height: haloDiameter)
            haloView.center = micButton.center
            haloView.layer.cornerRadius = haloDiameter / 2

            let transcriptHeight = max(0, micY - topPad - (isLandscape ? 4 : 8))
            transcriptLabel.frame = CGRect(
                x: sidePad,
                y: topPad,
                width: contentWidth,
                height: transcriptHeight
            )
        }
    }
}
