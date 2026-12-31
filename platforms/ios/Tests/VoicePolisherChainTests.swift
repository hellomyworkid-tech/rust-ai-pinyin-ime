import Foundation
import XCTest

@MainActor
final class VoicePolisherChainTests: XCTestCase {
    /// 假的端侧模型：记下每次要整理的文字，按 `answer` 给结果
    private final class StubModel: VoicePolishModel {
        var knownAvailability: Bool?
        var nextRefreshResult: Bool?
        var prewarmCount = 0
        var releaseCount = 0
        var calls: [String] = []
        var answer: @MainActor (_ text: String, _ timing: VoicePolishTiming) async -> VoicePolishOutcome

        init(available: Bool?, result: String? = nil) {
            knownAvailability = available
            answer = { _, _ in result.map(VoicePolishOutcome.polished) ?? .failed }
        }

        func refreshAvailability() async -> Bool {
            if let next = nextRefreshResult { knownAvailability = next }
            return knownAvailability ?? false
        }

        func prewarm() {
            prewarmCount += 1
        }

        func polish(_ text: String, timing: VoicePolishTiming) async -> VoicePolishOutcome {
            calls.append(text)
            return await answer(text, timing)
        }

        func release() {
            releaseCount += 1
        }
    }

    /// 在后台线程上也能安全地记事
    private final class Log: @unchecked Sendable {
        private let lock = NSLock()
        private var items: [String] = []
        func add(_ item: String) { lock.withLock { items.append(item) } }
        var all: [String] { lock.withLock { items } }
    }

    /// 等后台做到某一步，最多两秒
    private func wait(_ what: String, line: UInt = #line, until done: () -> Bool) async {
        for _ in 0..<400 where !done() { try? await Task.sleep(for: .milliseconds(5)) }
        XCTAssertTrue(done(), what, line: line)
    }

    /// 整理到一半被取消（语音被打断）：这次凑合的结果不能留下来，下一次还要问模型
    func testCancelledPolishLeavesNothingBehind() async {
        let apple = StubModel(available: true)
        let local = StubModel(available: false)
        let chain = FallbackVoicePolisher(apple: apple, local: local)
        let text = "嗯那个我明天，不对，后天下午三点到"
        // 像真的模型那样：被取消就算失败
        apple.answer = { _, _ in
            try? await Task.sleep(for: .seconds(5))
            return .failed
        }
        let first = Task { await chain.polish(text) }
        await wait("第一次整理问到了模型") { apple.calls.count == 1 }
        first.cancel()
        chain.endDictation()
        _ = await first.value

        apple.answer = { _, _ in .polished("我后天下午三点到。") }
        let out = await chain.polish(text)
        XCTAssertEqual(apple.calls.count, 2)
        XCTAssertEqual(out, "我后天下午三点到。")
    }

    func testFallbackUsesAppleWhenAvailableAndAccepted() async {
        let apple = StubModel(available: true, result: "我后天下午三点到。")
        let local = StubModel(available: true, result: "不应该走到本地")
        let chain = FallbackVoicePolisher(apple: apple, local: local)

        let out = await chain.polish("嗯那个我明天，不对，后天下午三点到")
        XCTAssertEqual(out, "我后天下午三点到。")
        XCTAssertEqual(apple.calls.count, 1)
        XCTAssertTrue(local.calls.isEmpty)
    }

    func testFallbackRoutesToLocalWhenAppleUnavailable() async {
        let apple = StubModel(available: false, result: "不应调用")
        let local = StubModel(available: true, result: "把这个文件发给李四。")
        let chain = FallbackVoicePolisher(apple: apple, local: local)

        let out = await chain.polish("把这个文件发给张三，哦不是，发给李四")
        XCTAssertEqual(out, "把这个文件发给李四。")
        XCTAssertTrue(apple.calls.isEmpty)
        XCTAssertEqual(local.calls.count, 1)
    }

