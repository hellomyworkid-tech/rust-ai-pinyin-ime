import UIKit

/// 点击工具栏麦克风按钮后，在按键区原位展开的离线语音输入面板。
/// - 顶部隐藏挂载 2×2 `captureContainer` 承载 Aux 提供的 `WKWebView` 收音与防息屏容器；
/// - 实时转写区采用零省略号（`numberOfLines = 0`）多行滚动视窗：短句居中，多行左对齐并自动平滑跟随最新识别末尾，同时支持手指上下回看全文，超长滚动时边缘平滑渐隐；
/// - 失败且需要前往主 App 下载模型或授权时，通过 `AuxBridgeLoader.shared()?.makeLinkHost` 覆盖原生 SwiftUI `Link`。
final class VoiceInputPanelView: UIView, UIScrollViewDelegate {
    struct State: Equatable {
        var phase: VoiceInputController.Phase = .idle
        var transcript = ""
        var landscape = false
    }

    private static let voiceSettingsURL = URL(string: "aipinyin://voice")!

    let captureContainer: UIView = {
        let view = UIView(frame: CGRect(x: 0, y: 0, width: 2, height: 2))
        view.backgroundColor = .clear
        view.isUserInteractionEnabled = false
        return view
    }()

    private let haloView = UIView()
    private let transcriptContainer = UIView()
    private let transcriptScrollView = UIScrollView()
    private let transcriptLabel = UILabel()
    private let fadeMaskLayer = CAGradientLayer()

    private let micButton = UIButton(type: .system)
    private let statusLabel = UILabel()
    private let cancelButton = UIButton(type: .system)
    private let finishButton = UIButton(type: .system)
    private let openAppButton = UIButton(type: .system)

    private var openAppLinkHost: AuxLinkHostControlling?
    private var state = State()
    private var lastRenderedTranscript = ""
    private var shouldScrollToBottomOnLayout = false
    private var userScrolledUp = false

    var horizontalInset: CGFloat = 0 {
        didSet { if horizontalInset != oldValue { setNeedsLayout() } }
    }

    var onFinish: (() -> Void)?
    var onCancel: (() -> Void)?

    // MARK: - 测试只读检查属性

    var displayedTranscriptText: String {
        transcriptLabel.attributedText?.string ?? transcriptLabel.text ?? ""
    }

    var isTranscriptScrollable: Bool {
        transcriptScrollView.isScrollEnabled
            && transcriptScrollView.contentSize.height > transcriptScrollView.bounds.height + 1
    }

    var transcriptContentOffsetY: CGFloat {
        transcriptScrollView.contentOffset.y
    }

    var transcriptMaxOffsetY: CGFloat {
        max(0, transcriptScrollView.contentSize.height - transcriptScrollView.bounds.height)
    }

