import XCTest
import FoundationModels

final class AppStatusTests: XCTestCase {
    func testKeyboardDetection() {
        let id = "com.zengji.aipinyin.keyboard"
        XCTAssertTrue(KeyboardInstallDetector.isAdded(extensionID: id, enabledKeyboards: ["en_US@sw=QWERTY", id]))
        XCTAssertTrue(KeyboardInstallDetector.isAdded(extensionID: id, enabledKeyboards: ["com.zengji.aipinyin/com.zengji.aipinyin.keyboard"]))
        XCTAssertFalse(KeyboardInstallDetector.isAdded(extensionID: id, enabledKeyboards: ["en_US@sw=QWERTY", "emoji@sw=Emoji"]))
        XCTAssertFalse(KeyboardInstallDetector.isAdded(extensionID: id, enabledKeyboards: []))
    }

    func testAppleAvailabilityMapping() {
        XCTAssertEqual(AppleModelStatus(.available), .available)
        XCTAssertEqual(AppleModelStatus(.unavailable(.deviceNotEligible)), .deviceNotEligible)
        XCTAssertEqual(AppleModelStatus(.unavailable(.appleIntelligenceNotEnabled)), .appleIntelligenceNotEnabled)
        XCTAssertEqual(AppleModelStatus(.unavailable(.modelNotReady)), .modelNotReady)
    }

    func testEveryStatusHasAnExplanation() {
        let all: [AppleModelStatus] = [.available, .deviceNotEligible, .appleIntelligenceNotEnabled, .modelNotReady, .unknown]
        XCTAssertEqual(Set(all.map(\.explanation)).count, all.count, "每种原因要有不同的解释")
        XCTAssertEqual(Set(all.map { $0.voicePolishSubtitle(hasLocalModel: false) }).count, all.count, "语音整理副标题应对每种状态给出准确提示")
        XCTAssertEqual(Set(all.map { $0.voicePolishSubtitle(hasLocalModel: true) }).count, all.count)
        for status in all {
            XCTAssertFalse(status.title.isEmpty)
            for hasLocal in [false, true] {
                let sub = status.voicePolishSubtitle(hasLocalModel: hasLocal)
                XCTAssertFalse(sub.isEmpty)
                XCTAssertFalse(sub.contains("国行机型目前不支持"), "不应硬编码过时的地区限制文案")
                XCTAssertFalse(sub.contains("不会生效"), "具备本地模型与规则回退后，不应提示开关无效")
            }
            XCTAssertEqual(status.isAvailable, status == .available)
        }
    }

    /// 首页的提醒：用不了、还在准备要说清原因和键盘现在用什么；能用或还没查完时不提醒
    func testHomeNoticeOnlyWhenTheAppleModelCannotBeUsed() throws {
        for hasLocal in [false, true] {
            XCTAssertNil(AppleModelStatus.available.routeNotice(hasLocalModel: hasLocal))
            XCTAssertNil(AppleModelStatus.unknown.routeNotice(hasLocalModel: hasLocal), "刚打开 App 还没查完，不能先闪一下不可用")
            let blocked = try [AppleModelStatus.deviceNotEligible, .appleIntelligenceNotEnabled]
                .map { try XCTUnwrap($0.routeNotice(hasLocalModel: hasLocal)) }
            let waiting = try XCTUnwrap(AppleModelStatus.modelNotReady.routeNotice(hasLocalModel: hasLocal))
            XCTAssertTrue(blocked.allSatisfy { $0.title.contains("不可用") })
            XCTAssertFalse(waiting.title.contains("不可用"), "正在准备是暂时的")
            let details = blocked.map(\.detail) + [waiting.detail]
            XCTAssertEqual(Set(details).count, details.count, "每种原因要有不同的说明")
            XCTAssertTrue(details.allSatisfy { $0.contains(hasLocal ? "已下载的本地模型" : "只按词频和规则") })
        }
    }

    /// 说不清状态时的解释要和键盘的实际做法一致：每次出现时检查一次，用不了就改用下载好的本地模型
    func testUnknownStatusDescribesWhatTheKeyboardActuallyDoes() {
        let text = AppleModelStatus.unknown.explanation
        XCTAssertTrue(text.contains("每次出现"), text)
        XCTAssertTrue(text.contains("本地模型"), text)
        XCTAssertFalse(text.contains("每次选词前"), "键盘不会在每次选词前检查")
    }

    @MainActor
    func testMonitorFollowsLiveStatus() {
        var current = AppleModelStatus.modelNotReady
        let monitor = AppleModelMonitor(read: { current })
        XCTAssertEqual(monitor.status, .modelNotReady)
        current = .available
        monitor.refresh()
        XCTAssertEqual(monitor.status, .available)
    }
}