    func testFallbackDropsToRuleWhenAppleHallucinatesAndLocalUnavailable() async {
        // Apple 误回答了问句（会被 VoicePolishGuard 拒收），本地模型未下载 -> 自动落到规则清洗
        let apple = StubModel(available: true, result: "今天北京晴转多云，最高气温二十度。")
        let local = StubModel(available: false, result: nil)
        let chain = FallbackVoicePolisher(apple: apple, local: local)

        let out = await chain.polish("嗯那个明天北京天气怎么样啊")
        XCTAssertEqual(out, "明天北京天气怎么样啊")
        XCTAssertEqual(apple.calls.count, 1)
        XCTAssertTrue(local.calls.isEmpty)
    }

    func testFallbackFallsBackToRuleWhenLocalHallucinatesOrTimesOut() async {
        let apple = StubModel(available: false, result: nil)
        let local = StubModel(available: true, result: nil)
        let chain = FallbackVoicePolisher(apple: apple, local: local)

        let out = await chain.polish("嗯那个我明天，不对，后天下午三点到")
        XCTAssertEqual(out, "我后天下午三点到")
    }

    func testDamagedModelResultFallsBackToRules() async {
        let local = StubModel(available: true, result: "不清楚的事情，你别着急下结论。")
        let chain = FallbackVoicePolisher(apple: StubModel(available: false), local: local)

        let out = await chain.polish("就是说不清楚的事情，你你你别着急下结论。")
        XCTAssertEqual(local.calls.count, 1)
        XCTAssertEqual(out, "就是说不清楚的事情，你别着急下结论。")
    }

    /// 模型把对比句改反了：整理作废，上屏的是原话；真的改口照常整理
    func testReversedContrastFallsBackToTheOriginal() async {
        for (said, reversed) in [
            ("发给小王不是小李", "发给小李。"),
            ("转账五万，不是五千，你看清楚", "转账五千，你看清楚"),
            ("我觉得他是对的，不对，还是错的", "还是错的"),
            ("今天取消开会了，不对，还是开会吧", "今天取消开会吧。"),
            ("这个别告诉他了，不对，还是告诉他吧", "这个别告诉他吧。"),
        ] {
            for (apple, local) in [(reversed, nil), (nil, reversed)] as [(String?, String?)] {
                let chain = FallbackVoicePolisher(
                    apple: StubModel(available: apple != nil, result: apple), local: StubModel(available: local != nil, result: local)
                )
                let out = await chain.polish(said)
                XCTAssertEqual(out, said)
            }
        }
        let chain = FallbackVoicePolisher(
            apple: StubModel(available: false), local: StubModel(available: true, result: "我们四点出发。")
        )
        let out = await chain.polish("我们三点，不是，四点出发")
        XCTAssertEqual(out, "我们四点出发。")
    }

    // MARK: - 边说边整理

    /// 这两句里的「说的对」只有模型会改成「说得对」，规则不会：结果里是哪个，就知道有没有经过模型
    private let first = "他昨天在会上说的对，我们要早点出发。"
    private let second = "我觉得小李说的对，价格还能再谈一谈。"
    private static let fixing: @MainActor (String, VoicePolishTiming) async -> VoicePolishOutcome = { text, _ in
        .polished(text.replacingOccurrences(of: "说的对", with: "说得对"))
    }

    private func chain(local: StubModel, maxWait: Duration = .seconds(3)) -> FallbackVoicePolisher {
        FallbackVoicePolisher(apple: StubModel(available: false), local: local, maxWait: maxWait)
    }

    func testFinishedSentenceIsPolishedWhileSpeaking() async {
        let local = StubModel(available: true)
        var timings: [VoicePolishTiming] = []
        local.answer = { text, timing in
            timings.append(timing)
            return await Self.fixing(text, timing)
        }
        let chain = chain(local: local)

        chain.polishAhead(first + "我觉得小", settledCount: first.count)
        await wait("第二句刚开头，第一句就该在后台整理") { local.calls == [first] }

        let out = await chain.polish(first + second)
        XCTAssertEqual(out, "他昨天在会上说得对，我们要早点出发。我觉得小李说得对，价格还能再谈一谈。")
        XCTAssertEqual(local.calls, [first, second], "整理好的句子不再整理一次")
        XCTAssertEqual(timings.first, .whileSpeaking)
        XCTAssertNotEqual(timings.last, .whileSpeaking, "说完以后剩下的那句，人在等")
    }