    var hasTranscriptFadeMask: Bool {
        transcriptContainer.layer.mask != nil
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = KeyboardTheme.background

        addSubview(captureContainer)

        haloView.backgroundColor = KeyboardTheme.panelAccentFill
        haloView.isUserInteractionEnabled = false
        addSubview(haloView)

        transcriptContainer.backgroundColor = .clear
        transcriptContainer.clipsToBounds = true
        addSubview(transcriptContainer)

        transcriptScrollView.backgroundColor = .clear
        transcriptScrollView.showsHorizontalScrollIndicator = false
        transcriptScrollView.showsVerticalScrollIndicator = true
        transcriptScrollView.alwaysBounceVertical = false
        transcriptScrollView.delaysContentTouches = false
        transcriptScrollView.delegate = self
        transcriptScrollView.hideEdgeEffects()
        transcriptContainer.addSubview(transcriptScrollView)

        transcriptLabel.numberOfLines = 0
        transcriptLabel.lineBreakMode = .byWordWrapping
        transcriptScrollView.addSubview(transcriptLabel)

        fadeMaskLayer.startPoint = CGPoint(x: 0.5, y: 0.0)
        fadeMaskLayer.endPoint = CGPoint(x: 0.5, y: 1.0)

        micButton.backgroundColor = KeyboardTheme.accent
        micButton.tintColor = KeyboardTheme.accentText
        micButton.addAction(UIAction { [weak self] _ in
            guard let self else { return }
            if case .failed = self.state.phase { return }
            self.onFinish?()
        }, for: .touchUpInside)
        addSubview(micButton)

        statusLabel.font = .systemFont(ofSize: 12.5, weight: .regular)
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
        let transcriptChanged = newState.transcript != lastRenderedTranscript
        if newState.transcript.isEmpty {
            userScrolledUp = false
            shouldScrollToBottomOnLayout = false
            lastRenderedTranscript = ""
        } else if transcriptChanged {
            lastRenderedTranscript = newState.transcript
            if !userScrolledUp {
                shouldScrollToBottomOnLayout = true
            }
        }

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
            transcriptContainer.isHidden = true
            transcriptContainer.layer.mask = nil
            haloView.isHidden = true
            resetHalo()

            micButton.isEnabled = false
            micButton.backgroundColor = KeyboardTheme.panelCardActive
            micButton.tintColor = KeyboardTheme.secondaryText
            micButton.setImage(
                KeyboardSymbolCache.image(named: "mic.slash", pointSize: isLandscape ? 18 : 22),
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
        let clamped = max(0, min(CGFloat(level) * 5.0, 0.34))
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
        transcriptContainer.isHidden = false

        haloView.isHidden = false
        micButton.isEnabled = micEnabled
        micButton.backgroundColor = KeyboardTheme.accent
        micButton.tintColor = KeyboardTheme.accentText
        micButton.setImage(
            KeyboardSymbolCache.image(named: micSymbol, pointSize: isLandscape ? 18 : 22),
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

    // MARK: - UIScrollViewDelegate

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        guard scrollView === transcriptScrollView else { return }
        if scrollView.isTracking || scrollView.isDragging || scrollView.isDecelerating {
            let maxOffset = max(0, scrollView.contentSize.height - scrollView.bounds.height)
            userScrolledUp = (maxOffset - scrollView.contentOffset.y) > 20
        }
        updateTranscriptFadeMask()
    }

    // MARK: - 布局

    override func layoutSubviews() {
        super.layoutSubviews()
        captureContainer.frame = CGRect(x: 0, y: 0, width: 2, height: 2)

        let sidePad = horizontalInset + 16
        let contentWidth = max(0, bounds.width - sidePad * 2)
        let isLandscape = state.landscape
        let bottomPad: CGFloat = isLandscape ? 6 : 10
        let buttonHeight: CGFloat = isLandscape ? 32 : 38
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

        let isFailed: Bool
        if case .failed = state.phase { isFailed = true } else { isFailed = false }

        if isFailed {
            let diameter: CGFloat = isLandscape ? 44 : 56
            let topZoneHeight = max(0, buttonY - (isLandscape ? 6 : 10))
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
            let topPad: CGFloat = isLandscape ? 4 : 6
            let diameter: CGFloat = isLandscape ? 38 : 48
            let statusH: CGFloat = isLandscape ? 15 : 16
            let statusY = max(topPad + diameter, buttonY - (isLandscape ? 4 : 6) - statusH)
            statusLabel.frame = CGRect(x: sidePad, y: statusY, width: contentWidth, height: statusH)

            let micY = max(topPad, statusY - (isLandscape ? 3 : 4) - diameter)
            micButton.frame = CGRect(
                x: (bounds.width - diameter) / 2,
                y: micY,
                width: diameter,
                height: diameter
            )
            micButton.layer.cornerRadius = diameter / 2

            let haloDiameter = diameter + (isLandscape ? 10 : 14)
            haloView.bounds = CGRect(x: 0, y: 0, width: haloDiameter, height: haloDiameter)
            haloView.center = micButton.center
            haloView.layer.cornerRadius = haloDiameter / 2

            let transcriptHeight = max(0, micY - topPad - (isLandscape ? 5 : 8))
            transcriptContainer.frame = CGRect(
                x: sidePad,
                y: topPad,
                width: contentWidth,
                height: transcriptHeight
            )
            transcriptScrollView.frame = transcriptContainer.bounds
            layoutTranscriptContent()
        }
    }

    private func layoutTranscriptContent() {
        let viewportW = transcriptScrollView.bounds.width
        let viewportH = transcriptScrollView.bounds.height
        guard viewportW > 8, viewportH > 4 else {
            transcriptLabel.frame = .zero
            transcriptScrollView.contentSize = .zero
            transcriptContainer.layer.mask = nil
            return
        }

        let isLandscape = state.landscape
        let textInsetX: CGFloat = 4
        let availableTextW = max(1, viewportW - textInsetX * 2)

        if state.transcript.isEmpty {
            transcriptLabel.attributedText = nil
            transcriptLabel.font = .systemFont(ofSize: isLandscape ? 16 : 18, weight: .regular)
            transcriptLabel.textColor = KeyboardTheme.secondaryText
            transcriptLabel.textAlignment = .center
            transcriptLabel.text = "请开始说话"
            let fitted = transcriptLabel.sizeThatFits(CGSize(width: availableTextW, height: viewportH))
            let h = ceil(min(viewportH, fitted.height))
            transcriptLabel.frame = CGRect(
                x: textInsetX,
                y: floor((viewportH - h) / 2),
                width: availableTextW,
                height: h
            )
            transcriptScrollView.isScrollEnabled = false
            transcriptScrollView.contentSize = CGSize(width: viewportW, height: viewportH)
            transcriptScrollView.contentOffset = .zero
            transcriptContainer.layer.mask = nil
            return
        }

        let font = UIFont.systemFont(ofSize: isLandscape ? 16 : 17.5, weight: .regular)
        let singleLineW = (state.transcript as NSString).size(withAttributes: [.font: font]).width
        let isSingleLine = singleLineW <= availableTextW && !state.transcript.contains("\n")

        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byWordWrapping
        style.alignment = isSingleLine ? .center : .left
        style.lineSpacing = isSingleLine ? 0 : (isLandscape ? 2.5 : 3.5)

        let attr = NSAttributedString(
            string: state.transcript,
            attributes: [
                .font: font,
                .foregroundColor: KeyboardTheme.keyText,
                .paragraphStyle: style,
            ]
        )
        transcriptLabel.attributedText = attr

        let fitted = transcriptLabel.sizeThatFits(
            CGSize(width: availableTextW, height: .greatestFiniteMagnitude)
        )
        let textH = ceil(fitted.height)
        let verticalPad: CGFloat = 2

        if textH + verticalPad * 2 <= viewportH {
            transcriptLabel.frame = CGRect(
                x: textInsetX,
                y: floor((viewportH - textH) / 2),
                width: availableTextW,
                height: textH
            )
            transcriptScrollView.isScrollEnabled = false
            transcriptScrollView.contentSize = CGSize(width: viewportW, height: viewportH)
            transcriptScrollView.contentOffset = .zero
            shouldScrollToBottomOnLayout = false
            userScrolledUp = false
            transcriptContainer.layer.mask = nil
        } else {
            let contentH = textH + verticalPad * 2
            transcriptLabel.frame = CGRect(
                x: textInsetX,
                y: verticalPad,
                width: availableTextW,
                height: textH
            )
            transcriptScrollView.isScrollEnabled = true
            transcriptScrollView.contentSize = CGSize(width: viewportW, height: contentH)

            let maxOffset = max(0, contentH - viewportH)
            if shouldScrollToBottomOnLayout && !userScrolledUp {
                shouldScrollToBottomOnLayout = false
                transcriptScrollView.setContentOffset(CGPoint(x: 0, y: maxOffset), animated: false)
            } else if transcriptScrollView.contentOffset.y > maxOffset {
                transcriptScrollView.setContentOffset(CGPoint(x: 0, y: maxOffset), animated: false)
            }
            updateTranscriptFadeMask()
        }
    }

    private func updateTranscriptFadeMask() {
        let viewportH = transcriptContainer.bounds.height
        let contentH = transcriptScrollView.contentSize.height
        guard viewportH > 16, contentH > viewportH + 1 else {
            transcriptContainer.layer.mask = nil
            return
        }

        let offsetY = transcriptScrollView.contentOffset.y
        let maxOffset = max(0, contentH - viewportH)
        let fadeTop = offsetY > 2
        let fadeBottom = offsetY < maxOffset - 2

        guard fadeTop || fadeBottom else {
            transcriptContainer.layer.mask = nil
            return
        }

        let topStop = NSNumber(value: Double(min(0.20, 12.0 / viewportH)))
        let bottomStop = NSNumber(value: Double(max(0.80, 1.0 - 10.0 / viewportH)))
        let clear = UIColor.clear.cgColor
        let opaque = UIColor.black.cgColor

        CATransaction.begin()
        CATransaction.setDisableActions(true)
        fadeMaskLayer.frame = transcriptContainer.bounds
        fadeMaskLayer.colors = [
            fadeTop ? clear : opaque,
            opaque,
            opaque,
            fadeBottom ? clear : opaque,
        ]
        fadeMaskLayer.locations = [0.0, topStop, bottomStop, 1.0]
        if transcriptContainer.layer.mask !== fadeMaskLayer {
            transcriptContainer.layer.mask = fadeMaskLayer
        }
        CATransaction.commit()
    }
}
