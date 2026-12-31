import UIKit

/// 实时滚动声纹条带：将原始麦克风 RMS 经对数 dB 映射（-58 dBFS .. -18 dBFS）为 18 根自适应高度圆角竖条，
/// 轻声手持说话也能清晰律动；暂停时定格降透明度，准备/识别/整理阶段以轻柔呼吸波反馈处理中状态。
private final class VoiceWaveformView: UIView {
    enum Mode: Equatable {
        case live
        case paused
        case processing
    }

    private static let barCount = 18
    private static let barWidth: CGFloat = 2.6
    private static let minBarHeight: CGFloat = 3.0
    private static let sampleInterval: CFTimeInterval = 0.048

    private var barLayers: [CALayer] = []
    private var samples = [CGFloat](repeating: 0, count: VoiceWaveformView.barCount)
    private var lastSampleTime: CFTimeInterval = 0
    private var mode: Mode = .processing
    nonisolated(unsafe) private var processingTimer: Timer?
    private var processingStep: Int = 0

    override init(frame: CGRect) {
        super.init(frame: frame)
        isUserInteractionEnabled = false
        for _ in 0..<Self.barCount {
            let bar = CALayer()
            bar.cornerRadius = Self.barWidth / 2
            layer.addSublayer(bar)
            barLayers.append(bar)
        }
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.updateBars(animated: false)
        }
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    deinit {
        processingTimer?.invalidate()
    }

    override func willMove(toWindow newWindow: UIWindow?) {
        super.willMove(toWindow: newWindow)
        if newWindow == nil {
            stopProcessingPulse()
        } else if mode == .processing {
            startProcessingPulse()
        }
    }

    func setMode(_ newMode: Mode) {
        guard mode != newMode else { return }
        mode = newMode
        if newMode == .processing && window != nil {
            startProcessingPulse()
        } else {
            stopProcessingPulse()
        }
        updateBars(animated: true)
    }

    func reset() {
        samples = [CGFloat](repeating: 0, count: Self.barCount)
        lastSampleTime = 0
        processingStep = 0
        updateBars(animated: false)
    }

    /// 推入最新一帧原始 RMS（0..1），经对数 dB 曲线归一后向左滚动一条声纹历史。
    func pushLevel(_ rawRMS: Float) {
        guard mode == .live else { return }
        let now = CACurrentMediaTime()
        if now - lastSampleTime < Self.sampleInterval {
            return
        }
        lastSampleTime = now

        let db = 20.0 * log10(max(Double(rawRMS), 1e-5))
        // -58 dBFS 起跳（兼容未开 AGC 的轻声手持收音），-18 dBFS 达到满幅
        let normalized = CGFloat(max(0.0, min(1.0, (db + 58.0) / 40.0)))
        let shaped = pow(normalized, 0.85)

        if samples.count == Self.barCount {
            samples.removeFirst()
            samples.append(shaped)
        }
        updateBars(animated: true)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        updateBars(animated: false)
    }

    private func startProcessingPulse() {
        processingTimer?.invalidate()
        processingStep = 0
        processingTimer = Timer.scheduledTimer(withTimeInterval: 0.09, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, self.mode == .processing else { return }
                self.processingStep &+= 1
                self.updateBars(animated: true)
            }
        }
    }

    private func stopProcessingPulse() {
        processingTimer?.invalidate()
        processingTimer = nil
    }

    private func updateBars(animated: Bool) {
        let w = bounds.width
        let h = bounds.height
        guard w > 4, h > 4 else { return }

        let count = barLayers.count
        let totalBarW = CGFloat(count) * Self.barWidth
        let gap = count > 1 ? max(1.5, (w - totalBarW) / CGFloat(count - 1)) : 0
        let actualTotalW = totalBarW + gap * CGFloat(max(0, count - 1))
        let startX = floor((w - actualTotalW) / 2)
        let maxH = max(Self.minBarHeight, h - 2)
        let centerY = h / 2

        let activeColor = KeyboardTheme.voiceWaveActive.resolvedColor(with: traitCollection)
        let trailColor = KeyboardTheme.voiceWaveTrail.resolvedColor(with: traitCollection)

        CATransaction.begin()
        CATransaction.setDisableActions(!animated)
        CATransaction.setAnimationDuration(0.08)

        for (i, bar) in barLayers.enumerated() {
            let amp: CGFloat
            switch mode {
            case .live, .paused:
                amp = samples[i]
            case .processing:
                let phase = Double(i) * 0.45 - Double(processingStep) * 0.55
                amp = CGFloat(0.16 + 0.24 * (0.5 + 0.5 * sin(phase)))
            }

            let barH = Self.minBarHeight + amp * (maxH - Self.minBarHeight)
            let x = startX + CGFloat(i) * (Self.barWidth + gap)
            bar.frame = CGRect(x: x, y: centerY - barH / 2, width: Self.barWidth, height: barH)

            // 右侧为最新声纹，按活跃度平滑过渡到 AI 拼音主题蓝；暂停时统一降低饱和与透明度
            let recency = CGFloat(i) / CGFloat(max(1, count - 1))
            let emphasis = mode == .paused ? 0.0 : min(1.0, amp * 1.15 * (0.35 + 0.65 * recency))
            bar.backgroundColor = blendColor(from: trailColor, to: activeColor, t: emphasis).cgColor
            bar.opacity = mode == .paused ? 0.48 : 1.0
        }

        CATransaction.commit()
    }

    private func blendColor(from c1: UIColor, to c2: UIColor, t: CGFloat) -> UIColor {
        let clamped = max(0, min(1, t))
        var r1: CGFloat = 0, g1: CGFloat = 0, b1: CGFloat = 0, a1: CGFloat = 0
        var r2: CGFloat = 0, g2: CGFloat = 0, b2: CGFloat = 0, a2: CGFloat = 0
        c1.getRed(&r1, green: &g1, blue: &b1, alpha: &a1)
        c2.getRed(&r2, green: &g2, blue: &b2, alpha: &a2)
        return UIColor(
            red: r1 + (r2 - r1) * clamped,
            green: g1 + (g2 - g1) * clamped,
            blue: b1 + (b2 - b1) * clamped,
            alpha: a1 + (a2 - a1) * clamped
        )
    }
}