    func testWaitsForTheSentenceBeingPolishedInsteadOfStartingOver() async {
        let local = StubModel(available: true)
        local.answer = { text, timing in
            try? await Task.sleep(for: .milliseconds(100))
            return await Self.fixing(text, timing)
        }
        let chain = chain(local: local)

        chain.polishAhead(first + "我觉得小", settledCount: first.count)
        await wait("开始整理第一句") { local.calls.count == 1 }
        let out = await chain.polish(first + second)
        XCTAssertEqual(out, "他昨天在会上说得对，我们要早点出发。我觉得小李说得对，价格还能再谈一谈。")
        XCTAssertEqual(local.calls, [first, second])
    }

    func testStopsPolishingASentenceThatIsNoLongerThere() async {
        let local = StubModel(available: true)
        var stopped = false
        local.answer = { [first] text, timing in
            guard text == first else { return await Self.fixing(text, timing) }
            try? await Task.sleep(for: .seconds(5))
            stopped = Task.isCancelled
            return .failed
        }
        let chain = chain(local: local)

        chain.polishAhead(first + "我觉得小", settledCount: first.count)
        await wait("开始整理第一句") { local.calls.count == 1 }
        let start = ContinuousClock.now
        let out = await chain.polish(second)
        XCTAssertEqual(out, "我觉得小李说得对，价格还能再谈一谈。")
        XCTAssertTrue(stopped)
        XCTAssertLessThan(.now - start, .seconds(1))
    }

    /// 「……。不对，……」改的是上一句：听到以前不急着整理，听到以后两句一起整理
    func testCorrectionInTheNextSentenceIsPolishedTogether() async {
        let wrong = "我们下周三下午两点在公司开会。"
        let fixed = "不对，下周四下午两点在公司开会。"
        let local = StubModel(available: true)
        local.answer = { text, _ in .polished(text == wrong + fixed ? "我们下周四下午两点在公司开会。" : text) }
        let chain = chain(local: local)

        chain.polishAhead(wrong, settledCount: wrong.count)
        chain.polishAhead(wrong + "不对，下周", settledCount: wrong.count)
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(local.calls, [])

        let out = await chain.polish(wrong + fixed)
        XCTAssertEqual(out, "我们下周四下午两点在公司开会。")
        XCTAssertEqual(local.calls, [wrong + fixed])
    }

    func testTriesAgainOnlyWhenTheModelCouldNotRun() async {
        let local = StubModel(available: true)
        var outcomes: [VoicePolishOutcome] = [.unavailable, .unavailable, .failed]
        local.answer = { _, _ in outcomes.removeFirst() }
        let chain = chain(local: local)

        // 识别不断有更新，每次都会再试；模型真的跑过一次以后就不再试
        for _ in 0..<60 {
            chain.polishAhead(first + "我觉得小", settledCount: first.count)
            try? await Task.sleep(for: .milliseconds(2))
        }
        XCTAssertEqual(local.calls.count, 3)
        let out = await chain.polish(first)
        XCTAssertEqual(out, first)
        XCTAssertEqual(local.calls.count, 3)
    }

    func testUsesRulesForWhatIsNotReadyInTime() async {
        let local = StubModel(available: true)
        local.answer = { text, timing in
            if text.contains("小李") { try? await Task.sleep(until: timing.deadline, clock: .continuous) }
            return text.contains("小李") ? .failed : await Self.fixing(text, timing)
        }
        let start = ContinuousClock.now
        let out = await chain(local: local, maxWait: .milliseconds(200)).polish(first + "嗯，" + second + "嗯，老板说的对，明天先把合同发给我看。")
        XCTAssertEqual(out, "他昨天在会上说得对，我们要早点出发。" + second + "老板说的对，明天先把合同发给我看。", "来得及的用模型，来不及的用规则，一句不少")
        XCTAssertLessThan(.now - start, .seconds(1))
    }

