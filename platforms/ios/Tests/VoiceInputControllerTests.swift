import UIKit
import XCTest

@MainActor
final class VoiceInputControllerTests: XCTestCase {
    private final class FakeVoiceSession: NSObject, AuxVoiceSession {
        let captureView = UIView(frame: CGRect(x: 0, y: 0, width: 1, height: 1))
        var starts: [(locale: String, contextualStrings: [String], maxDuration: TimeInterval, engineMode: Int, modelPath: String?)] = []
        var pauseCalls: [Bool] = []
        var finishCount = 0
        var cancelCount = 0
        var onStart: (() -> Void)?

        func start(localeIdentifier: String,
                   contextualStrings: [String],
                   maxDuration: TimeInterval,
                   engineMode: Int,
                   modelPath: String?) {
            starts.append((localeIdentifier, contextualStrings, maxDuration, engineMode, modelPath))
            onStart?()
        }

        func setPaused(_ paused: Bool) {
            pauseCalls.append(paused)
        }

        func finish() {
            finishCount += 1
        }

        func cancel() {
            cancelCount += 1
        }
    }

    private final class FakePolisher: VoicePolishing {
        var knownAvailability: Bool?
        var nextRefreshAvailability: Bool?
        var prewarmCount = 0
        var refreshCount = 0
        var endCount = 0
        var aheads: [(text: String, settledCount: Int)] = []
        var calls: [String] = []
        var waitStarts: [ContinuousClock.Instant] = []
        var handler: ((String) async -> String?)?

        init(available: Bool? = true) {
            self.knownAvailability = available
        }

        func prewarm() {
            prewarmCount += 1
        }

        func refreshAvailability() async -> Bool {
            refreshCount += 1
            if let next = nextRefreshAvailability {
                knownAvailability = next
                return next
            }
            return knownAvailability ?? false
        }

        func polishAhead(_ text: String, settledCount: Int) {
            aheads.append((text, settledCount))
        }

        func polish(_ text: String, since start: ContinuousClock.Instant) async -> String? {
            calls.append(text)
            waitStarts.append(start)
            if let handler {
                return await handler(text)
            }
            return nil
        }

        func endDictation() {
            endCount += 1
        }
    }

    func testNoFullAccessDoesNotCreateSession() {
        var sessionCreated = false
        let controller = VoiceInputController(
            makeSession: { _ in
                sessionCreated = true
                return FakeVoiceSession()
            },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {}
        )

        controller.begin(hasFullAccess: false)

        XCTAssertFalse(sessionCreated)
        XCTAssertEqual(controller.phase, .failed(.noFullAccess))
        XCTAssertFalse(VoiceInputController.VoiceFailure.noFullAccess.showsOpenAppLink)
    }

    func testNormalFlowNotifiesChangeBeforeStartAndNormalizesCommit() {
        let fake = FakeVoiceSession()
        var events: [String] = []
        var committed: [String] = []

        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {}
        )
        controller.onChange = { events.append("change:\(controller.phase)") }
        controller.onCommit = { text, _ in committed.append(text) }
        fake.onStart = { events.append("start") }

        controller.begin(hasFullAccess: true)

        XCTAssertEqual(fake.starts.count, 1)
        XCTAssertEqual(fake.starts.first?.locale, "zh_CN")
        XCTAssertEqual(fake.starts.first?.contextualStrings, [])
        XCTAssertEqual(fake.starts.first?.maxDuration, 180)
        XCTAssertEqual(events, ["change:preparing", "start"])

        controller.voiceSessionDidBeginListening()
        XCTAssertEqual(controller.phase, .listening)

        controller.voiceSessionDidUpdateTranscript(settled: "", pending: "你好 ，")
        XCTAssertEqual(controller.transcript, "你好，")

        controller.finish()
        XCTAssertEqual(controller.phase, .finalizing)
        XCTAssertEqual(fake.finishCount, 1)