/// 转写文字，只画看得见的那一截。整段画成一张图的话，说得越久占的内存越多，识别连着更新几次还会同时留好几张
/// （iPhone 16 Pro Max 实测：说到 1 分钟，更新的那一秒多用 5 MB，说到 3 分钟是 15 MB）
private final class TranscriptLabel: UILabel {
    /// 整段文字画在哪（按自己的坐标），可以比自己高
    var textFrame = CGRect.zero {
        didSet { if textFrame != oldValue { setNeedsDisplay() } }
    }

    override func drawText(in rect: CGRect) {
        super.drawText(in: textFrame)
    }
}

/// 覆盖整块键盘区域的毛玻璃悬浮语音输入层：
/// - 底层真实保留当前键盘（全键盘/九宫格/折叠展开）并透过 `UIVisualEffectView` 柔和虚化；
/// - 顶部悬浮操作条：左上角轻量引擎徽章 + 顶部居中「✕ 取消」胶囊 + 右上角高辨识圆形主发送按钮（就近贴合麦克风热区）；
/// - 中央悬浮录音主胶囊：左侧暂停/继续圆钮 + 中间动态滚动声纹 + 右侧录制状态圆点与等宽时长计时；
/// - 一旦出现实时转写文本，录音胶囊优雅下移，上方无缝展开零省略号多行可滚动预览窗；
/// - 失败且需前往主 App 配置权限或模型时，继续通过 `AuxBridgeLoader` 挂载原生 SwiftUI `Link`。
final class VoiceInputPanelView: UIView, UIScrollViewDelegate {
    struct State: Equatable {
        var phase: VoiceInputController.Phase = .idle
        var transcript = ""
        var landscape = false
        var asrMode: IMESettings.VoiceASRMode = .apple
        var elapsedSeconds: Int = 0
        /// 这次录音还能录几秒
        var secondsLeft: Int = VoiceInputController.maxDuration
    }

    private static let voiceSettingsURL = URL(string: "aipinyin://voice")!

    /// 录到上限前最后这么多秒，在下面倒数
    private static let countdown = 15
    private static func secondsLeft(_ state: State) -> Int? {
        state.phase == .listening && state.secondsLeft <= countdown ? state.secondsLeft : nil
    }

    let captureContainer: UIView = {
        let view = UIView(frame: CGRect(x: 0, y: 0, width: 2, height: 2))
        view.backgroundColor = .clear
        view.isUserInteractionEnabled = false
        return view
    }()

    // MARK: - 背景虚化层

    private let blurView = UIVisualEffectView(effect: UIBlurEffect(style: .systemChromeMaterial))
    private let scrimView = UIView()

    // MARK: - 顶部悬浮控制条

    private let engineBadge = UIView()
    private let engineBadgeIcon = UIImageView()
    private let engineBadgeLabel = UILabel()
    private let cancelButton = UIButton(type: .system)
    private let finishHaloView = UIView()
    private let finishButton = UIButton(type: .system)

    // MARK: - 实时转写滚动区

    private let transcriptContainer = UIView()
    private let transcriptScrollView = UIScrollView()
    private let transcriptLabel = TranscriptLabel()
    /// 整段文字放在滚动区的哪里
    private var transcriptTextFrame = CGRect.zero
    private let fadeMaskLayer = CAGradientLayer()

    // MARK: - 居中悬浮录音主胶囊

    private let capsuleView = UIView()
    private let pauseButton = UIButton(type: .system)
    private let waveformView = VoiceWaveformView()
    private let statusDotView = UIView()
    private let timerLabel = UILabel()
    private let hintLabel = UILabel()