    func testTimeUsedByRecognitionLeavesOnlyRulesForTheRest() async {
        let local = StubModel(available: true)
        local.answer = Self.fixing
        let chain = chain(local: local)
        chain.polishAhead(first + "我觉得小", settledCount: first.count)
        await wait("第一句在后台整理") { local.calls == [first] }
        try? await Task.sleep(for: .milliseconds(50))

        let out = await chain.polish(first + second, since: .now - .seconds(3))
        XCTAssertEqual(out, "他昨天在会上说得对，我们要早点出发。" + second, "3 秒已经用完：整理好的照用，剩下的用规则")
        XCTAssertEqual(local.calls, [first])
    }

    func testEndDictationStopsBackgroundWorkAndReleasesModels() async {
        let apple = StubModel(available: false), local = StubModel(available: true)
        var stopped = false
        local.answer = { _, _ in
            try? await Task.sleep(for: .seconds(5))
            stopped = Task.isCancelled
            return .failed
        }
        let chain = FallbackVoicePolisher(apple: apple, local: local)
        chain.polishAhead(first + "我觉得小", settledCount: first.count)
        await wait("开始整理第一句") { local.calls.count == 1 }
        chain.endDictation()
        await wait("后台整理要停下") { stopped }
        XCTAssertEqual([apple.releaseCount, local.releaseCount], [1, 1])
        XCTAssertEqual(local.calls.count, 1)
    }

    /// 再长的口述也一段一段交给模型，接回来一个字不少
    func testLongDictationGoesThroughTheModelPieceByPiece() async {
        let local = StubModel(available: true)
        local.answer = Self.fixing
        let text = (1...30).map { "第\($0)件事他说的对，我们就按这个办法来做。" }.joined()
        let out = await chain(local: local).polish(text)
        XCTAssertEqual(out, text.replacingOccurrences(of: "说的对", with: "说得对"))
        XCTAssertEqual(local.calls.joined(), text)
        XCTAssertGreaterThan(local.calls.count, 10)
    }

    func testPrewarmsOnlyTheModelThatWillBeUsed() async {
        let apple = StubModel(available: nil), local = StubModel(available: true)
        apple.nextRefreshResult = true
        FallbackVoicePolisher(apple: apple, local: local).prewarm()
        await wait("准备 Apple 端侧模型") { apple.prewarmCount == 1 }
        XCTAssertEqual(local.prewarmCount, 0)

        let noApple = StubModel(available: false)
        FallbackVoicePolisher(apple: noApple, local: local).prewarm()
        await wait("没有 Apple 端侧模型就准备本地模型") { local.prewarmCount == 1 }
        XCTAssertEqual(noApple.prewarmCount, 0)
    }

    func testFallbackPolishResolvesUnknownAvailabilityOnColdStart() async {
        let apple = StubModel(available: nil, result: "我后天下午三点到。")
        apple.nextRefreshResult = true
        let local = StubModel(available: true, result: "不应走到本地")
        let chain = FallbackVoicePolisher(apple: apple, local: local)

        let out = await chain.polish("嗯那个我明天，不对，后天下午三点到")
        XCTAssertEqual(out, "我后天下午三点到。")
        XCTAssertEqual(apple.calls.count, 1)
        XCTAssertTrue(local.calls.isEmpty)
    }

