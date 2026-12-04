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
}