    // MARK: - 失败状态卡片

    private let failureCard = UIView()
    private let failureIconView = UIImageView()
    private let failureLabel = UILabel()
    private let openAppButton = UIButton(type: .system)
    private let retryButton = UIButton(type: .system)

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
    var onTogglePause: (() -> Void)?
    var onRetry: (() -> Void)?

    // MARK: - 测试只读检查属性

    var displayedTranscriptText: String {
        transcriptLabel.attributedText?.string ?? transcriptLabel.text ?? ""
    }

    var displayedTimerText: String {
        timerLabel.text ?? ""
    }

    var displayedEngineBadgeText: String {
        engineBadgeLabel.text ?? ""
    }

    var displayedHintText: String {
        hintLabel.text ?? ""
    }

    var displayedFailureText: String {
        failureLabel.text ?? ""
    }

    var isRetryButtonVisible: Bool {
        !retryButton.isHidden
    }

    var isOpenAppButtonVisible: Bool {
        !openAppButton.isHidden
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

    var cancelButtonFrame: CGRect { cancelButton.frame }
    var finishButtonFrame: CGRect { finishButton.frame }
    var capsuleFrame: CGRect { capsuleView.frame }
    var pauseButtonFrame: CGRect { pauseButton.convert(pauseButton.bounds, to: self) }

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .clear
        clipsToBounds = true

        blurView.isUserInteractionEnabled = false
        addSubview(blurView)

        scrimView.backgroundColor = KeyboardTheme.voiceBackdropScrim
        scrimView.isUserInteractionEnabled = false
        addSubview(scrimView)

        addSubview(captureContainer)

        setupTopBar()
        setupTranscriptStage()
        setupRecordingCapsule()
        setupFailureCard()

        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.updateChromeColors()
        }

        apply(state)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    private func setupTopBar() {
        engineBadge.layer.cornerCurve = .continuous
        engineBadge.layer.borderWidth = 0.5
        engineBadge.isUserInteractionEnabled = false
        addSubview(engineBadge)

        engineBadgeIcon.contentMode = .scaleAspectFit
        engineBadge.addSubview(engineBadgeIcon)

        engineBadgeLabel.font = .systemFont(ofSize: 11.5, weight: .medium)
        engineBadgeLabel.textColor = KeyboardTheme.secondaryText
        engineBadge.addSubview(engineBadgeLabel)

        var cancelCfg = UIButton.Configuration.plain()
        cancelCfg.cornerStyle = .capsule
        cancelCfg.imagePadding = 5
        cancelCfg.contentInsets = NSDirectionalEdgeInsets(top: 6, leading: 14, bottom: 6, trailing: 14)
        cancelCfg.baseForegroundColor = KeyboardTheme.keyText
        cancelButton.configuration = cancelCfg
        cancelButton.accessibilityLabel = "取消语音输入"
        cancelButton.addAction(UIAction { [weak self] _ in
            self?.onCancel?()
        }, for: .touchUpInside)
        addSubview(cancelButton)

        finishHaloView.isUserInteractionEnabled = false
        addSubview(finishHaloView)

        finishButton.backgroundColor = KeyboardTheme.accent
        finishButton.tintColor = KeyboardTheme.accentText
        finishButton.layer.shadowColor = UIColor.black.cgColor
        finishButton.layer.shadowOpacity = 0.16
        finishButton.layer.shadowRadius = 8
        finishButton.layer.shadowOffset = CGSize(width: 0, height: 3)
        finishButton.accessibilityLabel = "完成并上屏"
        finishButton.addAction(UIAction { [weak self] _ in
            guard let self else { return }
            if case .failed = self.state.phase { return }
            self.onFinish?()
        }, for: .touchUpInside)
        addSubview(finishButton)
    }

    private func setupTranscriptStage() {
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

        // 文字垫在滚动区下面、和它一样大，不跟着滚：滚动时只重画露出来的几行
        transcriptLabel.numberOfLines = 0
        transcriptLabel.lineBreakMode = .byWordWrapping
        transcriptContainer.addSubview(transcriptLabel)
        transcriptContainer.addSubview(transcriptScrollView)

        fadeMaskLayer.startPoint = CGPoint(x: 0.5, y: 0.0)
        fadeMaskLayer.endPoint = CGPoint(x: 0.5, y: 1.0)
    }