    func testLocalPolisherUsesFewShotForBaseAndSingleTurnForLoraAndHandlesQwen3() async {
        let modelURL = URL(fileURLWithPath: "/tmp/qwen2.5-0.5b-instruct-q4_k_m.gguf")
        let loraURL = URL(fileURLWithPath: "/tmp/qwen2.5-0.5b-voice-polish-lora.gguf")

        // 1) 无 LoRA：先过规则清洗 + 4-shot 模板
        final class Capture: @unchecked Sendable {
            var lastPrompt = ""
            var lastDraft = ""
            var lastLora: URL?
        }
        let cap1 = Capture()
        let basePolisher = LocalLLMVoicePolisher(
            resolveModel: { LocalLLMVoicePolisher.ResolvedModel(modelURL: modelURL, loraURL: nil) },
            generateText: { model, fixedPrompt, prompt, draft, _ in
                cap1.lastPrompt = fixedPrompt + prompt
                cap1.lastDraft = draft
                cap1.lastLora = model.loraURL
                return "我后天下午三点到。"
            }
        )
        let out1 = await basePolisher.polish("嗯那个我明天，不对，后天下午三点到", timing: .whileSpeaking)
        XCTAssertEqual(out1, .polished("我后天下午三点到。"))
        XCTAssertNil(cap1.lastLora)
        XCTAssertTrue(cap1.lastPrompt.contains("原文：我后天下午三点到"), "无 LoRA 时应先经过规则清洗再送给 0.5B 底座")
        XCTAssertEqual(cap1.lastDraft, "我后天下午三点到", "草稿就是交给模型整理的那段话")
        XCTAssertTrue(cap1.lastPrompt.contains("周三上午十点开会。"), "无 LoRA 时应附带 4-shot 护栏示例")

        // 2) 有 LoRA：先经 RULE 预清洗，再用精简单轮模板 + LoRA 路径 + 编辑安全护栏
        let cap2 = Capture()
        let loraPolisher = LocalLLMVoicePolisher(
            resolveModel: { LocalLLMVoicePolisher.ResolvedModel(modelURL: modelURL, loraURL: loraURL) },
            generateText: { model, fixedPrompt, prompt, draft, _ in
                cap2.lastPrompt = fixedPrompt + prompt
                cap2.lastDraft = draft
                cap2.lastLora = model.loraURL
                return "这个界面的布局有问题。"
            }
        )
        let out2 = await loraPolisher.polish("呃那个这个界面的不局有问题", timing: .whileSpeaking)
        XCTAssertEqual(out2, .polished("这个界面的布局有问题。"))
        XCTAssertEqual(cap2.lastLora, loraURL)
        XCTAssertTrue(cap2.lastPrompt.contains("待整理文本：这个界面的不局有问题"), "有 LoRA 时同样先做规则预清洗")
        XCTAssertEqual(cap2.lastDraft, "这个界面的不局有问题")
        XCTAssertFalse(cap2.lastPrompt.contains("周三上午十点开会。"), "有专用 LoRA 时不需要冗余 few-shot")

        // 2b) 有 LoRA 但模型跨音篡改专名：编辑安全护栏应拒收，交由回退链落回 RULE
        let badLoraPolisher = LocalLLMVoicePolisher(
            resolveModel: { LocalLLMVoicePolisher.ResolvedModel(modelURL: modelURL, loraURL: loraURL) },
            generateText: { _, _, _, _, _ in "我下周去成都出差。" }
        )
        let blockedOut = await badLoraPolisher.polish("我下周去杭州出差", timing: .whileSpeaking)
        XCTAssertEqual(blockedOut, .failed, "跨音替换地名必须被 VoicePolishEditGuard 拒收")

        // 3) Qwen3 禁用思考块并剥离残留 <think>...</think>
        let qwen3URL = URL(fileURLWithPath: "/tmp/Qwen3-0.6B-Q4_K_M.gguf")
        let qwen3Model = LocalLLMVoicePolisher.ResolvedModel(modelURL: qwen3URL)
        XCTAssertTrue(qwen3Model.isQwen3)
        let qwen3Prompt = LocalLLMVoicePolisher.prompt(for: "你好世界", model: qwen3Model)
        XCTAssertTrue(qwen3Prompt.hasSuffix("<think>\n\n</think>\n"))
        XCTAssertEqual(LocalLLMVoicePolisher.stripThinkBlocks("<think>思考</think>\n我后天到。"), "我后天到。")
    }

