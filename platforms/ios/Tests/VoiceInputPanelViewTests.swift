import UIKit
import XCTest

@MainActor
final class VoiceInputPanelViewTests: XCTestCase {
    func testShortAndThreeLineTranscriptFitWithoutScrollingOrEllipsis() {
        let panel = VoiceInputPanelView(frame: CGRect(x: 0, y: 0, width: 393, height: 216))
        panel.layoutIfNeeded()
        XCTAssertEqual(panel.displayedTranscriptText, "请开始说话")
        XCTAssertFalse(panel.isTranscriptScrollable)
        XCTAssertFalse(panel.hasTranscriptFadeMask)

        let short = "明天下午三点在公司开会"
        panel.apply(.init(phase: .listening, transcript: short, landscape: false))
        panel.layoutIfNeeded()
        XCTAssertEqual(panel.displayedTranscriptText, short)
        XCTAssertFalse(panel.displayedTranscriptText.contains("…"))
        XCTAssertFalse(panel.isTranscriptScrollable)
        XCTAssertFalse(panel.hasTranscriptFadeMask)

        let medium = "今天下午三点我们在三楼会议室开项目评审会，请大家提前准备好各自的测试报告。"
        panel.apply(.init(phase: .listening, transcript: medium, landscape: false))
        panel.layoutIfNeeded()
        XCTAssertEqual(panel.displayedTranscriptText, medium)
        XCTAssertFalse(panel.isTranscriptScrollable, "三行以内的文本应当完整显示，无需滚动")
        XCTAssertFalse(panel.hasTranscriptFadeMask)
    }

    func testLongStreamingTranscriptNeverTruncatesAndAutoFollowsBottom() {
        let panel = VoiceInputPanelView(frame: CGRect(x: 0, y: 0, width: 393, height: 216))
        let longText = String(
            repeating: "这是一段比较长的实时语音输入内容，用来确认界面不会在中间出现省略号，并且会自动平滑滚动到最新说出的那一行。",
            count: 3
        )

        panel.apply(.init(phase: .listening, transcript: longText, landscape: false))
        panel.layoutIfNeeded()

        XCTAssertEqual(panel.displayedTranscriptText, longText)
        XCTAssertFalse(panel.displayedTranscriptText.contains("…"))
        XCTAssertTrue(panel.isTranscriptScrollable)
        XCTAssertGreaterThan(panel.transcriptMaxOffsetY, 20)
        XCTAssertEqual(panel.transcriptContentOffsetY, panel.transcriptMaxOffsetY, accuracy: 1.0)
        XCTAssertTrue(panel.hasTranscriptFadeMask)

        // 继续追加新识别出的尾部内容：依然紧跟到底部最新一行
        let longerText = longText + "最后再补充一句明天早上九点准时集合出发。"
        panel.apply(.init(phase: .listening, transcript: longerText, landscape: false))
        panel.layoutIfNeeded()
        XCTAssertEqual(panel.transcriptContentOffsetY, panel.transcriptMaxOffsetY, accuracy: 1.0)

        // 开启新一轮空白会话时状态与滚动位置完整归零
        panel.apply(.init(phase: .preparing, transcript: "", landscape: false))
        panel.layoutIfNeeded()
        XCTAssertEqual(panel.displayedTranscriptText, "请开始说话")
        XCTAssertFalse(panel.isTranscriptScrollable)
        XCTAssertEqual(panel.transcriptContentOffsetY, 0, accuracy: 0.5)
        XCTAssertFalse(panel.hasTranscriptFadeMask)
    }