    private func setupRecordingCapsule() {
        capsuleView.layer.cornerCurve = .continuous
        capsuleView.layer.borderWidth = 0.75
        capsuleView.layer.shadowColor = UIColor.black.cgColor
        capsuleView.layer.shadowOpacity = 0.14
        capsuleView.layer.shadowRadius = 14
        capsuleView.layer.shadowOffset = CGSize(width: 0, height: 5)
        addSubview(capsuleView)

        pauseButton.layer.cornerCurve = .continuous
        pauseButton.accessibilityLabel = "暂停或继续录音"
        pauseButton.addAction(UIAction { [weak self] _ in
            self?.onTogglePause?()
        }, for: .touchUpInside)
        capsuleView.addSubview(pauseButton)

        capsuleView.addSubview(waveformView)

        statusDotView.isUserInteractionEnabled = false
        capsuleView.addSubview(statusDotView)

        timerLabel.font = .monospacedDigitSystemFont(ofSize: 14, weight: .medium)
        timerLabel.textColor = KeyboardTheme.keyText
        timerLabel.textAlignment = .right
        capsuleView.addSubview(timerLabel)

        hintLabel.font = .systemFont(ofSize: 12.5, weight: .regular)
        hintLabel.textColor = KeyboardTheme.secondaryText
        hintLabel.textAlignment = .center
        hintLabel.numberOfLines = 2
        hintLabel.lineBreakMode = .byWordWrapping
        addSubview(hintLabel)
    }

    private func setupFailureCard() {
        failureCard.layer.cornerRadius = 18
        failureCard.layer.cornerCurve = .continuous
        failureCard.layer.borderWidth = 0.75
        failureCard.isHidden = true
        addSubview(failureCard)

        failureIconView.contentMode = .scaleAspectFit
        failureIconView.tintColor = KeyboardTheme.secondaryText
        failureCard.addSubview(failureIconView)

        failureLabel.font = .systemFont(ofSize: 14, weight: .regular)
        failureLabel.textColor = KeyboardTheme.keyText
        failureLabel.textAlignment = .center
        failureLabel.numberOfLines = 4
        failureLabel.lineBreakMode = .byWordWrapping
        failureCard.addSubview(failureLabel)

        openAppButton.titleLabel?.font = .systemFont(ofSize: 14.5, weight: .semibold)
        openAppButton.layer.cornerRadius = 11
        openAppButton.layer.cornerCurve = .continuous
        openAppButton.backgroundColor = KeyboardTheme.accent
        openAppButton.setTitleColor(KeyboardTheme.accentText, for: .normal)
        openAppButton.setTitle("去 App 设置", for: .normal)
        openAppButton.isHidden = true
        addSubview(openAppButton)

        retryButton.titleLabel?.font = .systemFont(ofSize: 14.5, weight: .semibold)
        retryButton.layer.cornerRadius = 11
        retryButton.layer.cornerCurve = .continuous
        retryButton.backgroundColor = KeyboardTheme.accent
        retryButton.setTitleColor(KeyboardTheme.accentText, for: .normal)
        retryButton.setTitle("再试一次", for: .normal)
        retryButton.isHidden = true
        retryButton.addAction(UIAction { [weak self] _ in
            self?.onRetry?()
        }, for: .touchUpInside)
        addSubview(retryButton)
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
        let wasIdleOrPreparing: Bool
        switch state.phase {
        case .idle, .preparing: wasIdleOrPreparing = true
        default: wasIdleOrPreparing = false
        }
        if case .preparing = newState.phase, !wasIdleOrPreparing {
            waveformView.reset()
        } else if case .idle = newState.phase {
            waveformView.reset()
        }

        let transcriptChanged = newState.transcript != lastRenderedTranscript
        if newState.transcript.isEmpty {
            userScrolledUp = false
            shouldScrollToBottomOnLayout = false
            lastRenderedTranscript = ""
        } else if transcriptChanged || newState.phase != state.phase
                    || (Self.secondsLeft(newState) == nil) != (Self.secondsLeft(state) == nil) {
            // 暂停、正在识别、倒数时下面多一行说明，文字区变矮：文字没变也要重新对到最后一行
            lastRenderedTranscript = newState.transcript
            if !userScrolledUp {
                shouldScrollToBottomOnLayout = true
            }
        }

        state = newState
        let isLandscape = newState.landscape

        // 引擎小徽章
        let isLocalASR = newState.asrMode == .senseVoice
        engineBadgeLabel.text = isLocalASR ? "本地模型" : "系统离线"
        engineBadgeIcon.image = KeyboardSymbolCache.image(
            named: isLocalASR ? "cpu" : "waveform",
            pointSize: 11,
            weight: .medium
        )
        engineBadgeIcon.tintColor = KeyboardTheme.pinnedText

        timerLabel.text = Self.formatDuration(newState.elapsedSeconds)

        switch newState.phase {
        case .idle, .preparing:
            showRecordingUI(
                pauseSymbol: "mic.fill",
                pauseEnabled: false,
                pauseProminent: false,
                waveMode: .processing,
                dotColor: KeyboardTheme.accent,
                finishSymbol: "arrow.up",
                finishEnabled: true,
                hint: "正在准备麦克风…"
            )
        case .listening:
            let hint: String
            if let left = Self.secondsLeft(newState) {
                hint = "还能录 \(left) 秒"
            } else if newState.transcript.isEmpty {
                hint = isLocalASR ? "本地模型 · 停顿或点发送出字" : "系统离线 · 实时流式出字"
            } else {
                hint = ""
            }
            showRecordingUI(
                pauseSymbol: "pause.fill",
                pauseEnabled: true,
                pauseProminent: false,
                waveMode: .live,
                dotColor: KeyboardTheme.voiceRecordingDot,
                finishSymbol: "arrow.up",
                finishEnabled: true,
                hint: hint
            )
        case .paused:
            showRecordingUI(
                pauseSymbol: "play.fill",
                pauseEnabled: true,
                pauseProminent: true,
                waveMode: .paused,
                dotColor: KeyboardTheme.voicePausedDot,
                finishSymbol: "arrow.up",
                finishEnabled: true,
                hint: "已暂停 · 点继续或右上角发送"
            )
        case .interrupted(let failure):
            showRecordingUI(
                pauseSymbol: "play.fill",
                pauseEnabled: true,
                pauseProminent: true,
                waveMode: .paused,
                dotColor: KeyboardTheme.voicePausedDot,
                finishSymbol: "arrow.up",
                finishEnabled: true,
                hint: failure == nil ? "录音已中断 · 点继续或右上角发送" : "后面的话没有录上 · 点继续或右上角发送"
            )
        case .finalizing:
            showRecordingUI(
                pauseSymbol: "waveform",
                pauseEnabled: false,
                pauseProminent: false,
                waveMode: .processing,
                dotColor: KeyboardTheme.accent,
                finishSymbol: "ellipsis",
                finishEnabled: false,
                hint: "正在识别…"
            )
        case .polishing:
            showRecordingUI(
                pauseSymbol: "sparkles",
                pauseEnabled: false,
                pauseProminent: false,
                waveMode: .processing,
                dotColor: KeyboardTheme.aiMarker,
                finishSymbol: "arrow.up",
                finishEnabled: true,
                hint: "AI 整理中 · 点右上角直接上屏"
            )
        case .failed(let failure):
            engineBadge.isHidden = true
            finishHaloView.isHidden = true
            finishButton.isHidden = true
            transcriptContainer.isHidden = true
            transcriptContainer.layer.mask = nil
            capsuleView.isHidden = true
            hintLabel.isHidden = true
            waveformView.setMode(.paused)

            failureCard.isHidden = false
            failureIconView.image = KeyboardSymbolCache.image(
                named: failure.iconSymbol,
                pointSize: isLandscape ? 22 : 26,
                weight: .medium
            )
            failureLabel.text = failure.message

            updateCancelButton(title: "返回键盘", showIcon: true)
            openAppButton.isHidden = !failure.showsOpenAppLink
            retryButton.isHidden = failure.showsOpenAppLink || !failure.canRetry
        }

        updateChromeColors()
        syncLinkHost()
        setNeedsLayout()
    }