    /// 键盘进程超过系统的上限就会被杀掉，内存不够时不用模型
    func testLocalModelRunsOnlyWithEnoughMemory() async {
        func runs(cached: Bool, timing: VoicePolishTiming, inProcess: Bool, used: UInt64, limit: UInt64) async -> Bool {
            let polisher = LocalLLMVoicePolisher(
                resolveModel: { .init(modelURL: URL(fileURLWithPath: "/tmp/m.gguf"), memoryMiB: 30) },
                recognizerInProcess: { inProcess },
                isModelCached: { _ in cached },
                memory: { ProcessMemory(used: used << 20, available: (limit - used) << 20) },
                generateText: { _, _, _, _, _ in "明天下午三点开会。" }
            )
            let outcome = await polisher.polish("嗯那个明天下午三点开会", timing: timing)
            XCTAssertEqual(outcome == .unavailable, outcome != .polished("明天下午三点开会。"))
            return outcome != .unavailable
        }
        let waiting = VoicePolishTiming.waiting(until: .now + .seconds(5))
        // 识别也在键盘进程里跑（SenseVoice）：按剩的内存算，还在说就要给它多留一些
        for (cached, timing, available, expected) in [
            (true, waiting, 40, true), (true, waiting, 20, false),
            (true, .whileSpeaking, 60, true), (true, .whileSpeaking, 40, false),
            (false, waiting, 70, true), (false, waiting, 50, false),
            (false, .whileSpeaking, 100, true), (false, .whileSpeaking, 70, false),
        ] as [(Bool, VoicePolishTiming, UInt64, Bool)] {
            let result = await runs(cached: cached, timing: timing, inProcess: true, used: 177 - available, limit: 177)
            XCTAssertEqual(result, expected, "已加载 \(cached)，\(timing)，剩 \(available) MiB")
        }
        // Apple 的识别不占键盘的内存：总用量不超过上限的 80% 就用，没加载的连模型一起算
        for (cached, used, limit, expected) in [
            (true, 57, 77, true), (true, 63, 77, false), (true, 63, 90, true),
            (false, 20, 77, true), (false, 30, 77, false), (false, 30, 90, true),
        ] as [(Bool, UInt64, UInt64, Bool)] {
            for timing in [waiting, .whileSpeaking] {
                let result = await runs(cached: cached, timing: timing, inProcess: false, used: used, limit: limit)
                XCTAssertEqual(result, expected, "已加载 \(cached)，\(timing)，已用 \(used)，上限 \(limit) MiB")
            }
        }
    }

    func testLocalModelIsPreparedOnceAndReleasedAfterwards() async {
        let log = Log()
        let polisher = LocalLLMVoicePolisher(
            resolveModel: { .init(modelURL: URL(fileURLWithPath: "/tmp/m.gguf")) },
            generateText: { _, _, prompt, _, _ in
                log.add(prompt.isEmpty ? "准备" : "整理")
                return prompt.isEmpty ? "" : "明天下午三点开会。"
            },
            releaseMemory: { log.add("释放") }
        )
        polisher.release()
        polisher.prewarm()
        let outcome = await polisher.polish("明天下午三点开会", timing: .whileSpeaking)
        XCTAssertEqual(outcome, .polished("明天下午三点开会。"))
        polisher.release()
        await wait("用完要释放") { log.all.last == "释放" }
        XCTAssertEqual(log.all, ["准备", "整理", "释放"], "没用过模型时不用释放")
    }

    func testLocalModelRunsOneAtATime() async {
        let log = Log()
        let polisher = LocalLLMVoicePolisher(
            resolveModel: { .init(modelURL: URL(fileURLWithPath: "/tmp/m.gguf")) },
            generateText: { _, _, _, _, _ in
                log.add("开始")
                Thread.sleep(forTimeInterval: 0.03)
                log.add("结束")
                return "明天下午三点开会。"
            }
        )
        polisher.prewarm()
        async let one = polisher.polish("明天下午三点开会", timing: .whileSpeaking)
        async let two = polisher.polish("明天下午三点开会", timing: .whileSpeaking)
        _ = await (one, two)
        XCTAssertEqual(log.all, ["开始", "结束", "开始", "结束", "开始", "结束"])
    }