    /// 说得再久，画的也只是露出来的那几行，而且和整段画出来再滚过去一模一样
    func testLongTranscriptDrawsOnlyWhatIsVisible() throws {
        let panel = VoiceInputPanelView(frame: CGRect(x: 0, y: 0, width: 393, height: 216))
        let text = (1...60).map { "第\($0)句，今天下午三点在三楼会议室开评审会。" }.joined()
        panel.apply(.init(phase: .listening, transcript: text, landscape: false))
        panel.layoutIfNeeded()

        let label = try XCTUnwrap(Self.find(UILabel.self, in: panel) { $0.attributedText?.string == text })
        let scroll = try XCTUnwrap(Self.find(UIScrollView.self, in: panel) { $0.contentSize.height > 1000 })
        XCTAssertEqual(label.bounds.size, scroll.bounds.size, "画的那张图和露出来的地方一样大，不随字数变")

        let whole = UILabel(frame: CGRect(x: 6, y: 2, width: scroll.bounds.width - 12, height: scroll.contentSize.height - 4))
        whole.numberOfLines = 0
        whole.attributedText = label.attributedText
        let page = UIView(frame: CGRect(origin: .zero, size: scroll.contentSize))
        page.addSubview(whole)
        for offset in [scroll.contentOffset.y, 0, 400] {
            scroll.contentOffset.y = offset
            let shown = Self.pixels(of: label, from: 0, size: label.bounds.size)
            XCTAssertGreaterThan(Set(shown).count, 8, "偏移 \(offset) 没有画出字")
            XCTAssertEqual(shown, Self.pixels(of: page, from: offset, size: label.bounds.size), "偏移 \(offset)")
        }
    }

    private static func find<View: UIView>(_ type: View.Type, in root: UIView, where matches: (View) -> Bool) -> View? {
        if let view = root as? View, matches(view) { return view }
        for child in root.subviews {
            if let found = find(type, in: child, where: matches) { return found }
        }
        return nil
    }

    private static func pixels(of view: UIView, from top: CGFloat, size: CGSize) -> [UInt8] {
        let format = UIGraphicsImageRendererFormat()
        format.scale = 3
        let image = UIGraphicsImageRenderer(size: size, format: format).image { context in
            context.cgContext.translateBy(x: 0, y: -top)
            view.layer.render(in: context.cgContext)
        }
        return image.cgImage?.dataProvider?.data.map { [UInt8]($0 as Data) } ?? []
    }

    /// 暂停、正在识别时下面多一行说明，文字区变矮：刚说的最后一行仍要看得见
    func testLastLineStaysVisibleWhenTheHintAppears() {
        let panel = VoiceInputPanelView(frame: CGRect(x: 0, y: 0, width: 390, height: 266))
        let text = String(repeating: "今天下午三点在三楼会议室开评审会。", count: 40)
        panel.apply(.init(phase: .listening, transcript: text))
        panel.layoutIfNeeded()
        let whileListening = panel.transcriptMaxOffsetY
        for phase in [VoiceInputController.Phase.paused, .finalizing, .interrupted(nil)] {
            panel.apply(.init(phase: phase, transcript: text))
            panel.layoutIfNeeded()
            XCTAssertGreaterThan(panel.transcriptMaxOffsetY, whileListening, "\(phase)：文字区应当变矮")
            XCTAssertEqual(panel.transcriptContentOffsetY, panel.transcriptMaxOffsetY, accuracy: 1, "\(phase)")
        }
    }

    /// 快到上限时提前告诉还能录多久；暂停以后不走时间，不显示
    func testCountdownBeforeTheTimeLimit() {
        let panel = VoiceInputPanelView(frame: CGRect(x: 0, y: 0, width: 390, height: 266))
        func shows(_ text: String) -> Bool {
            Self.find(UILabel.self, in: panel) { !$0.isHidden && $0.text == text } != nil
        }
        panel.apply(.init(phase: .listening, transcript: "今天", secondsLeft: 16))
        XCTAssertFalse(shows("还能录 16 秒"))
        for left in [15, 1, 0] {
            panel.apply(.init(phase: .listening, transcript: "今天", secondsLeft: left))
            XCTAssertTrue(shows("还能录 \(left) 秒"))
        }
        panel.apply(.init(phase: .paused, transcript: "今天", secondsLeft: 5))
        XCTAssertFalse(shows("还能录 5 秒"))
    }