    func setLevel(_ level: Float) {
        guard case .listening = state.phase else { return }
        waveformView.pushLevel(level)
    }

    private func showRecordingUI(
        pauseSymbol: String,
        pauseEnabled: Bool,
        pauseProminent: Bool,
        waveMode: VoiceWaveformView.Mode,
        dotColor: UIColor,
        finishSymbol: String,
        finishEnabled: Bool,
        hint: String
    ) {
        let isLandscape = state.landscape
        failureCard.isHidden = true
        openAppButton.isHidden = true
        retryButton.isHidden = true

        engineBadge.isHidden = false
        finishHaloView.isHidden = false
        finishButton.isHidden = false
        capsuleView.isHidden = false
        transcriptContainer.isHidden = false

        updateCancelButton(title: "取消", showIcon: true)

        pauseButton.isEnabled = pauseEnabled
        pauseButton.alpha = pauseEnabled ? 1.0 : 0.65
        pauseButton.backgroundColor = pauseProminent ? KeyboardTheme.accent : KeyboardTheme.voiceControlFill
        pauseButton.tintColor = pauseProminent ? KeyboardTheme.accentText : KeyboardTheme.keyText
        pauseButton.setImage(
            KeyboardSymbolCache.image(named: pauseSymbol, pointSize: isLandscape ? 13 : 15, weight: .semibold),
            for: .normal
        )
        pauseButton.accessibilityLabel = state.phase.waitsToContinue ? "继续录音" : "暂停录音"

        waveformView.setMode(waveMode)
        statusDotView.backgroundColor = dotColor

        finishButton.isEnabled = finishEnabled
        finishButton.alpha = finishEnabled ? 1.0 : 0.6
        finishButton.setImage(
            KeyboardSymbolCache.image(named: finishSymbol, pointSize: isLandscape ? 17 : 20, weight: .bold),
            for: .normal
        )
        finishButton.accessibilityLabel = state.phase == .polishing ? "跳过整理直接上屏" : "完成并上屏"

        hintLabel.text = hint
        hintLabel.isHidden = hint.isEmpty
    }