    func testLocalModelIsStoppedAtTheDeadline() async {
        let stop = DispatchSemaphore(value: 0)
        let polisher = LocalLLMVoicePolisher(
            resolveModel: { .init(modelURL: URL(fileURLWithPath: "/tmp/m.gguf")) },
            generateText: { _, _, _, _, _ in stop.wait(timeout: .now() + 5) == .success ? nil : "没有被停下" },
            cancelGeneration: { stop.signal() }
        )
        let start = ContinuousClock.now
        let outcome = await polisher.polish("明天下午三点开会", timing: .waiting(until: .now + .milliseconds(100)))
        XCTAssertEqual(outcome, .failed)
        XCTAssertLessThan(.now - start, .seconds(1))
    }

    func testFallbackPostCleansIsolatedErProtectsRealWordsAndBlocksNumericCorruptions() async {
        let modelURL = URL(fileURLWithPath: "/tmp/qwen2.5-0.5b-instruct-q4_k_m.gguf")
        let loraURL = URL(fileURLWithPath: "/tmp/qwen2.5-0.5b-voice-polish-lora.gguf")

        // 1) 截图二回放：LoRA 漏删实词「这个东西」被 EditGuard 拒收后，回退规则仍能稳定去掉「。呃，」
        let rejectingLora = LocalLLMVoicePolisher(
            resolveModel: { LocalLLMVoicePolisher.ResolvedModel(modelURL: modelURL, loraURL: loraURL) },
            generateText: { _, _, _, _, _ in "我上网查了一下，他能。问一个。9公分。" }
        )
        let chain1 = FallbackVoicePolisher(
            apple: StubModel(available: false, result: nil),
            local: rejectingLora
        )
        let out1 = await chain1.polish("我上网查了一下这个东西他是能。问一个。呃，9公分。")
        XCTAssertEqual(out1, "我上网查了一下这个东西他是能。问一个。9公分。")

        // 2) Apple 后端若漏留「。呃，」，统一出口安全清理仍能清除且通过原始文本护栏
        let leakyApple = StubModel(available: true, result: "明天开会。呃，下午三点。")
        let chain2 = FallbackVoicePolisher(apple: leakyApple, local: StubModel(available: false, result: nil))
        let out2 = await chain2.polish("明天开会。呃，下午三点。")
        XCTAssertEqual(out2, "明天开会。下午三点。")

        // 3) 保护词经完整回退链不被误删
        let timeoutLocal = StubModel(available: true, result: nil)
        let chain3 = FallbackVoicePolisher(apple: StubModel(available: false, result: nil), local: timeoutLocal)
        let out3 = await chain3.polish("额度不足请充值")
        XCTAssertEqual(out3, "额度不足请充值")
        let out4 = await chain3.polish("呃逆持续了多久")
        XCTAssertEqual(out4, "呃逆持续了多久")

        // 4) 后端破坏小数点/负号/百分号时被外层护栏拦截，回退至安全结果
        let badNumericApple = StubModel(available: true, result: "这里的距离是95公分。")
        let chain4 = FallbackVoicePolisher(apple: badNumericApple, local: StubModel(available: false, result: nil))
        let out5 = await chain4.polish("这里的距离是9.5公分。")
        XCTAssertEqual(out5, "这里的距离是9.5公分。")

        // 5) 审计 4.1：Apple 端侧模型与无 LoRA 本地底座也必须过严格编辑护栏，拦截改反否定、篡改数字/人名/顺序
        let meaningAlteringCases: [(String, String)] = [
            ("我明天不去公司了", "我明天去公司了"),
            ("明天我去公司开会", "明天我不去公司开会"),
            ("这个药不能和酒一起吃", "这个药能和酒一起吃"),
            ("帮我转给张伟三百块", "帮我转给张伟五百块"),
            ("帮我转给张伟三百块", "帮我转给李伟三百块"),
            ("从北京飞到上海多少钱", "从上海飞到北京多少钱"),
            ("我买了三个苹果和两个梨送给老师", "我买了三个苹果"),
        ]
        for (orig, bad) in meaningAlteringCases {
            let badApple = StubModel(available: true, result: bad)
            let cApple = FallbackVoicePolisher(apple: badApple, local: StubModel(available: false, result: nil))
            let resApple = await cApple.polish(orig)
            XCTAssertEqual(resApple, orig, "Apple 后端改变原意必须被严格护栏拦下：\(orig) -> \(bad)")

            let badBaseLocal = LocalLLMVoicePolisher(
                resolveModel: { LocalLLMVoicePolisher.ResolvedModel(modelURL: modelURL, loraURL: nil) },
                generateText: { _, _, _, _, _ in bad }
            )
            let cLocal = FallbackVoicePolisher(apple: StubModel(available: false, result: nil), local: badBaseLocal)
            let resLocal = await cLocal.polish(orig)
            XCTAssertEqual(resLocal, orig, "无 LoRA 本地底座改变原意必须被严格护栏拦下：\(orig) -> \(bad)")
        }

        // 6) 合理同音纠错仍可正常通过严格护栏
        let goodApple = StubModel(available: true, result: "他说得对，我们应该早点出发。")
        let cGood = FallbackVoicePolisher(apple: goodApple, local: StubModel(available: false, result: nil))
        let resGood = await cGood.polish("他说的对我们应该早点出发")
        XCTAssertEqual(resGood, "他说得对，我们应该早点出发。")
    }