        controller.voiceSessionDidFinish(transcript: "你好 ，世界")
        XCTAssertEqual(committed, ["你好，世界"])
        XCTAssertEqual(controller.phase, .idle)
        XCTAssertEqual(controller.transcript, "")
    }

    func testVocabularyForwardedAndCorrectionAppliedBeforeCommit() {
        let fake = FakeVoiceSession()
        var committed: [String] = []

        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {},
            vocabulary: { ["王方", "晓彤"] },
            correct: { $0.replacingOccurrences(of: "王芳", with: "王方") }
        )
        controller.onCommit = { text, _ in committed.append(text) }

        controller.begin(hasFullAccess: true)
        XCTAssertEqual(fake.starts.first?.contextualStrings, ["王方", "晓彤"])

        controller.voiceSessionDidBeginListening()
        controller.finish()
        controller.voiceSessionDidFinish(transcript: "我跟王芳说了")

        XCTAssertEqual(committed, ["我跟王方说了"])
        XCTAssertEqual(controller.phase, .idle)
    }

    func testPolishFlowCommitsAcceptedResult() async {
        let fake = FakeVoiceSession()
        let polisher = FakePolisher(available: true)
        polisher.handler = { _ in "我后天下午三点到。" }

        var committed: [String] = []
        let done = expectation(description: "polished commit")
        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {},
            polisher: polisher,
            polishEnabled: { true }
        )
        controller.onCommit = { text, _ in
            committed.append(text)
            done.fulfill()
        }

        controller.begin(hasFullAccess: true)
        XCTAssertEqual(polisher.prewarmCount, 0, "先让收音和识别启动")
        controller.voiceSessionDidBeginListening()
        XCTAssertEqual(polisher.prewarmCount, 1)
        controller.finish()
        controller.voiceSessionDidFinish(transcript: "嗯那个我明天，不对，后天下午三点到")

        XCTAssertEqual(controller.phase, .polishing)
        await fulfillment(of: [done], timeout: 2)
        XCTAssertEqual(polisher.calls, ["嗯那个我明天，不对，后天下午三点到"])
        XCTAssertEqual(committed, ["我后天下午三点到。"])
        XCTAssertEqual(controller.phase, .idle)
    }

    func testPolishRejectedByGuardFallsBackToBaseText() async {
        let fake = FakeVoiceSession()
        let polisher = FakePolisher(available: true)
        polisher.handler = { _ in "明天天气晴，气温十五度。" }

        var committed: [String] = []
        let done = expectation(description: "fallback commit")
        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {},
            polisher: polisher,
            polishEnabled: { true }
        )
        controller.onCommit = { text, _ in
            committed.append(text)
            done.fulfill()
        }

        controller.begin(hasFullAccess: true)
        controller.voiceSessionDidBeginListening()
        controller.finish()
        controller.voiceSessionDidFinish(transcript: "明天天气怎么样")

        await fulfillment(of: [done], timeout: 2)
        XCTAssertEqual(committed, ["明天天气怎么样"])
        XCTAssertEqual(controller.phase, .idle)
    }

    func testFinishDuringPolishingImmediatelyCommitsBaseAndIgnoresLatePolish() async {
        let fake = FakeVoiceSession()
        let polisher = FakePolisher(available: true)
        var resumePolish: CheckedContinuation<String?, Never>?
        polisher.handler = { _ in
            await withCheckedContinuation { cont in
                resumePolish = cont
            }
        }

        var committed: [String] = []
        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {},
            polisher: polisher,
            polishEnabled: { true }
        )
        var originals: [String?] = []
        controller.onCommit = { text, original in
            committed.append(text)
            originals.append(original)
        }

        controller.begin(hasFullAccess: true)
        controller.voiceSessionDidBeginListening()
        controller.finish()
        controller.voiceSessionDidFinish(transcript: "嗯那个我明天，不对，后天下午三点到")

        XCTAssertEqual(controller.phase, .polishing)
        await Task.yield()

        // 面板提示「点右上角直接上屏」：原文必须立刻上屏，没有整理过也就不需要「还原原文」
        controller.finish()
        XCTAssertEqual(committed, ["嗯那个我明天，不对，后天下午三点到"])
        XCTAssertEqual(originals, [nil])
        XCTAssertEqual(controller.phase, .idle)

        resumePolish?.resume(returning: "我后天下午三点到。")
        for _ in 0..<5 { await Task.yield() }
        XCTAssertEqual(committed, ["嗯那个我明天，不对，后天下午三点到"])
    }

    func testPolishSkippedWhenDisabledUnavailableOrTooShort() {
        let fake1 = FakeVoiceSession()
        let polisherUnavailable = FakePolisher(available: false)
        var committed1: [String] = []
        let c1 = VoiceInputController(
            makeSession: { _ in fake1 },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {},
            polisher: polisherUnavailable,
            polishEnabled: { true }
        )
        c1.onCommit = { text, _ in committed1.append(text) }
        c1.begin(hasFullAccess: true)
        c1.voiceSessionDidBeginListening()
        c1.finish()
        c1.voiceSessionDidFinish(transcript: "嗯那个明天下午三点开会")
        XCTAssertEqual(committed1, ["嗯那个明天下午三点开会"])
        XCTAssertTrue(polisherUnavailable.calls.isEmpty)

        let fake2 = FakeVoiceSession()
        let polisherDisabled = FakePolisher(available: true)
        var committed2: [String] = []
        let c2 = VoiceInputController(
            makeSession: { _ in fake2 },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {},
            polisher: polisherDisabled,
            polishEnabled: { false }
        )
        c2.onCommit = { text, _ in committed2.append(text) }
        c2.begin(hasFullAccess: true)
        c2.voiceSessionDidBeginListening()
        XCTAssertEqual(polisherDisabled.prewarmCount, 0)
        c2.finish()
        c2.voiceSessionDidFinish(transcript: "嗯那个明天下午三点开会")
        XCTAssertEqual(committed2, ["嗯那个明天下午三点开会"])
        XCTAssertTrue(polisherDisabled.calls.isEmpty)

        let fake3 = FakeVoiceSession()
        let polisherShort = FakePolisher(available: true)
        var committed3: [String] = []
        let c3 = VoiceInputController(
            makeSession: { _ in fake3 },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {},
            polisher: polisherShort,
            polishEnabled: { true }
        )
        c3.onCommit = { text, _ in committed3.append(text) }
        c3.begin(hasFullAccess: true)
        c3.voiceSessionDidBeginListening()
        c3.finish()
        c3.voiceSessionDidFinish(transcript: "好的收到")
        XCTAssertEqual(committed3, ["好的收到"])
        XCTAssertTrue(polisherShort.calls.isEmpty)
    }

    func testShortUtteranceAppliesNarrowErCleanupOnlyWhenPolishEnabled() {
        // 整理开启：窄范围清理「呃，320」「呃，9公分。」，不进入异步大模型；保守保留「呃，9」「额度不足」「嗯嗯」「那个，放这里」
        let cases: [(input: String, expected: String)] = [
            ("呃，320", "320"),
            ("呃，9公分。", "9公分。"),
            ("呃，9", "呃，9"),
            ("额度不足", "额度不足"),
            ("嗯嗯", "嗯嗯"),
            ("那个，放这里", "那个，放这里"),
        ]
        for (input, expected) in cases {
            let fake = FakeVoiceSession()
            let polisher = FakePolisher(available: true)
            var committed: [String] = []
            let controller = VoiceInputController(
                makeSession: { _ in fake },
                availableMemory: { 128 * 1024 * 1024 },
                evictHeavyModels: {},
                polisher: polisher,
                polishEnabled: { true }
            )
            controller.onCommit = { text, _ in committed.append(text) }
            controller.begin(hasFullAccess: true)
            controller.voiceSessionDidBeginListening()
            controller.finish()
            controller.voiceSessionDidFinish(transcript: input)
            XCTAssertEqual(committed, [expected], "短句整理开启期望：\(input) -> \(expected)")
            XCTAssertTrue(polisher.calls.isEmpty, "短句不应走异步大模型整理")
            XCTAssertEqual(controller.phase, .idle)
        }

        // 整理关闭时尊重原样，不清理「呃，320」
        let fakeOff = FakeVoiceSession()
        let polisherOff = FakePolisher(available: true)
        var committedOff: [String] = []
        let controllerOff = VoiceInputController(
            makeSession: { _ in fakeOff },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {},
            polisher: polisherOff,
            polishEnabled: { false }
        )
        controllerOff.onCommit = { text, _ in committedOff.append(text) }
        controllerOff.begin(hasFullAccess: true)
        controllerOff.voiceSessionDidBeginListening()
        controllerOff.finish()
        controllerOff.voiceSessionDidFinish(transcript: "呃，320")
        XCTAssertEqual(committedOff, ["呃，320"])
    }

    func testPolishRecoversWhenAvailabilityChangesFromFalseToTrue() async {
        let fake = FakeVoiceSession()
        let polisher = FakePolisher(available: false)
        polisher.nextRefreshAvailability = true
        polisher.handler = { _ in "我后天下午三点到。" }

        var committed: [String] = []
        let done = expectation(description: "recovered polish commit")
        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {},
            polisher: polisher,
            polishEnabled: { true }
        )
        controller.onCommit = { text, _ in
            committed.append(text)
            done.fulfill()
        }

        controller.begin(hasFullAccess: true)
        for _ in 0..<5 { await Task.yield() }
        XCTAssertEqual(polisher.refreshCount, 1, "previously false availability must be re-probed on next begin()")
        XCTAssertEqual(polisher.knownAvailability, true)

        controller.voiceSessionDidBeginListening()
        controller.finish()
        controller.voiceSessionDidFinish(transcript: "嗯那个我明天，不对，后天下午三点到")

        await fulfillment(of: [done], timeout: 2)
        XCTAssertEqual(polisher.calls, ["嗯那个我明天，不对，后天下午三点到"])
        XCTAssertEqual(committed, ["我后天下午三点到。"])
        XCTAssertEqual(controller.phase, .idle)
    }

    func testModelNotInstalledFailureShowsOpenAppLink() {
        let fake = FakeVoiceSession()
        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {}
        )

        controller.begin(hasFullAccess: true)
        controller.voiceSessionDidFail(code: VoiceErrorCode.modelNotInstalled.rawValue, message: "missing")

        XCTAssertEqual(controller.phase, .failed(.modelNotInstalled))
        XCTAssertTrue(VoiceInputController.VoiceFailure.modelNotInstalled.showsOpenAppLink)
        XCTAssertTrue(VoiceInputController.VoiceFailure.microphoneDenied.showsOpenAppLink)
    }

    func testCallbacksAfterCancelAreIgnored() {
        let fake = FakeVoiceSession()
        var committed: [String] = []
        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {}
        )
        controller.onCommit = { text, _ in committed.append(text) }

        controller.begin(hasFullAccess: true)
        controller.voiceSessionDidBeginListening()
        controller.cancel()

        XCTAssertEqual(fake.cancelCount, 1)
        XCTAssertEqual(controller.phase, .idle)

        controller.voiceSessionDidUpdateTranscript(settled: "", pending: "不应该出现")
        controller.voiceSessionDidFinish(transcript: "不应该提交")

        XCTAssertEqual(controller.transcript, "")
        XCTAssertTrue(committed.isEmpty)
        XCTAssertEqual(controller.phase, .idle)
    }

    func testWhitespaceOnlyResultIsNotCommittedAndShowsFeedback() {
        let fake = FakeVoiceSession()
        var committed: [String] = []
        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {}
        )
        controller.onCommit = { text, _ in committed.append(text) }

        controller.begin(hasFullAccess: true)
        controller.voiceSessionDidBeginListening()
        controller.finish()
        controller.voiceSessionDidFinish(transcript: "   \n\t  ")

        XCTAssertTrue(committed.isEmpty)
        XCTAssertEqual(controller.phase, .failed(.noValidText))
        XCTAssertTrue(VoiceInputController.VoiceFailure.noValidText.canRetry)
        XCTAssertFalse(VoiceInputController.VoiceFailure.noValidText.showsOpenAppLink)
    }

    func testEmptyFinishReasonsSurfaceDistinctActionableFailures() {
        let cases: [(VoiceFinishStatus, VoiceInputController.VoiceFailure, String)] = [
            (.noAudioCaptured, .noAudioCaptured, "未收到麦克风音频"),
            (.audioProcessingFailed, .audioProcessingFailed, "音频处理失败"),
            (.noSpeechDetected, .noSpeechDetected, "没有听清"),
            (.nativeRecognitionFailed, .nativeRecognitionFailed, "本地语音识别失败"),
            (.noValidText, .noValidText, "未识别到有效语音"),
        ]
        for (status, expectedFailure, expectedSubstr) in cases {
            let fake = FakeVoiceSession()
            var committed: [String] = []
            let controller = VoiceInputController(
                makeSession: { _ in fake },
                availableMemory: { 128 * 1024 * 1024 },
                evictHeavyModels: {}
            )
            controller.onCommit = { text, _ in committed.append(text) }

            controller.begin(hasFullAccess: true)
            controller.voiceSessionDidBeginListening()
            controller.finish()
            controller.voiceSessionDidFinish(transcript: "", status: status.rawValue)

            XCTAssertTrue(committed.isEmpty)
            XCTAssertEqual(controller.phase, .failed(expectedFailure))
            XCTAssertTrue(expectedFailure.message.contains(expectedSubstr))
            XCTAssertTrue(expectedFailure.canRetry)
            XCTAssertFalse(expectedFailure.showsOpenAppLink)
        }
    }

    func testPartialRecognitionFailureCommitsValidTextAndEmitsNotice() {
        let fake = FakeVoiceSession()
        var committed: [String] = []
        var notices: [String] = []
        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {}
        )
        controller.onCommit = { text, _ in committed.append(text) }
        controller.onNotice = { notices.append($0) }

        controller.begin(hasFullAccess: true)
        controller.voiceSessionDidBeginListening()
        controller.finish()
        controller.voiceSessionDidFinish(
            transcript: "前半句已经识别成功",
            status: VoiceFinishStatus.partialRecognitionFailure.rawValue
        )

        XCTAssertEqual(committed, ["前半句已经识别成功"])
        XCTAssertEqual(notices, ["部分语音片段未识别"])
        XCTAssertEqual(controller.phase, .idle)
    }

    func testLowMemoryEvictsAndFailsWhileZeroMeansUnlimited() {
        var evictCount = 0
        var sessionCreated = false
        let lowMem = VoiceInputController(
            makeSession: { _ in
                sessionCreated = true
                return FakeVoiceSession()
            },
            availableMemory: { 10 * 1024 * 1024 },
            evictHeavyModels: { evictCount += 1 }
        )

        lowMem.begin(hasFullAccess: true)
        XCTAssertEqual(evictCount, 1)
        XCTAssertFalse(sessionCreated)
        XCTAssertEqual(lowMem.phase, .failed(.lowMemory))

        let fake = FakeVoiceSession()
        var unlimitedEvicts = 0
        let unlimited = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 0 },
            evictHeavyModels: { unlimitedEvicts += 1 }
        )
        unlimited.begin(hasFullAccess: true)
        XCTAssertEqual(unlimitedEvicts, 0)
        XCTAssertEqual(fake.starts.count, 1)
        XCTAssertEqual(fake.starts.first?.engineMode, VoiceEngineKind.apple.rawValue)
        XCTAssertNil(fake.starts.first?.modelPath)
        XCTAssertEqual(unlimited.phase, .preparing)
    }

    /// 用 Apple 的识别时，本地模型留着好边说边整理；内存不够才先让出来，照样能说
    func testAppleModeKeepsTheModelOnlyWhenThereIsRoom() {
        for keeps in [true, false] {
            let fake = FakeVoiceSession()
            var evictCount = 0
            let controller = VoiceInputController(
                makeSession: { _ in fake },
                availableMemory: { 40 * 1024 * 1024 },
                evictHeavyModels: { evictCount += 1 },
                canKeepModel: { keeps }
            )
            controller.begin(hasFullAccess: true)
            XCTAssertEqual(evictCount, keeps ? 0 : 1)
            XCTAssertEqual(controller.phase, .preparing)
            XCTAssertEqual(fake.starts.count, 1)
        }
    }

    func testSenseVoiceModeFailsImmediatelyWhenModelMissing() {
        var sessionCreated = false
        var evictCount = 0
        let controller = VoiceInputController(
            makeSession: { _ in
                sessionCreated = true
                return FakeVoiceSession()
            },
            availableMemory: { 140 * 1024 * 1024 },
            evictHeavyModels: { evictCount += 1 },
            asrMode: { .senseVoice },
            senseVoiceModelPath: { nil }
        )

        controller.begin(hasFullAccess: true)

        XCTAssertFalse(sessionCreated)
        XCTAssertEqual(evictCount, 0)
        XCTAssertEqual(controller.activeASRMode, .senseVoice)
        XCTAssertEqual(controller.phase, .failed(.senseVoiceModelNotInstalled))
        XCTAssertTrue(VoiceInputController.VoiceFailure.senseVoiceModelNotInstalled.showsOpenAppLink)
    }

    func testSenseVoiceModeEvictsHeavyModelsWhenMemoryIsShortAndPassesModelPath() {
        let fake = FakeVoiceSession()
        var evictCount = 0
        var available = 70 * 1024 * 1024
        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { available },
            evictHeavyModels: {
                evictCount += 1
                available = 135 * 1024 * 1024
            },
            asrMode: { .senseVoice },
            senseVoiceModelPath: { "/tmp/sense-voice-small-q4_k.gguf" }
        )

        controller.begin(hasFullAccess: true)

        XCTAssertEqual(evictCount, 1, "内存不够两个模型一起用时，应让本地 LLM 释放内存避免叠加超限")
        XCTAssertEqual(controller.activeASRMode, .senseVoice)
        XCTAssertEqual(controller.phase, .preparing)
        XCTAssertEqual(fake.starts.count, 1)
        XCTAssertEqual(fake.starts.first?.engineMode, VoiceEngineKind.senseVoice.rawValue)
        XCTAssertEqual(fake.starts.first?.modelPath, "/tmp/sense-voice-small-q4_k.gguf")
    }

    /// 边说边整理要用本地模型：内存够就和 SenseVoice 一起留着；0 表示没有上限（模拟器）
    func testSenseVoiceModeKeepsThePolishModelWhenMemoryAllows() {
        for (availableMiB, polish, evicts) in [(110, true, 0), (0, true, 0), (90, true, 1), (110, false, 1)] {
            var evictCount = 0
            let controller = VoiceInputController(
                makeSession: { _ in FakeVoiceSession() },
                availableMemory: { availableMiB * 1024 * 1024 },
                evictHeavyModels: { evictCount += 1 },
                polisher: FakePolisher(available: true),
                polishEnabled: { polish },
                asrMode: { .senseVoice },
                senseVoiceModelPath: { "/tmp/sense-voice-small-q4_k.gguf" }
            )
            controller.begin(hasFullAccess: true)
            XCTAssertEqual(evictCount, evicts, "剩 \(availableMiB) MiB，整理\(polish ? "开" : "关")")
            XCTAssertEqual(controller.phase, .preparing)
        }
    }

    func testSenseVoiceModeRejectsInsufficientMemoryAfterEvict() {
        var sessionCreated = false
        var evictCount = 0
        let controller = VoiceInputController(
            makeSession: { _ in
                sessionCreated = true
                return FakeVoiceSession()
            },
            availableMemory: { 60 * 1024 * 1024 },
            evictHeavyModels: { evictCount += 1 },
            asrMode: { .senseVoice },
            senseVoiceModelPath: { "/tmp/sense-voice-small-q4_k.gguf" }
        )

        controller.begin(hasFullAccess: true)

        XCTAssertEqual(evictCount, 1)
        XCTAssertFalse(sessionCreated)
        // 让出模型还是不够，再试也没用：请用户去 App 里换成系统离线语音
        XCTAssertEqual(controller.phase, .failed(.senseVoiceLowMemory))
        XCTAssertTrue(VoiceInputController.VoiceFailure.senseVoiceLowMemory.showsOpenAppLink)
        XCTAssertFalse(VoiceInputController.VoiceFailure.senseVoiceLowMemory.canRetry)
    }

    func testPauseResumeAndFinishWhilePaused() {
        let fake = FakeVoiceSession()
        var committed: [String] = []
        var levels: [Float] = []
        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {}
        )
        controller.onCommit = { text, _ in committed.append(text) }
        controller.onLevel = { levels.append($0) }

        controller.begin(hasFullAccess: true)
        controller.voiceSessionDidBeginListening()
        XCTAssertEqual(controller.phase, .listening)

        controller.voiceSessionDidUpdateLevel(0.25)
        XCTAssertEqual(levels, [0.25])

        // 暂停：冻结波形更新，但仍接收暂停冲刷返回的转写预览
        controller.togglePause()
        XCTAssertEqual(controller.phase, .paused)
        XCTAssertEqual(fake.pauseCalls, [true])
        controller.voiceSessionDidUpdateLevel(0.8)
        XCTAssertEqual(levels, [0.25], "暂停期间不应继续推进声纹波形")
        controller.voiceSessionDidUpdateTranscript(settled: "先说", pending: "前半句")
        XCTAssertEqual(controller.transcript, "先说前半句")

        // 恢复继续录音
        controller.togglePause()
        XCTAssertEqual(controller.phase, .listening)
        XCTAssertEqual(fake.pauseCalls, [true, false])
        controller.voiceSessionDidUpdateLevel(0.4)
        XCTAssertEqual(levels, [0.25, 0.4])

        // 再次暂停后直接点发送/完成
        controller.togglePause()
        XCTAssertEqual(controller.phase, .paused)
        controller.finish()
        XCTAssertEqual(controller.phase, .finalizing)
        XCTAssertEqual(fake.finishCount, 1)
        controller.voiceSessionDidFinish(transcript: "先说前半句，再补后半句。")
        XCTAssertEqual(committed, ["先说前半句，再补后半句。"])
        XCTAssertEqual(controller.phase, .idle)
        XCTAssertEqual(controller.elapsedSeconds, 0)
    }

    // MARK: - 边说边整理

    private func dictating(_ polisher: FakePolisher, polishEnabled: Bool = true) -> VoiceInputController {
        let controller = VoiceInputController(
            makeSession: { _ in FakeVoiceSession() },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {},
            correct: { $0.replacingOccurrences(of: "王芳", with: "王方") },
            polisher: polisher,
            polishEnabled: { polishEnabled }
        )
        controller.begin(hasFullAccess: true)
        controller.voiceSessionDidBeginListening()
        return controller
    }

    /// 后台整理的要和说完时整理的是同一份文字（规范化、按个人词库纠错之后），不然整理好的句子接不上
    func testSettledTextIsPolishedAheadWhileSpeaking() async {
        let polisher = FakePolisher(available: true)
        let controller = dictating(polisher)
        controller.voiceSessionDidUpdateTranscript(settled: "", pending: "我约了")
        controller.voiceSessionDidUpdateTranscript(settled: "我约了王芳 下午见。", pending: "")
        controller.voiceSessionDidUpdateTranscript(settled: "我约了王芳 下午见。", pending: "不过时间")
        XCTAssertEqual(controller.transcript, "我约了王芳下午见。不过时间", "字要马上显示")
        XCTAssertTrue(polisher.aheads.isEmpty)

        try? await Task.sleep(for: .milliseconds(500))
        XCTAssertEqual(polisher.aheads.map(\.text), ["我约了王方下午见。不过时间"], "一口气来的几次更新只处理一次")
        XCTAssertEqual(polisher.aheads.map(\.settledCount), ["我约了王方下午见。".count])

        controller.voiceSessionDidUpdateTranscript(settled: "我约了王芳 下午见。", pending: "不过时间还没定")
        try? await Task.sleep(for: .milliseconds(500))
        XCTAssertEqual(polisher.aheads.count, 2)
    }

    func testNothingIsPolishedAheadOnceFinishedOrWhenDisabled() async {
        let polisher = FakePolisher(available: true)
        polisher.handler = { text in
            try? await Task.sleep(for: .milliseconds(600))
            return text
        }
        let finished = dictating(polisher)
        finished.voiceSessionDidUpdateTranscript(settled: "我约了小王下午见。", pending: "不过时间")
        finished.finish()
        finished.voiceSessionDidFinish(transcript: "我约了小王下午见。不过时间还没定。")
        let disabled = dictating(polisher, polishEnabled: false)
        disabled.voiceSessionDidUpdateTranscript(settled: "我约了小王下午见。", pending: "不过时间")

        try? await Task.sleep(for: .milliseconds(500))
        XCTAssertEqual(finished.phase, .polishing)
        XCTAssertTrue(polisher.aheads.isEmpty)
    }

    /// 识别收尾花掉的时间也是在让人等，要算进去
    func testWaitCountsFromTheFinishTap() async {
        let polisher = FakePolisher(available: true)
        let tapped = dictating(polisher)
        tapped.finish()
        let afterTap = ContinuousClock.now
        try? await Task.sleep(for: .milliseconds(50))
        tapped.voiceSessionDidFinish(transcript: "我约了小王下午见。")
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertLessThanOrEqual(try XCTUnwrap(polisher.waitStarts.first), afterTap)

        // 说到时间上限自己结束的，没有人点，从识别结束算起
        let timedOut = dictating(polisher)
        let beforeEnd = ContinuousClock.now
        timedOut.voiceSessionDidFinish(transcript: "我约了小王下午见。")
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(polisher.waitStarts.count, 2)
        XCTAssertGreaterThanOrEqual(try XCTUnwrap(polisher.waitStarts.last), beforeEnd)
    }

    /// 整理用的模型占着内存：不管怎么结束，都要通知整理器放掉，而且只通知一次
    func testEveryWayOfEndingReleasesThePolisher() async {
        let text = "嗯那个我明天下午三点到公司。"
        let endings: [(name: String, end: @MainActor (VoiceInputController) async -> Void)] = [
            ("整理完上屏", { c in
                c.finish()
                c.voiceSessionDidFinish(transcript: text)
                for _ in 0..<200 where c.phase != .idle { try? await Task.sleep(for: .milliseconds(5)) }
            }),
            ("直接上屏", { c in
                c.finish()
                c.voiceSessionDidFinish(transcript: text)
                c.finish()
            }),
            ("太短不用整理", { c in
                c.finish()
                c.voiceSessionDidFinish(transcript: "好的")
            }),
            ("没有听清", { c in
                c.finish()
                c.voiceSessionDidFinish(transcript: "", status: VoiceFinishStatus.noSpeechDetected.rawValue)
            }),
            ("识别出错", { c in c.voiceSessionDidFail(code: VoiceErrorCode.recognitionFailed.rawValue, message: "") }),
            ("取消", { c in c.cancel() }),
            ("收起键盘", { c in c.releaseSession() }),
            ("被打断", { c in
                c.voiceSessionDidUpdateTranscript(settled: "", pending: text)
                c.hostWillResignActive()
                c.voiceSessionDidFinish(transcript: text)
            }),
        ]
        for (name, end) in endings {
            let polisher = FakePolisher(available: true)
            polisher.handler = { $0 }
            let controller = dictating(polisher)
            XCTAssertEqual(polisher.endCount, 0, name)
            await end(controller)
            XCTAssertEqual(polisher.endCount, 1, name)
            controller.cancel()
            XCTAssertEqual(polisher.endCount, 1, name)
        }
    }

    /// 三分钟口述有七八百字，也要整理，并且能还原
    func testLongDictationIsPolishedToo() async {
        let fake = FakeVoiceSession()
        let polisher = FakePolisher(available: true)
        polisher.handler = { String($0.dropFirst(2)) }
        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {},
            polisher: polisher,
            polishEnabled: { true }
        )
        let body = String(repeating: "我们把这个季度的发布计划再过一遍，", count: 50) + "就这样。"
        let done = expectation(description: "commit")
        controller.onCommit = { text, original in
            XCTAssertEqual(text, body)
            XCTAssertEqual(original, "嗯，" + body)
            done.fulfill()
        }

        controller.begin(hasFullAccess: true)
        controller.voiceSessionDidBeginListening()
        controller.finish()
        controller.voiceSessionDidFinish(transcript: "嗯，" + body)
        await fulfillment(of: [done], timeout: 2.0)
    }

    func testCommitProvidesRawTranscriptOnlyWhenPolisherModifiesText() async {
        let fake = FakeVoiceSession()
        let polisher = FakePolisher(available: true)
        polisher.handler = { _ in "我明天下午三点到公司。" }
        var received: [(String, String?)] = []
        let controller = VoiceInputController(
            makeSession: { _ in fake },
            availableMemory: { 128 * 1024 * 1024 },
            evictHeavyModels: {},
            polisher: polisher,
            polishEnabled: { true }
        )
        let firstDone = expectation(description: "first commit")
        let secondDone = expectation(description: "second commit")
        controller.onCommit = { finalText, original in
            received.append((finalText, original))
            if received.count == 1 { firstDone.fulfill() }
            else if received.count == 2 { secondDone.fulfill() }
        }

        controller.begin(hasFullAccess: true)
        controller.voiceSessionDidBeginListening()
        controller.finish()
        controller.voiceSessionDidFinish(transcript: "嗯那个我明天下午三点到公司。")
        await fulfillment(of: [firstDone], timeout: 2.0)
        XCTAssertEqual(received[0].0, "我明天下午三点到公司。")
        XCTAssertEqual(received[0].1, "嗯那个我明天下午三点到公司。", "整理改写了文本时应附带整理前原文供一键还原")

        // 未发生改写时 original 为 nil，不弹出冗余的「还原原文」按钮
        polisher.handler = { _ in "明天见。" }
        controller.begin(hasFullAccess: true)
        controller.voiceSessionDidBeginListening()
        controller.finish()
        controller.voiceSessionDidFinish(transcript: "明天见。")
        await fulfillment(of: [secondDone], timeout: 2.0)
        XCTAssertEqual(received[1].0, "明天见。")
        XCTAssertNil(received[1].1, "整理前后完全一致时不应提供还原原文")
    }

    // MARK: - 被打断

    private final class Bench {
        let session = FakeVoiceSession()
        var controller: VoiceInputController!
        var commits: [String] = []
        var originals: [String?] = []
        var notices: [String] = []
        /// 剩余内存，0 表示没有上限
        var memory = 0
        var asrMode = IMESettings.VoiceASRMode.apple
        var modelPath: String? = "/tmp/sense-voice-small-q4_k.gguf"
        var sessionsMade = 0
    }

    private typealias FinishLimit = VoiceInputController.FinishLimit

    private func makeBench(polisher: FakePolisher? = nil, finishLimit: FinishLimit = FinishLimit()) -> Bench {
        let bench = Bench()
        let controller = VoiceInputController(
            makeSession: { [unowned bench] _ in
                bench.sessionsMade += 1
                return bench.session
            },
            availableMemory: { [unowned bench] in bench.memory },
            evictHeavyModels: {},
            correct: { $0.replacingOccurrences(of: "王芳", with: "王方") },
            polisher: polisher,
            polishEnabled: { polisher != nil },
            asrMode: { [unowned bench] in bench.asrMode },
            senseVoiceModelPath: { [unowned bench] in bench.modelPath },
            finishLimit: finishLimit
        )
        controller.onCommit = { [unowned bench] text, original in
            bench.commits.append(text)
            bench.originals.append(original)
        }
        controller.onNotice = { [unowned bench] in bench.notices.append($0) }
        bench.controller = controller
        return bench
    }

    /// 正在录音，面板上已经有 `shown`
    private func listening(_ shown: String, polisher: FakePolisher? = nil, finishLimit: FinishLimit = FinishLimit()) -> Bench {
        let bench = makeBench(polisher: polisher, finishLimit: finishLimit)
        bench.controller.begin(hasFullAccess: true)
        bench.controller.voiceSessionDidBeginListening()
        bench.controller.voiceSessionDidUpdateTranscript(settled: "", pending: shown)
        return bench
    }

    /// 说了 `text` 就被打断，识别已经收尾
    private func interrupted(_ text: String, polisher: FakePolisher? = nil) -> Bench {
        let bench = listening(text, polisher: polisher)
        bench.controller.hostWillResignActive()
        bench.controller.voiceSessionDidFinish(transcript: text)
        XCTAssertEqual(bench.controller.phase, .interrupted(nil))
        return bench
    }

    private func waitUntilIdle(_ controller: VoiceInputController) async {
        for _ in 0..<200 where controller.phase != .idle { try? await Task.sleep(for: .milliseconds(5)) }
    }

    func testResignStopsRecordingAndKeepsTheText() {
        for paused in [false, true] {
            let bench = listening("明天下午")
            if paused { bench.controller.togglePause() }
            bench.controller.hostWillResignActive()
            XCTAssertEqual(bench.session.finishCount, 1)
            XCTAssertEqual(bench.session.cancelCount, 0)
            XCTAssertEqual(bench.controller.phase, .finalizing)
            XCTAssertEqual(bench.controller.transcript, "明天下午")
            XCTAssertTrue(bench.commits.isEmpty)
        }
    }

    func testFinalTextAfterResignIsShownNotCommitted() {
        let bench = listening("明天下午")
        bench.controller.hostWillResignActive()
        bench.controller.voiceSessionDidUpdateTranscript(settled: "", pending: "明天下午三点")
        XCTAssertEqual(bench.controller.transcript, "明天下午三点", "收尾时新认出来的字照样显示")
        bench.controller.voiceSessionDidFinish(transcript: "明天下午三点开会。")
        XCTAssertEqual(bench.controller.phase, .interrupted(nil))
        XCTAssertEqual(bench.controller.transcript, "明天下午三点开会。")
        XCTAssertTrue(bench.commits.isEmpty)
        bench.controller.voiceSessionDidFinish(transcript: "迟到的")
        XCTAssertEqual(bench.controller.transcript, "明天下午三点开会。")

        let empty = listening("明天下午")
        empty.controller.hostWillResignActive()
        empty.controller.voiceSessionDidFinish(transcript: "", status: VoiceFinishStatus.noValidText.rawValue)
        XCTAssertEqual(empty.controller.phase, .interrupted(nil))
        XCTAssertEqual(empty.controller.transcript, "明天下午")
    }

    func testShownTextIsKeptWhenTheFinalResultNeverComes() async {
        let bench = listening("明天下午", finishLimit: FinishLimit(tick: .milliseconds(10), ticks: 5))
        bench.controller.hostWillResignActive()
        for _ in 0..<200 where bench.controller.phase == .finalizing { try? await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(bench.session.cancelCount, 1)
        XCTAssertEqual(bench.controller.phase, .interrupted(nil))
        bench.controller.voiceSessionDidFinish(transcript: "迟到的结果")
        XCTAssertEqual(bench.controller.transcript, "明天下午")
        XCTAssertTrue(bench.commits.isEmpty)
    }

    /// 收尾及时，等待的定时器就作废，不能打断后面接着录的
    func testFinishLimitDoesNotFireAfterTheResultArrived() async {
        let bench = listening("明天下午", finishLimit: FinishLimit(tick: .milliseconds(10), ticks: 5))
        bench.controller.hostWillResignActive()
        bench.controller.voiceSessionDidFinish(transcript: "明天下午")
        bench.controller.togglePause()
        bench.controller.voiceSessionDidBeginListening()
        try? await Task.sleep(for: .milliseconds(150))
        XCTAssertEqual(bench.session.cancelCount, 0)
        XCTAssertEqual(bench.controller.phase, .listening)
    }

    func testResignWhileFinalizingKeepsTheResultInsteadOfCommitting() {
        let bench = listening("明天下午")
        bench.controller.finish()
        bench.controller.hostWillResignActive()
        bench.controller.hostWillResignActive()
        XCTAssertEqual(bench.session.finishCount, 1)
        bench.controller.voiceSessionDidFinish(transcript: "明天下午三点")
        XCTAssertEqual(bench.controller.phase, .interrupted(nil))
        XCTAssertEqual(bench.controller.transcript, "明天下午三点")
        XCTAssertTrue(bench.commits.isEmpty)
    }

    func testResignWhilePolishingKeepsTheUnpolishedText() async {
        let polisher = FakePolisher(available: true)
        var resumePolish: CheckedContinuation<String?, Never>?
        polisher.handler = { _ in await withCheckedContinuation { resumePolish = $0 } }
        let bench = listening("嗯那个我后天下午三点到", polisher: polisher)
        bench.controller.finish()
        bench.controller.voiceSessionDidFinish(transcript: "嗯那个我后天下午三点到")
        XCTAssertEqual(bench.controller.phase, .polishing)
        for _ in 0..<50 where resumePolish == nil { await Task.yield() }

        bench.controller.hostWillResignActive()
        XCTAssertEqual(bench.controller.phase, .interrupted(nil))
        XCTAssertNotNil(resumePolish)
        resumePolish?.resume(returning: "我后天下午三点到。")
        for _ in 0..<5 { await Task.yield() }
        XCTAssertEqual(bench.controller.phase, .interrupted(nil))
        XCTAssertEqual(bench.controller.transcript, "嗯那个我后天下午三点到")
        XCTAssertTrue(bench.commits.isEmpty)
    }

    func testFinishAfterInterruptionCommitsOnce() async {
        let plain = interrupted("我跟王芳说了明天开会")
        plain.controller.finish()
        plain.controller.finish()
        XCTAssertEqual(plain.commits, ["我跟王方说了明天开会"])
        XCTAssertEqual(plain.controller.phase, .idle)
        XCTAssertEqual(plain.session.finishCount, 1)

        let polisher = FakePolisher(available: true)
        polisher.handler = { _ in "我跟王方说了明天开会。" }
        let polished = interrupted("嗯我跟王芳说了明天开会", polisher: polisher)
        polished.controller.finish()
        XCTAssertEqual(polished.controller.phase, .polishing)
        await waitUntilIdle(polished.controller)
        XCTAssertEqual(polisher.calls, ["嗯我跟王方说了明天开会"])
        XCTAssertEqual(polished.commits, ["我跟王方说了明天开会。"])
        XCTAssertEqual(polisher.endCount, 2, "打断时放一次，整理完再放一次")
    }

    func testContinueAppendsWithoutASpaceBetweenChinese() {
        let bench = interrupted("明天下午")
        bench.controller.togglePause()
        XCTAssertEqual(bench.session.starts.count, 2)
        XCTAssertEqual(bench.controller.phase, .preparing)
        XCTAssertEqual(bench.controller.transcript, "明天下午", "重新开麦克风时字还在")
        bench.controller.voiceSessionDidBeginListening()
        bench.controller.voiceSessionDidUpdateTranscript(settled: "", pending: "三点")
        XCTAssertEqual(bench.controller.transcript, "明天下午三点")
        bench.controller.voiceSessionDidUpdateTranscript(settled: "三点 ，", pending: "在公司")
        XCTAssertEqual(bench.controller.transcript, "明天下午三点，在公司")
        bench.controller.finish()
        bench.controller.voiceSessionDidFinish(transcript: "三点，在公司开会。")
        XCTAssertEqual(bench.commits, ["明天下午三点，在公司开会。"])
        XCTAssertEqual(bench.controller.phase, .idle)

        // 下一次语音从头开始，不带上一次的字
        bench.controller.begin(hasFullAccess: true)
        bench.controller.voiceSessionDidBeginListening()
        bench.controller.voiceSessionDidFinish(transcript: "另一句")
        XCTAssertEqual(bench.commits.last, "另一句")
    }

    func testJoinKeepsTheSpaceBetweenEnglishWords() {
        let bench = interrupted("open the")
        bench.controller.togglePause()
        bench.controller.voiceSessionDidBeginListening()
        bench.controller.voiceSessionDidFinish(transcript: "door")
        XCTAssertEqual(bench.commits, ["open the door"])
    }

    func testContinueAndSayNothingStillCommitsTheKeptText() {
        let bench = interrupted("明天下午")
        bench.controller.togglePause()
        bench.controller.voiceSessionDidBeginListening()
        bench.controller.finish()
        bench.controller.voiceSessionDidFinish(transcript: "", status: VoiceFinishStatus.noSpeechDetected.rawValue)
        XCTAssertEqual(bench.commits, ["明天下午"])
        XCTAssertEqual(bench.controller.phase, .idle)
    }

    /// 接着说的那一段识别失败了（还没显示过字）：停在面板上提示，再点完成才上屏前一段
    func testFailedRecordingAfterContinueIsReported() {
        for status in [VoiceFinishStatus.nativeRecognitionFailed, .audioProcessingFailed, .noAudioCaptured] {
            let bench = interrupted("明天下午")
            bench.controller.togglePause()
            bench.controller.voiceSessionDidBeginListening()
            bench.controller.finish()
            bench.controller.voiceSessionDidFinish(transcript: "", status: status.rawValue)
            guard case .interrupted(.some) = bench.controller.phase else {
                XCTFail("\(status)：\(bench.controller.phase)")
                continue
            }
            XCTAssertEqual(bench.controller.transcript, "明天下午")
            XCTAssertTrue(bench.commits.isEmpty)
            bench.controller.finish()
            XCTAssertEqual(bench.commits, ["明天下午"])
            XCTAssertEqual(bench.controller.phase, .idle)
        }
    }

    /// 显示过的字，最后的结果里却没有：留在面板上，不能只上屏前一段
    func testShownWordsSurviveAnEmptyFinalResult() {
        let first = listening("明天下午")
        first.controller.finish()
        first.controller.voiceSessionDidFinish(transcript: "", status: VoiceFinishStatus.nativeRecognitionFailed.rawValue)
        XCTAssertEqual(first.controller.phase, .interrupted(.nativeRecognitionFailed))
        XCTAssertEqual(first.controller.transcript, "明天下午")

        let continued = interrupted("明天下午")
        continued.controller.togglePause()
        continued.controller.voiceSessionDidBeginListening()
        continued.controller.voiceSessionDidUpdateTranscript(settled: "", pending: "三点开会")
        continued.controller.finish()
        continued.controller.voiceSessionDidFinish(transcript: "", status: VoiceFinishStatus.noValidText.rawValue)
        XCTAssertEqual(continued.controller.phase, .interrupted(.noValidText))
        XCTAssertTrue(continued.commits.isEmpty)
        continued.controller.finish()
        XCTAssertEqual(continued.commits, ["明天下午三点开会"])
    }

    func testInterruptedTwiceKeepsAllPartsInOrder() {
        let bench = interrupted("明天下午")
        bench.controller.togglePause()
        bench.controller.voiceSessionDidBeginListening()
        bench.controller.voiceSessionDidUpdateTranscript(settled: "", pending: "三点")
        bench.controller.hostWillResignActive()
        bench.controller.voiceSessionDidFinish(transcript: "三点")
        XCTAssertEqual(bench.controller.transcript, "明天下午三点")
        bench.controller.togglePause()
        bench.controller.voiceSessionDidBeginListening()
        bench.controller.finish()
        bench.controller.voiceSessionDidFinish(transcript: "在公司开会")
        XCTAssertEqual(bench.session.starts.count, 3)
        XCTAssertEqual(bench.commits, ["明天下午三点在公司开会"])
    }

    func testFailingToContinueKeepsTheText() {
        let cases: [(VoiceInputController.VoiceFailure, (Bench) -> Void)] = [
            (.lowMemory, { $0.memory = 10 * 1024 * 1024 }),
            (.senseVoiceModelNotInstalled, { $0.asrMode = .senseVoice; $0.modelPath = nil }),
            (.senseVoiceLowMemory, { $0.asrMode = .senseVoice; $0.memory = 60 * 1024 * 1024 }),
            (.microphoneDenied, { _ in }),
        ]
        for (failure, breakIt) in cases {
            let bench = interrupted("明天下午")
            breakIt(bench)
            bench.controller.togglePause()
            if failure == .microphoneDenied {
                bench.controller.voiceSessionDidFail(code: VoiceErrorCode.microphoneDenied.rawValue, message: "")
            }
            XCTAssertEqual(bench.controller.phase, .interrupted(failure))
            XCTAssertEqual(bench.controller.transcript, "明天下午")
            bench.controller.finish()
            XCTAssertEqual(bench.commits, ["明天下午"], "\(failure)")
        }
    }

    /// 语音组件加载不出来时，接回来的字也不能丢
    func testRestoredTextSurvivesWhenNoSessionCanBeMade() {
        let controller = VoiceInputController(makeSession: { _ in nil }, availableMemory: { 0 }, evictHeavyModels: {})
        controller.restore("明天下午")
        controller.togglePause()
        XCTAssertEqual(controller.phase, .interrupted(.other("语音组件加载失败")))
        XCTAssertEqual(controller.transcript, "明天下午")
    }

    func testCaptureProcessDyingKeepsShownWords() {
        let code = VoiceErrorCode.webContentTerminated.rawValue
        let spoken = listening("明天下午")
        spoken.controller.voiceSessionDidFail(code: code, message: "重启")
        XCTAssertEqual(spoken.controller.phase, .interrupted(.other("重启")))
        XCTAssertEqual(spoken.controller.transcript, "明天下午")

        let silent = listening("")
        silent.controller.voiceSessionDidFail(code: code, message: "重启")
        XCTAssertEqual(silent.controller.phase, .failed(.other("重启")))

        let resigned = listening("明天下午")
        resigned.controller.hostWillResignActive()
        resigned.controller.voiceSessionDidFail(code: code, message: "重启")
        XCTAssertEqual(resigned.controller.phase, .interrupted(nil))
    }

    /// 第一次请求麦克风权限时弹出的系统窗口也会让宿主失活
    func testResignWhilePreparingChangesNothing() {
        let bench = makeBench()
        bench.controller.begin(hasFullAccess: true)
        bench.controller.hostWillResignActive()
        XCTAssertEqual(bench.session.cancelCount, 0)
        XCTAssertEqual(bench.session.finishCount, 0)
        XCTAssertEqual(bench.controller.phase, .preparing)
        bench.controller.voiceSessionDidBeginListening()
        XCTAssertEqual(bench.controller.phase, .listening)
    }

    func testInterruptedWithoutAnyTextCloses() {
        let bench = listening("")
        bench.controller.hostWillResignActive()
        bench.controller.voiceSessionDidFinish(transcript: "", status: VoiceFinishStatus.noSpeechDetected.rawValue)
        XCTAssertEqual(bench.controller.phase, .idle)
        XCTAssertTrue(bench.commits.isEmpty)
    }

    // MARK: - 识别收尾时卡住

    private static let shortLimit = FinishLimit(tick: .milliseconds(10), ticks: 5)

    private func waitWhileFinalizing(_ controller: VoiceInputController) async {
        for _ in 0..<200 where controller.phase == .finalizing { try? await Task.sleep(for: .milliseconds(5)) }
    }

    func testStalledRecognitionCommitsWhatIsShown() async {
        let bench = listening("我跟王芳说了", finishLimit: Self.shortLimit)
        bench.controller.finish()
        await waitWhileFinalizing(bench.controller)
        XCTAssertEqual(bench.session.cancelCount, 1)
        XCTAssertEqual(bench.controller.phase, .idle)
        XCTAssertEqual(bench.commits, ["我跟王方说了"])
        XCTAssertEqual(bench.notices, ["部分语音片段未识别"])
        bench.controller.voiceSessionDidFinish(transcript: "迟到的结果")
        XCTAssertEqual(bench.commits.count, 1)
    }

    func testStalledRecognitionWithNothingShownCanBeRetried() async {
        let bench = listening("", finishLimit: Self.shortLimit)
        bench.controller.finish()
        await waitWhileFinalizing(bench.controller)
        XCTAssertEqual(bench.controller.phase, .failed(.recognitionStalled))
        XCTAssertTrue(VoiceInputController.VoiceFailure.recognitionStalled.canRetry)
        XCTAssertTrue(bench.commits.isEmpty)

        // 接着说的那一段卡住：前一段还在，不能悄悄只上屏它
        let polisher = FakePolisher(available: true)
        let continued = listening("明天下午", polisher: polisher, finishLimit: Self.shortLimit)
        continued.controller.hostWillResignActive()
        continued.controller.voiceSessionDidFinish(transcript: "明天下午")
        continued.controller.togglePause()
        continued.controller.voiceSessionDidBeginListening()
        continued.controller.finish()
        await waitWhileFinalizing(continued.controller)
        XCTAssertEqual(continued.controller.phase, .interrupted(.recognitionStalled))
        XCTAssertEqual(continued.controller.transcript, "明天下午")
        XCTAssertTrue(continued.commits.isEmpty)
    }

    /// 长语音收尾时一批一批地出字：只要还在出，就不算卡住
    func testNewTextRestartsTheFinishLimit() async {
        let bench = listening("一", finishLimit: FinishLimit(tick: .milliseconds(20), ticks: 8))
        bench.controller.finish()
        for i in 0..<8 {
            try? await Task.sleep(for: .milliseconds(50))
            bench.controller.voiceSessionDidUpdateTranscript(settled: "", pending: String(repeating: "一", count: i + 2))
        }
        XCTAssertEqual(bench.controller.phase, .finalizing)
        await waitWhileFinalizing(bench.controller)
        XCTAssertEqual(bench.commits, [String(repeating: "一", count: 9)])
    }

    /// 主线程停住，和进程被挂起一样：回来时早就过了时刻
    private func freezeMainThread(_ seconds: TimeInterval) { Thread.sleep(forTimeInterval: seconds) }

    /// 切走应用以后进程被挂起，这段时间不能算在识别头上
    func testTimeWhileSuspendedDoesNotCount() async {
        let bench = listening("明天下午", finishLimit: FinishLimit(tick: .milliseconds(50), ticks: 6))
        bench.controller.hostWillResignActive()
        await Task.yield()
        freezeMainThread(0.6)
        try? await Task.sleep(for: .milliseconds(20))
        XCTAssertEqual(bench.controller.phase, .finalizing)
        bench.controller.voiceSessionDidFinish(transcript: "明天下午三点开会")
        XCTAssertEqual(bench.controller.transcript, "明天下午三点开会")
    }

    // MARK: - 录音自己停了

    func testReachingTheLimitStopsTheClockAndTellsTheUser() {
        let bench = listening("很长的一段")
        bench.controller.voiceSessionDidStopRecording(reason: VoiceStopReason.limitReached.rawValue)
        XCTAssertEqual(bench.controller.phase, .finalizing, "不能还显示正在听")
        XCTAssertEqual(bench.session.finishCount, 0, "会话自己会收尾")
        bench.controller.voiceSessionDidFinish(transcript: "很长的一段话")
        XCTAssertEqual(bench.commits, ["很长的一段话"])
        XCTAssertEqual(bench.notices, ["已录满 3 分钟，已上屏"])

        // 下一段不再提
        bench.controller.begin(hasFullAccess: true)
        bench.controller.voiceSessionDidBeginListening()
        bench.controller.finish()
        bench.controller.voiceSessionDidFinish(transcript: "好")
        XCTAssertEqual(bench.notices.count, 1)
    }

    /// 来电等把麦克风收走：和切走应用一样留在面板上，不替用户上屏
    func testLosingTheMicrophoneKeepsTheText() {
        let bench = listening("明天下午")
        bench.controller.voiceSessionDidStopRecording(reason: VoiceStopReason.captureEnded.rawValue)
        XCTAssertEqual(bench.controller.phase, .finalizing)
        bench.controller.voiceSessionDidFinish(transcript: "明天下午三点")
        XCTAssertEqual(bench.controller.phase, .interrupted(nil))
        XCTAssertEqual(bench.controller.transcript, "明天下午三点")
        XCTAssertTrue(bench.commits.isEmpty)
        bench.controller.finish()
        XCTAssertEqual(bench.commits, ["明天下午三点"])
        XCTAssertTrue(bench.notices.isEmpty)
    }

    /// 一个字都没留下就被收走：要说一声，不能悄悄关掉面板。用户自己切走的不用说
    func testLosingTheMicrophoneBeforeAnyTextIsReported() {
        let endings: [(VoiceInputController.VoiceFailure, (Bench) -> Void)] = [
            (.noAudioCaptured, { $0.controller.voiceSessionDidFinish(transcript: "", status: VoiceFinishStatus.noAudioCaptured.rawValue) }),
            (.noSpeechDetected, { $0.controller.voiceSessionDidFinish(transcript: "", status: VoiceFinishStatus.noSpeechDetected.rawValue) }),
            (.other("坏了"), { $0.controller.voiceSessionDidFail(code: VoiceErrorCode.recognitionFailed.rawValue, message: "坏了") }),
        ]
        for (failure, end) in endings {
            let bench = listening("")
            bench.controller.voiceSessionDidStopRecording(reason: VoiceStopReason.captureEnded.rawValue)
            end(bench)
            XCTAssertEqual(bench.controller.phase, .failed(failure))

            let left = listening("")
            left.controller.voiceSessionDidStopRecording(reason: VoiceStopReason.captureEnded.rawValue)
            left.controller.hostWillResignActive()
            end(left)
            XCTAssertEqual(left.controller.phase, .idle)
        }
    }

    /// 接着说的那一段还没出字，麦克风就被收走了：要说出原因，不然会以为后来说的也听到了
    func testLosingTheMicrophoneInTheSecondPartIsReported() {
        let endings: [(VoiceInputController.VoiceFailure, (Bench) -> Void)] = [
            (.noAudioCaptured, { $0.controller.voiceSessionDidFinish(transcript: "", status: VoiceFinishStatus.noAudioCaptured.rawValue) }),
            (.nativeRecognitionFailed, { $0.controller.voiceSessionDidFinish(transcript: "", status: VoiceFinishStatus.nativeRecognitionFailed.rawValue) }),
            (.other("坏了"), { $0.controller.voiceSessionDidFail(code: VoiceErrorCode.recognitionFailed.rawValue, message: "坏了") }),
        ]
        for (failure, end) in endings {
            let bench = interrupted("明天下午")
            bench.controller.togglePause()
            bench.controller.voiceSessionDidBeginListening()
            bench.controller.voiceSessionDidStopRecording(reason: VoiceStopReason.captureEnded.rawValue)
            end(bench)
            XCTAssertEqual(bench.controller.phase, .interrupted(failure))
            XCTAssertEqual(bench.controller.transcript, "明天下午")
            XCTAssertTrue(bench.commits.isEmpty)
        }
    }

    /// 麦克风被收走以后识别又一直没有结果：显示过的字留着，也说一声后面的可能没听到
    func testStalledRecognitionAfterLosingTheMicrophoneIsReported() async {
        let bench = listening("明天下午", finishLimit: Self.shortLimit)
        bench.controller.voiceSessionDidStopRecording(reason: VoiceStopReason.captureEnded.rawValue)
        await waitWhileFinalizing(bench.controller)
        XCTAssertEqual(bench.controller.phase, .interrupted(.recognitionStalled))
        XCTAssertEqual(bench.controller.transcript, "明天下午")
    }

    /// 被打断以后接着说，又可以录满整整一次，倒数不能从前一段接着数
    func testEveryRecordingGetsTheFullTime() async {
        let bench = listening("第一段")
        try? await Task.sleep(for: .milliseconds(1100))
        bench.controller.hostWillResignActive()
        bench.controller.voiceSessionDidFinish(transcript: "第一段")
        XCTAssertEqual(bench.controller.elapsedSeconds, 1)
        XCTAssertEqual(bench.controller.secondsLeft, VoiceInputController.maxDuration - 1)
        bench.controller.togglePause()
        bench.controller.voiceSessionDidBeginListening()
        XCTAssertEqual(bench.controller.elapsedSeconds, 1, "面板上的时间接着走")
        XCTAssertEqual(bench.controller.secondsLeft, VoiceInputController.maxDuration)
        bench.controller.cancel()
    }

    // MARK: - 还原原文

    /// 按个人词库更正错了，也要能换回识别出来的原文
    func testOriginalIsWhatWasHeardBeforeAnyCorrection() async {
        let plain = listening("")
        plain.controller.finish()
        plain.controller.voiceSessionDidFinish(transcript: "我跟王芳说了")
        XCTAssertEqual(plain.commits, ["我跟王方说了"])
        XCTAssertEqual(plain.originals, ["我跟王芳说了"])

        let polisher = FakePolisher(available: true)
        polisher.handler = { _ in "我跟王方说了明天开会。" }
        let polished = listening("", polisher: polisher)
        polished.controller.finish()
        polished.controller.voiceSessionDidFinish(transcript: "嗯我跟王芳说了明天开会")
        await waitUntilIdle(polished.controller)
        XCTAssertEqual(polished.commits, ["我跟王方说了明天开会。"])
        XCTAssertEqual(polished.originals, ["嗯我跟王芳说了明天开会"])

        // 整理到一半直接上屏
        let skipped = listening("", polisher: polisher)
        skipped.controller.finish()
        skipped.controller.voiceSessionDidFinish(transcript: "嗯我跟王芳说了明天开会")
        skipped.controller.finish()
        XCTAssertEqual(skipped.commits, ["嗯我跟王方说了明天开会"])
        XCTAssertEqual(skipped.originals, ["嗯我跟王芳说了明天开会"])

        // 太短不整理
        let short = listening("", polisher: polisher)
        short.controller.finish()
        short.controller.voiceSessionDidFinish(transcript: "王芳好")
        XCTAssertEqual(short.commits, ["王方好"])
        XCTAssertEqual(short.originals, ["王芳好"])

        let untouched = listening("")
        untouched.controller.finish()
        untouched.controller.voiceSessionDidFinish(transcript: "明天见")
        XCTAssertEqual(untouched.originals, [nil])
    }

    // MARK: - 键盘收起时交出文字

    /// 识别还没收尾：等它收完再交出，拿到的是全部的话，不只是当时显示的
    func testHandOverWaitsForTheRestOfTheWords() {
        let stages: [(name: String, reach: (Bench) -> Void)] = [
            ("录音", { _ in }),
            ("暂停", { $0.controller.togglePause() }),
            ("收尾", { $0.controller.finish() }),
            ("被打断后收尾", { $0.controller.hostWillResignActive() }),
        ]
        for (name, reach) in stages {
            for shown in ["", "明天下午"] {
                let polisher = FakePolisher(available: true)
                let bench = listening(shown, polisher: polisher)
                reach(bench)
                let panel = UIView()
                panel.addSubview(bench.session.captureView)
                var changes = 0
                bench.controller.onChange = { changes += 1 }
                var delivered: [String] = []
                XCTAssertTrue(bench.controller.handOver { delivered.append($0) }, name)
                XCTAssertEqual(bench.session.finishCount, 1, name)
                XCTAssertEqual(bench.session.cancelCount, 0, name)
                XCTAssertEqual(polisher.endCount, 1, "\(name)：整理用的模型马上放掉")
                XCTAssertTrue(delivered.isEmpty, name)

                bench.controller.voiceSessionDidUpdateTranscript(settled: "", pending: "明天下午三点")
                XCTAssertTrue(delivered.isEmpty, name)
                bench.controller.voiceSessionDidFinish(transcript: "明天下午三点开会。")
                XCTAssertEqual(delivered, ["明天下午三点开会。"], name)
                XCTAssertTrue(panel.subviews.isEmpty, "\(name)：录音用的网页不能留在面板里")
                XCTAssertEqual(changes, 0, "\(name)：键盘已经不管这一段了")
                XCTAssertEqual(polisher.endCount, 1, "\(name)：整理器这时可能归下一段用")
                XCTAssertTrue(bench.commits.isEmpty, name)

                bench.controller.voiceSessionDidFinish(transcript: "迟到的")
                XCTAssertEqual(delivered.count, 1, name)
            }
        }
    }

    func testHandOverFallsBackToTheShownWords() async {
        let endings: [(name: String, end: (VoiceInputController) async -> Void)] = [
            ("没有结果", { $0.voiceSessionDidFinish(transcript: "", status: VoiceFinishStatus.noValidText.rawValue) }),
            ("出错", { $0.voiceSessionDidFail(code: VoiceErrorCode.recognitionFailed.rawValue, message: "") }),
            ("卡住", { _ in try? await Task.sleep(for: .milliseconds(150)) }),
        ]
        for (name, end) in endings {
            for shown in ["明天下午", ""] {
                let bench = listening(shown, finishLimit: Self.shortLimit)
                var delivered: [String] = []
                XCTAssertTrue(bench.controller.handOver { delivered.append($0) })
                await end(bench.controller)
                XCTAssertEqual(delivered, shown.isEmpty ? [] : [shown], name)
                XCTAssertEqual(bench.controller.phase, .idle, name)
            }
        }
    }

    /// 上一段还在后台收尾时又点了麦克风：等它收完再开始，两份识别模型不能同时在内存里
    func testNextDictationWaitsForTheOneInTheBackground() async {
        let first = listening("第一段")
        var delivered: [String] = []
        XCTAssertTrue(first.controller.handOver { delivered.append($0) })

        let second = makeBench()
        second.controller.begin(hasFullAccess: true)
        XCTAssertEqual(second.controller.phase, .preparing)
        try? await Task.sleep(for: .milliseconds(120))
        XCTAssertTrue(second.session.starts.isEmpty)

        let cancelled = makeBench()
        cancelled.controller.begin(hasFullAccess: true)
        cancelled.controller.cancel()
        XCTAssertEqual(cancelled.controller.phase, .idle)
        let hurried = makeBench()
        hurried.controller.begin(hasFullAccess: true)
        hurried.controller.finish()
        XCTAssertEqual(hurried.controller.phase, .failed(.noAudioCaptured))

        first.controller.voiceSessionDidFinish(transcript: "第一段话")
        XCTAssertEqual(delivered, ["第一段话"])
        for _ in 0..<100 where second.session.starts.isEmpty { try? await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(second.session.starts.count, 1)
        XCTAssertEqual(second.controller.phase, .preparing)
        try? await Task.sleep(for: .milliseconds(80))
        XCTAssertTrue(cancelled.session.starts.isEmpty)
        XCTAssertTrue(hurried.session.starts.isEmpty)
        second.controller.cancel()
    }

    func testHandOverIsImmediateWhenTheTextIsComplete() async {
        let text = "嗯那个我后天下午三点到"
        let polisher = FakePolisher(available: true)
        polisher.handler = { text in
            try? await Task.sleep(for: .milliseconds(30))
            return text
        }
        let stages: [(name: String, reach: (Bench) -> Void)] = [
            ("整理", { $0.controller.finish(); $0.controller.voiceSessionDidFinish(transcript: text) }),
            ("已中断", { $0.controller.hostWillResignActive(); $0.controller.voiceSessionDidFinish(transcript: text) }),
            ("接着录、还没开始", {
                $0.controller.hostWillResignActive()
                $0.controller.voiceSessionDidFinish(transcript: text)
                $0.controller.togglePause()
            }),
        ]
        for (name, reach) in stages {
            let bench = listening(text, polisher: polisher, finishLimit: FinishLimit(tick: .milliseconds(10), ticks: 3))
            reach(bench)
            var delivered: [String] = []
            XCTAssertFalse(bench.controller.handOver { delivered.append($0) }, name)
            XCTAssertEqual(delivered, [text], name)
            XCTAssertEqual(bench.controller.phase, .idle, name)
            XCTAssertFalse(bench.controller.handOver { delivered.append($0) }, name)
            XCTAssertEqual(delivered.count, 1, name)
            bench.controller.voiceSessionDidBeginListening()
            bench.controller.voiceSessionDidUpdateTranscript(settled: "", pending: "迟到的")
            bench.controller.voiceSessionDidFinish(transcript: "迟到的")
            try? await Task.sleep(for: .milliseconds(80))
            XCTAssertEqual(bench.controller.phase, .idle, name)
            XCTAssertEqual(bench.controller.transcript, "", name)
            XCTAssertTrue(bench.commits.isEmpty, name)
        }
    }

    func testRestoreWaitsForTheUser() async {
        let polisher = FakePolisher(available: nil)
        polisher.nextRefreshAvailability = true
        polisher.handler = { _ in "我后天下午三点到。" }
        let bench = makeBench(polisher: polisher)
        bench.controller.restore("嗯那个我后天下午三点到")
        XCTAssertEqual(bench.controller.phase, .interrupted(nil))
        XCTAssertEqual(bench.sessionsMade, 0, "不开麦克风")
        for _ in 0..<5 { await Task.yield() }
        XCTAssertEqual(polisher.refreshCount, 1)
        bench.controller.finish()
        await waitUntilIdle(bench.controller)
        XCTAssertEqual(bench.commits, ["我后天下午三点到。"])
        XCTAssertEqual(bench.sessionsMade, 0)
    }

    func testRestoredTextCanBeDroppedOrContinued() {
        let dropped = makeBench()
        dropped.controller.restore("明天下午")
        dropped.controller.cancel()
        XCTAssertEqual(dropped.controller.phase, .idle)
        XCTAssertEqual(dropped.controller.transcript, "")
        XCTAssertTrue(dropped.commits.isEmpty)

        let continued = makeBench()
        continued.controller.restore("明天下午")
        continued.controller.togglePause()
        XCTAssertEqual(continued.session.starts.count, 1)
        continued.controller.voiceSessionDidBeginListening()
        continued.controller.restore("录音时不能再接")
        continued.controller.voiceSessionDidFinish(transcript: "三点开会")
        XCTAssertEqual(continued.commits, ["明天下午三点开会"])
    }

    func testPartialRecognitionNoticeWaitsForTheLaterFinish() {
        let bench = listening("前半句")
        bench.controller.hostWillResignActive()
        bench.controller.voiceSessionDidFinish(transcript: "前半句", status: VoiceFinishStatus.partialRecognitionFailure.rawValue)
        XCTAssertTrue(bench.notices.isEmpty)
        bench.controller.finish()
        XCTAssertEqual(bench.commits, ["前半句"])
        XCTAssertEqual(bench.notices, ["部分语音片段未识别"])
    }

    func testNothingIsPolishedAheadWhileKeeping() async {
        let polisher = FakePolisher(available: true)
        let bench = listening("我约了小王下午见。", polisher: polisher)
        bench.controller.hostWillResignActive()
        bench.controller.voiceSessionDidUpdateTranscript(settled: "我约了小王下午见。", pending: "不过")
        try? await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(bench.controller.phase, .finalizing)
        XCTAssertTrue(polisher.aheads.isEmpty)
    }

    /// 接着说的时候，边说边整理的也是连着前一段的全文
    func testPolishAheadAfterContinuingCoversTheWholeText() async {
        let polisher = FakePolisher(available: true)
        let bench = interrupted("我约了王芳下午见。", polisher: polisher)
        bench.controller.togglePause()
        bench.controller.voiceSessionDidBeginListening()
        bench.controller.voiceSessionDidUpdateTranscript(settled: "地点在公司。", pending: "不过")
        try? await Task.sleep(for: .milliseconds(500))
        XCTAssertEqual(polisher.aheads.map(\.text), ["我约了王方下午见。地点在公司。不过"])
        XCTAssertEqual(polisher.aheads.map(\.settledCount), ["我约了王方下午见。地点在公司。".count])
    }
}
