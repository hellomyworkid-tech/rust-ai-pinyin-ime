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
        var calls: [String] = []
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

        func polish(_ text: String) async -> String? {
            calls.append(text)
            if let handler {
                return await handler(text)
            }
            return nil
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

        controller.voiceSessionDidUpdateTranscript("你好 ，")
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
        XCTAssertEqual(polisher.prewarmCount, 1)
        controller.voiceSessionDidBeginListening()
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
        XCTAssertEqual(polisher.prewarmCount, 1)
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
        XCTAssertEqual(polisher.prewarmCount, 1)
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
        XCTAssertEqual(polisherDisabled.prewarmCount, 0)
        c2.voiceSessionDidBeginListening()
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
        XCTAssertEqual(polisher.prewarmCount, 1, "recovered polisher should prewarm once available")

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

        controller.voiceSessionDidUpdateTranscript("不应该出现")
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

    func testSenseVoiceModeAlwaysEvictsHeavyModelsAndPassesModelPath() {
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

        XCTAssertEqual(evictCount, 1, "SenseVoice 模式应主动让本地 LLM 释放内存避免叠加超限")
        XCTAssertEqual(controller.activeASRMode, .senseVoice)
        XCTAssertEqual(controller.phase, .preparing)
        XCTAssertEqual(fake.starts.count, 1)
        XCTAssertEqual(fake.starts.first?.engineMode, VoiceEngineKind.senseVoice.rawValue)
        XCTAssertEqual(fake.starts.first?.modelPath, "/tmp/sense-voice-small-q4_k.gguf")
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
        XCTAssertEqual(controller.phase, .failed(.lowMemory))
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
        controller.voiceSessionDidUpdateTranscript("先说前半句")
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
}