    func testLandscapeLayoutSupportsLongStreamingTranscript() {
        let panel = VoiceInputPanelView(frame: CGRect(x: 0, y: 0, width: 852, height: 160))
        panel.horizontalInset = 44
        let longText = String(
            repeating: "横屏模式下语音输入长段落同样完整显示全部文字并自动跟随滚动到底部，不产生任何中间省略号截断。",
            count: 4
        )
        panel.apply(.init(phase: .listening, transcript: longText, landscape: true))
        panel.layoutIfNeeded()

        XCTAssertEqual(panel.displayedTranscriptText, longText)
        XCTAssertTrue(panel.isTranscriptScrollable)
        XCTAssertEqual(panel.transcriptContentOffsetY, panel.transcriptMaxOffsetY, accuracy: 1.0)
    }

    func testSenseVoiceModeShowsPauseHintPlaceholder() {
        let panel = VoiceInputPanelView(frame: CGRect(x: 0, y: 0, width: 393, height: 266))
        panel.apply(.init(phase: .listening, transcript: "", landscape: false, asrMode: .senseVoice))
        panel.layoutIfNeeded()
        XCTAssertEqual(panel.displayedTranscriptText, "请开始说话，停顿或点完成后出字")
        XCTAssertEqual(panel.displayedEngineBadgeText, "本地模型")
    }

    func testFloatingOverlayControlsTimerPauseAndUnfoldedLayout() {
        for (size, landscape) in [
            (CGSize(width: 393, height: 266), false),
            (CGSize(width: 852, height: 200), true),
            (CGSize(width: 951, height: 258), false),
        ] {
            let panel = VoiceInputPanelView(frame: CGRect(origin: .zero, size: size))
            panel.apply(.init(phase: .listening, transcript: "", landscape: landscape, asrMode: .senseVoice, elapsedSeconds: 65))
            panel.layoutIfNeeded()

            XCTAssertEqual(panel.displayedTimerText, "1:05")
            XCTAssertTrue(panel.bounds.contains(panel.cancelButtonFrame), "size=\(size) 取消胶囊超出边界")
            XCTAssertTrue(panel.bounds.contains(panel.finishButtonFrame), "size=\(size) 发送圆钮超出边界")
            XCTAssertTrue(panel.bounds.contains(panel.capsuleFrame), "size=\(size) 录音胶囊超出边界")
            XCTAssertLessThan(panel.cancelButtonFrame.maxX, panel.finishButtonFrame.minX, "size=\(size) 顶部取消与完成按钮重叠")
            XCTAssertGreaterThanOrEqual(panel.capsuleFrame.minY, panel.finishButtonFrame.maxY, "size=\(size) 胶囊与顶部按钮重叠")
            XCTAssertEqual(panel.capsuleFrame.midX, panel.bounds.midX, accuracy: 1.5, "size=\(size) 录音胶囊应水平居中")

            // 暂停态提示与计时保持
            panel.apply(.init(phase: .paused, transcript: "", landscape: landscape, asrMode: .senseVoice, elapsedSeconds: 65))
            panel.layoutIfNeeded()
            XCTAssertEqual(panel.displayedTranscriptText, "已暂停录音")
            XCTAssertEqual(panel.displayedTimerText, "1:05")
            XCTAssertTrue(panel.displayedHintText.contains("已暂停"))
        }
    }