    private static func contentText(_ text: String) -> String {
        let excluded = CharacterSet.whitespacesAndNewlines
            .union(.punctuationCharacters)
            .union(.symbols)
        let scalars = text.unicodeScalars.filter { s in
            let v = s.value
            if (0x3000...0x303F).contains(v) || (0xFF00...0xFFEF).contains(v) {
                return false
            }
            return !excluded.contains(s)
        }
        return String(String.UnicodeScalarView(scalars))
    }

    func testRealLocalGGUFVoicePolishIfModelProvided() async throws {
        guard let modelPath = ProcessInfo.processInfo.environment["IME_LLM_TEST_MODEL"],
              !modelPath.isEmpty,
              FileManager.default.fileExists(atPath: modelPath) else {
            throw XCTSkip("未设置 IME_LLM_TEST_MODEL，跳过真实 GGUF 语音整理端到端测试")
        }
        let url = URL(fileURLWithPath: modelPath)
        let loraURL: URL? = {
            guard let loraPath = ProcessInfo.processInfo.environment["IME_LLM_TEST_LORA"],
                  !loraPath.isEmpty,
                  FileManager.default.fileExists(atPath: loraPath) else {
                return nil
            }
            return URL(fileURLWithPath: loraPath)
        }()
        let local = LocalLLMVoicePolisher(
            resolveModel: { LocalLLMVoicePolisher.ResolvedModel(modelURL: url, loraURL: loraURL) },
            supportsLocalModel: { RustEngine.supportsLocalModel },
            isModelCached: { RustEngine.isLocalModelCached(at: $0) },
            memory: { ProcessMemory(used: 0, available: .max) },
            generateText: LocalLLMVoicePolisher.generateWithRustEngine,
            cancelGeneration: { RustEngine.cancelLocalModelGeneration() },
            releaseMemory: { LocalModelCoordinator.shared.softTrim() }
        )
        let chain = FallbackVoicePolisher(
            apple: StubModel(available: false, result: nil),
            local: local
        )
        let out1 = await chain.polish("嗯那个我明天，不对，后天下午三点到")
        XCTAssertEqual(Self.contentText(out1 ?? ""), "我后天下午三点到")

        if loraURL != nil {
            let out2 = await chain.polish("呃那个，我觉得这个颜色有点太亮了")
            XCTAssertEqual(Self.contentText(out2 ?? ""), "我觉得这个颜色有点太亮了")

            let out3 = await chain.polish("我们约在星巴克，不是不是，约在瑞幸见面")
            XCTAssertEqual(Self.contentText(out3 ?? ""), "我们约在瑞幸见面")
        }

        XCTAssertTrue(RustEngine.isLocalModelCached(at: url), "整理下一段还要用，先留着")
        chain.endDictation()
        await wait("说完以后放掉模型") { !RustEngine.isLocalModelCached(at: url) }
    }
}