    private func updateCancelButton(title: String, showIcon: Bool) {
        var cfg = cancelButton.configuration ?? UIButton.Configuration.plain()
        cfg.title = title
        cfg.attributedTitle = AttributedString(
            title,
            attributes: AttributeContainer([.font: UIFont.systemFont(ofSize: 13.5, weight: .medium)])
        )
        cfg.image = showIcon ? KeyboardSymbolCache.image(named: "xmark", pointSize: 11.5, weight: .semibold) : nil
        cfg.baseForegroundColor = KeyboardTheme.keyText
        cancelButton.configuration = cfg
    }

    private func updateChromeColors() {
        scrimView.backgroundColor = KeyboardTheme.voiceBackdropScrim

        let pillBG = KeyboardTheme.voicePillBackground
        let pillBorderColor = KeyboardTheme.voicePillBorder.resolvedColor(with: traitCollection)
        let pillBorder = pillBorderColor.cgColor
        engineBadge.backgroundColor = pillBG
        engineBadge.layer.borderColor = pillBorder
        if var cfg = cancelButton.configuration {
            cfg.cornerStyle = .capsule
            cfg.background.backgroundColor = pillBG
            cfg.background.strokeColor = pillBorderColor
            cfg.background.strokeWidth = 0.5
            cancelButton.configuration = cfg
        }

        let capBG = KeyboardTheme.voiceCapsuleBackground
        let capBorder = KeyboardTheme.voiceCapsuleBorder.resolvedColor(with: traitCollection).cgColor
        capsuleView.backgroundColor = capBG
        capsuleView.layer.borderColor = capBorder
        failureCard.backgroundColor = capBG
        failureCard.layer.borderColor = capBorder

        finishHaloView.backgroundColor = KeyboardTheme.voiceFinishHalo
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

    private static func formatDuration(_ totalSeconds: Int) -> String {
        let clamped = max(0, totalSeconds)
        let mins = clamped / 60
        let secs = clamped % 60
        return String(format: "%d:%02d", mins, secs)
    }

    // MARK: - UIScrollViewDelegate

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        guard scrollView === transcriptScrollView else { return }
        if scrollView.isTracking || scrollView.isDragging || scrollView.isDecelerating {
            let maxOffset = max(0, scrollView.contentSize.height - scrollView.bounds.height)
            userScrolledUp = (maxOffset - scrollView.contentOffset.y) > 20
        }
        drawVisibleTranscript()
        updateTranscriptFadeMask()
    }

    // MARK: - 布局