    /// 被打断或后半段没录上：字还在，能接着说，也能直接发送；说明一行放得下
    func testInterruptedKeepsTheTextAndOffersContinueAndFinish() throws {
        let text = "明天下午三点在公司开会"
        for (failure, hint) in [
            (nil, "录音已中断 · 点继续或右上角发送"),
            (.noSpeechDetected, "后面的话没有录上 · 点继续或右上角发送"),
        ] as [(VoiceInputController.VoiceFailure?, String)] {
            let panel = VoiceInputPanelView(frame: CGRect(x: 0, y: 0, width: 375, height: 266))
            var tapped: [String] = []
            panel.onTogglePause = { tapped.append("继续") }
            panel.onFinish = { tapped.append("完成") }
            panel.apply(.init(phase: .interrupted(failure), transcript: text, elapsedSeconds: 65))
            panel.layoutIfNeeded()

            XCTAssertEqual(panel.displayedTranscriptText, text)
            XCTAssertEqual(panel.displayedHintText, hint)
            XCTAssertEqual(panel.displayedTimerText, "1:05")
            XCTAssertFalse(panel.isRetryButtonVisible)

            let label = try XCTUnwrap(Self.find(UILabel.self, in: panel) { $0.text == hint })
            XCTAssertFalse(label.isHidden)
            XCTAssertGreaterThanOrEqual(label.frame.width, (hint as NSString).size(withAttributes: [.font: label.font!]).width)

            let resume = try XCTUnwrap(Self.find(UIButton.self, in: panel) { $0.accessibilityLabel == "继续录音" })
            let finish = try XCTUnwrap(Self.find(UIButton.self, in: panel) { $0.accessibilityLabel == "完成并上屏" })
            for button in [resume, finish] {
                XCTAssertTrue(button.isEnabled)
                XCTAssertFalse(button.isHidden)
                button.sendActions(for: .touchUpInside)
            }
            XCTAssertEqual(tapped, ["继续", "完成"])
        }
    }

    func testKeyboardRootViewBlursLiveKeyboardBehindFullBoundsVoiceOverlay() {
        let root = KeyboardRootView(frame: CGRect(x: 0, y: 0, width: 393, height: 266))
        root.isVoiceActive = true
        root.layoutIfNeeded()

        let voicePanel = try? XCTUnwrap(root.voicePanelIfLoaded)
        XCTAssertNotNil(voicePanel)
        XCTAssertEqual(voicePanel?.frame, root.bounds, "语音毛玻璃悬浮层应覆盖整个键盘根视图")
        XCTAssertFalse(root.keyboard.isHidden, "底层键盘应保持可见以供毛玻璃实时虚化")
        XCTAssertFalse(root.keyboard.isUserInteractionEnabled, "语音态应禁止底层键盘响应触摸")
        XCTAssertFalse(root.toolbar.isUserInteractionEnabled, "语音态应禁止底层工具栏响应触摸")

        root.isVoiceActive = false
        root.layoutIfNeeded()
        XCTAssertTrue(root.keyboard.isUserInteractionEnabled)
        XCTAssertTrue(root.toolbar.isUserInteractionEnabled)
    }

    func testRecoverableEmptyFailuresShowRetryButtonAndHideOpenAppButton() {
        let panel = VoiceInputPanelView(frame: CGRect(x: 0, y: 0, width: 393, height: 266))

        for failure: VoiceInputController.VoiceFailure in [
            .noSpeechDetected,
            .noAudioCaptured,
            .audioProcessingFailed,
            .nativeRecognitionFailed,
            .noValidText,
        ] {
            panel.apply(.init(phase: .failed(failure), transcript: "", landscape: false, asrMode: .senseVoice))
            panel.layoutIfNeeded()
            XCTAssertEqual(panel.displayedFailureText, failure.message)
            XCTAssertTrue(panel.isRetryButtonVisible, "\(failure) 应展示一键「再试一次」按钮")
            XCTAssertFalse(panel.isOpenAppButtonVisible, "\(failure) 不应误显示「去 App 设置」按钮")
        }

        panel.apply(.init(phase: .failed(.senseVoiceModelNotInstalled), transcript: "", landscape: false, asrMode: .senseVoice))
        panel.layoutIfNeeded()
        XCTAssertTrue(panel.isOpenAppButtonVisible)
        XCTAssertFalse(panel.isRetryButtonVisible)
    }
}