    override func layoutSubviews() {
        super.layoutSubviews()
        updateChromeColors()

        blurView.frame = bounds
        scrimView.frame = bounds
        captureContainer.frame = CGRect(x: 0, y: 0, width: 2, height: 2)

        let isLandscape = state.landscape
        let sidePad = horizontalInset + 14
        let topPad: CGFloat = isLandscape ? 8 : 10
        let contentWidth = max(0, bounds.width - sidePad * 2)

        let isFailed: Bool
        if case .failed = state.phase { isFailed = true } else { isFailed = false }

        // 顶部居中取消胶囊
        let cancelH: CGFloat = isLandscape ? 30 : 34
        let cancelW = max(isFailed ? 108 : 82, ceil(cancelButton.sizeThatFits(CGSize(width: 180, height: cancelH)).width))
        cancelButton.frame = CGRect(
            x: floor((bounds.width - cancelW) / 2),
            y: topPad,
            width: cancelW,
            height: cancelH
        )
        cancelButton.layer.cornerRadius = cancelH / 2

        if isFailed {
            engineBadge.frame = .zero
            finishHaloView.frame = .zero
            finishButton.frame = .zero
            capsuleView.frame = .zero
            transcriptContainer.frame = .zero
            hintLabel.frame = .zero

            let cardW = min(contentWidth, 360)
            let bottomPad: CGFloat = isLandscape ? 10 : 16
            let hasActionButton = !openAppButton.isHidden || !retryButton.isHidden
            let actionH: CGFloat = hasActionButton ? (isLandscape ? 34 : 40) : 0
            let actionY = bounds.height - bottomPad - actionH
            let actionFrame: CGRect
            if hasActionButton {
                let btnW = min(cardW, 220)
                actionFrame = CGRect(
                    x: floor((bounds.width - btnW) / 2),
                    y: actionY,
                    width: btnW,
                    height: actionH
                )
            } else {
                actionFrame = .zero
            }
            openAppButton.frame = openAppButton.isHidden ? .zero : actionFrame
            retryButton.frame = retryButton.isHidden ? .zero : actionFrame

            let zoneTop = cancelButton.frame.maxY + 10
            let zoneBottom = hasActionButton ? (actionY - 12) : (bounds.height - bottomPad)
            let zoneH = max(44, zoneBottom - zoneTop)
            let iconSize: CGFloat = isLandscape ? 26 : 32
            let textW = max(40, cardW - 32)
            let textH = ceil(failureLabel.sizeThatFits(CGSize(width: textW, height: 96)).height)
            let cardH = min(zoneH, iconSize + 10 + textH + 28)
            failureCard.frame = CGRect(
                x: floor((bounds.width - cardW) / 2),
                y: floor(zoneTop + (zoneH - cardH) / 2),
                width: cardW,
                height: cardH
            )
            let contentTop = floor((cardH - (iconSize + 8 + textH)) / 2)
            failureIconView.frame = CGRect(x: floor((cardW - iconSize) / 2), y: contentTop, width: iconSize, height: iconSize)
            failureLabel.frame = CGRect(x: 16, y: failureIconView.frame.maxY + 8, width: textW, height: textH)

            if let linkView = openAppLinkHost?.viewController.view {
                linkView.frame = openAppButton.frame
                bringSubviewToFront(linkView)
            }
            return
        }

        openAppButton.frame = .zero
        retryButton.frame = .zero
        if let linkView = openAppLinkHost?.viewController.view {
            linkView.frame = .zero
        }

        // 右上角主完成/发送圆钮（带柔和外环）
        let finishDiam: CGFloat = isLandscape ? 40 : 46
        let haloDiam = finishDiam + (isLandscape ? 8 : 8)
        let finishX = bounds.width - sidePad - finishDiam
        let finishY = topPad - 1
        finishButton.frame = CGRect(x: finishX, y: finishY, width: finishDiam, height: finishDiam)
        finishButton.layer.cornerRadius = finishDiam / 2
        finishHaloView.frame = CGRect(
            x: finishButton.center.x - haloDiam / 2,
            y: finishButton.center.y - haloDiam / 2,
            width: haloDiam,
            height: haloDiam
        )
        finishHaloView.layer.cornerRadius = haloDiam / 2

        // 左上角轻量引擎模式徽章
        let badgeH: CGFloat = isLandscape ? 26 : 28
        let badgeTextW = ceil(engineBadgeLabel.sizeThatFits(CGSize(width: 120, height: badgeH)).width)
        let badgeIconSize: CGFloat = 12
        let badgeW = 10 + badgeIconSize + 4 + badgeTextW + 10
        let badgeMaxW = max(0, cancelButton.frame.minX - sidePad - 8)
        if badgeW <= badgeMaxW {
            engineBadge.isHidden = false
            engineBadge.frame = CGRect(
                x: sidePad,
                y: floor(cancelButton.center.y - badgeH / 2),
                width: badgeW,
                height: badgeH
            )
            engineBadge.layer.cornerRadius = badgeH / 2
            engineBadgeIcon.frame = CGRect(x: 10, y: floor((badgeH - badgeIconSize) / 2), width: badgeIconSize, height: badgeIconSize)
            engineBadgeLabel.frame = CGRect(x: engineBadgeIcon.frame.maxX + 4, y: 0, width: badgeTextW, height: badgeH)
        } else {
            engineBadge.isHidden = true
            engineBadge.frame = .zero
        }

        // 居中悬浮录音主胶囊
        let topZoneBottom = max(cancelButton.frame.maxY, finishHaloView.frame.maxY) + (isLandscape ? 6 : 8)
        let capsuleH: CGFloat = isLandscape ? 44 : 50
        let capsuleW = min(max(210, contentWidth - 16), isLandscape ? 300 : 284)
        let bottomPad: CGFloat = isLandscape ? 8 : 12
        let hintH: CGFloat = hintLabel.isHidden ? 0 : (isLandscape ? 16 : 18)
        let hintGap: CGFloat = hintLabel.isHidden ? 0 : (isLandscape ? 4 : 6)

        let hasLiveTranscript = !state.transcript.isEmpty
        if hasLiveTranscript {
            // 有实时转写文字：胶囊优雅停靠下方，上方留出宽敞无省略号多行滚动区
            let capsuleY = max(topZoneBottom + 28, bounds.height - bottomPad - hintH - hintGap - capsuleH)
            capsuleView.frame = CGRect(
                x: floor((bounds.width - capsuleW) / 2),
                y: capsuleY,
                width: capsuleW,
                height: capsuleH
            )
            if !hintLabel.isHidden {
                hintLabel.frame = CGRect(
                    x: sidePad,
                    y: capsuleView.frame.maxY + hintGap,
                    width: contentWidth,
                    height: hintH
                )
            } else {
                hintLabel.frame = .zero
            }

            let transcriptH = max(0, capsuleView.frame.minY - topZoneBottom - (isLandscape ? 6 : 8))
            let transcriptW = min(contentWidth, 560)
            transcriptContainer.frame = CGRect(
                x: floor((bounds.width - transcriptW) / 2),
                y: topZoneBottom,
                width: transcriptW,
                height: transcriptH
            )
        } else {
            // 尚未出字：胶囊居中悬浮于毛玻璃画布中心，上方留白放轻提示，视觉通透聚焦
            let availableH = max(capsuleH, bounds.height - topZoneBottom - bottomPad)
            let promptH: CGFloat = isLandscape ? 22 : 28
            let promptGap: CGFloat = isLandscape ? 6 : 10
            let groupH = promptH + promptGap + capsuleH + hintGap + hintH
            let groupTop = floor(topZoneBottom + max(0, (availableH - groupH) / 2))

            let transcriptW = min(contentWidth, 460)
            transcriptContainer.frame = CGRect(
                x: floor((bounds.width - transcriptW) / 2),
                y: groupTop,
                width: transcriptW,
                height: promptH
            )
            capsuleView.frame = CGRect(
                x: floor((bounds.width - capsuleW) / 2),
                y: transcriptContainer.frame.maxY + promptGap,
                width: capsuleW,
                height: capsuleH
            )
            if !hintLabel.isHidden {
                hintLabel.frame = CGRect(
                    x: sidePad,
                    y: capsuleView.frame.maxY + hintGap,
                    width: contentWidth,
                    height: hintH
                )
            } else {
                hintLabel.frame = .zero
            }
        }

        capsuleView.layer.cornerRadius = capsuleH / 2
        layoutCapsuleInternals(capsuleW: capsuleW, capsuleH: capsuleH, isLandscape: isLandscape)

        transcriptScrollView.frame = transcriptContainer.bounds
        layoutTranscriptContent()
        drawVisibleTranscript()
    }

    private func layoutCapsuleInternals(capsuleW: CGFloat, capsuleH: CGFloat, isLandscape: Bool) {
        let insetX: CGFloat = isLandscape ? 8 : 10
        let pauseDiam: CGFloat = isLandscape ? 30 : 36
        pauseButton.frame = CGRect(
            x: insetX,
            y: floor((capsuleH - pauseDiam) / 2),
            width: pauseDiam,
            height: pauseDiam
        )
        pauseButton.layer.cornerRadius = pauseDiam / 2

        let timerW: CGFloat = isLandscape ? 40 : 44
        let dotSize: CGFloat = 6
        let rightPad: CGFloat = isLandscape ? 12 : 16
        timerLabel.frame = CGRect(
            x: capsuleW - rightPad - timerW,
            y: 0,
            width: timerW,
            height: capsuleH
        )
        statusDotView.frame = CGRect(
            x: timerLabel.frame.minX - 6 - dotSize,
            y: floor((capsuleH - dotSize) / 2),
            width: dotSize,
            height: dotSize
        )
        statusDotView.layer.cornerRadius = dotSize / 2

        let waveLeft = pauseButton.frame.maxX + (isLandscape ? 10 : 12)
        let waveRight = statusDotView.frame.minX - (isLandscape ? 10 : 12)
        let waveH: CGFloat = isLandscape ? 22 : 26
        waveformView.frame = CGRect(
            x: waveLeft,
            y: floor((capsuleH - waveH) / 2),
            width: max(24, waveRight - waveLeft),
            height: waveH
        )
    }

    private func layoutTranscriptContent() {
        let viewportW = transcriptScrollView.bounds.width
        let viewportH = transcriptScrollView.bounds.height
        guard viewportW > 8, viewportH > 4 else {
            transcriptTextFrame = .zero
            transcriptScrollView.contentSize = .zero
            transcriptContainer.layer.mask = nil
            return
        }

        let isLandscape = state.landscape
        let textInsetX: CGFloat = 6
        let availableTextW = max(1, viewportW - textInsetX * 2)

        if state.transcript.isEmpty {
            transcriptLabel.attributedText = nil
            transcriptLabel.font = .systemFont(ofSize: isLandscape ? 15 : 16.5, weight: .medium)
            transcriptLabel.textColor = KeyboardTheme.secondaryText
            transcriptLabel.textAlignment = .center
            switch state.phase {
            case .paused:
                transcriptLabel.text = "已暂停录音"
            case .finalizing:
                transcriptLabel.text = "正在识别…"
            default:
                transcriptLabel.text = state.asrMode == .senseVoice
                    ? "请开始说话，停顿或点完成后出字"
                    : "请开始说话"
            }
            let fitted = transcriptLabel.sizeThatFits(CGSize(width: availableTextW, height: viewportH))
            let h = ceil(min(viewportH, fitted.height))
            transcriptTextFrame = CGRect(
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

        let font = UIFont.systemFont(ofSize: isLandscape ? 15.5 : 17.5, weight: .regular)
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
            transcriptTextFrame = CGRect(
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
            transcriptTextFrame = CGRect(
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

    private func drawVisibleTranscript() {
        transcriptLabel.frame = transcriptContainer.bounds
        transcriptLabel.textFrame = transcriptTextFrame.offsetBy(dx: 0, dy: -transcriptScrollView.contentOffset.y)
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
