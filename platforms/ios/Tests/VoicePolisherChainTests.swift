import Foundation
import XCTest

@MainActor
final class VoicePolisherChainTests: XCTestCase {
    private final class StubPolisher: VoicePolishing {
        var knownAvailability: Bool?
        var nextRefreshResult: Bool?
        var prewarmCount = 0
        var calls: [String] = []
        var result: String?

        init(available: Bool?, result: String? = nil) {
            self.knownAvailability = available
            self.result = result
        }

        func refreshAvailability() async -> Bool {
            if let next = nextRefreshResult {
                knownAvailability = next
                return next
            }
            return knownAvailability ?? false
        }

        func prewarm() {
            prewarmCount += 1
        }

        func polish(_ text: String) async -> String? {
            calls.append(text)
            return result
        }
    }

    func testFallbackUsesAppleWhenAvailableAndAccepted() async {
        let apple = StubPolisher(available: true, result: "我后天下午三点到。")
        let local = StubPolisher(available: true, result: "不应该走到本地")
        let chain = FallbackVoicePolisher(apple: apple, local: local)

        let out = await chain.polish("嗯那个我明天，不对，后天下午三点到")
        XCTAssertEqual(out, "我后天下午三点到。")
        XCTAssertEqual(apple.calls.count, 1)
        XCTAssertTrue(local.calls.isEmpty)
    }

    func testFallbackRoutesToLocalWhenAppleUnavailable() async {
        let apple = StubPolisher(available: false, result: "不应调用")
        let local = StubPolisher(available: true, result: "把这个文件发给李四。")
        let chain = FallbackVoicePolisher(apple: apple, local: local)

        let out = await chain.polish("把这个文件发给张三，哦不是，发给李四")
        XCTAssertEqual(out, "把这个文件发给李四。")
        XCTAssertTrue(apple.calls.isEmpty)
        XCTAssertEqual(local.calls.count, 1)
    }

    func testFallbackDropsToRuleWhenAppleHallucinatesAndLocalUnavailable() async {
        // Apple 误回答了问句（会被 VoicePolishGuard 拒收），本地模型未下载 -> 自动落到规则清洗
        let apple = StubPolisher(available: true, result: "今天北京晴转多云，最高气温二十度。")
        let local = StubPolisher(available: false, result: nil)
        let chain = FallbackVoicePolisher(apple: apple, local: local)

        let out = await chain.polish("嗯那个明天北京天气怎么样啊")
        XCTAssertEqual(out, "明天北京天气怎么样啊")
        XCTAssertEqual(apple.calls.count, 1)
        XCTAssertTrue(local.calls.isEmpty)
    }

    func testFallbackFallsBackToRuleWhenLocalHallucinatesOrTimesOut() async {
        let apple = StubPolisher(available: false, result: nil)
        let local = StubPolisher(available: true, result: nil)
        let chain = FallbackVoicePolisher(apple: apple, local: local)

        let out = await chain.polish("嗯那个我明天，不对，后天下午三点到")
        XCTAssertEqual(out, "我后天下午三点到")
    }

    func testDamagedModelResultFallsBackToRules() async {
        let local = StubPolisher(available: true, result: "不清楚的事情，你别着急下结论。")
        let chain = FallbackVoicePolisher(apple: StubPolisher(available: false), local: local)

        let out = await chain.polish("就是说不清楚的事情，你你你别着急下结论。")
        XCTAssertEqual(local.calls.count, 1)
        XCTAssertEqual(out, "就是说不清楚的事情，你别着急下结论。")
    }

    /// 长口述模型在时限内写不完，不该让人白等，直接用规则
    func testLongTextSkipsModelsAndUsesRules() async {
        let apple = StubPolisher(available: true, result: "不应该走到模型")
        let local = StubPolisher(available: true, result: "不应该走到模型")
        let chain = FallbackVoicePolisher(apple: apple, local: local)
        let body = String(repeating: "我们把这个季度的发布计划再过一遍，", count: 12) + "就这样。"
        XCTAssertGreaterThan(VoicePolishGuard.contentCount(body), FallbackVoicePolisher.modelMaxLength)

        let out = await chain.polish("嗯，" + body)
        XCTAssertTrue(apple.calls.isEmpty)
        XCTAssertTrue(local.calls.isEmpty)
        XCTAssertEqual(out, body)
    }

    func testRefreshAvailabilityPrewarmsAppleWhenColdStartBecomesReady() async {
        let apple = StubPolisher(available: nil, result: nil)
        apple.nextRefreshResult = true
        let local = StubPolisher(available: false, result: nil)
        let chain = FallbackVoicePolisher(apple: apple, local: local)

        let ok = await chain.refreshAvailability()
        XCTAssertTrue(ok)
        XCTAssertEqual(apple.prewarmCount, 1)
    }

    func testFallbackPolishResolvesUnknownAvailabilityOnColdStart() async {
        let apple = StubPolisher(available: nil, result: "我后天下午三点到。")
        apple.nextRefreshResult = true
        let local = StubPolisher(available: true, result: "不应走到本地")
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
            var lastLora: URL?
        }
        let cap1 = Capture()
        let basePolisher = LocalLLMVoicePolisher(
            resolveModel: { LocalLLMVoicePolisher.ResolvedModel(modelURL: modelURL, loraURL: nil) },
            generateText: { model, prompt, _ in
                cap1.lastPrompt = prompt
                cap1.lastLora = model.loraURL
                return "我后天下午三点到。"
            }
        )
        let out1 = await basePolisher.polish("嗯那个我明天，不对，后天下午三点到")
        XCTAssertEqual(out1, "我后天下午三点到。")
        XCTAssertNil(cap1.lastLora)
        XCTAssertTrue(cap1.lastPrompt.contains("原文：我后天下午三点到"), "无 LoRA 时应先经过规则清洗再送给 0.5B 底座")
        XCTAssertTrue(cap1.lastPrompt.contains("周三上午十点开会。"), "无 LoRA 时应附带 4-shot 护栏示例")

        // 2) 有 LoRA：先经 RULE 预清洗，再用精简单轮模板 + LoRA 路径 + 编辑安全护栏
        let cap2 = Capture()
        let loraPolisher = LocalLLMVoicePolisher(
            resolveModel: { LocalLLMVoicePolisher.ResolvedModel(modelURL: modelURL, loraURL: loraURL) },
            generateText: { model, prompt, _ in
                cap2.lastPrompt = prompt
                cap2.lastLora = model.loraURL
                return "这个界面的布局有问题。"
            }
        )
        let out2 = await loraPolisher.polish("呃那个这个界面的不局有问题")
        XCTAssertEqual(out2, "这个界面的布局有问题。")
        XCTAssertEqual(cap2.lastLora, loraURL)
        XCTAssertTrue(cap2.lastPrompt.contains("待整理文本：这个界面的不局有问题"), "有 LoRA 时同样先做规则预清洗")
        XCTAssertFalse(cap2.lastPrompt.contains("周三上午十点开会。"), "有专用 LoRA 时不需要冗余 few-shot")

        // 2b) 有 LoRA 但模型跨音篡改专名：编辑安全护栏应拒收返回 nil，交由回退链落回 RULE
        let badLoraPolisher = LocalLLMVoicePolisher(
            resolveModel: { LocalLLMVoicePolisher.ResolvedModel(modelURL: modelURL, loraURL: loraURL) },
            generateText: { _, _, _ in "我下周去成都出差。" }
        )
        let blockedOut = await badLoraPolisher.polish("我下周去杭州出差")
        XCTAssertNil(blockedOut, "跨音替换地名必须被 VoicePolishEditGuard 拒收")

        // 3) Qwen3 禁用思考块并剥离残留 <think>...</think>
        let qwen3URL = URL(fileURLWithPath: "/tmp/Qwen3-0.6B-Q4_K_M.gguf")
        let qwen3Model = LocalLLMVoicePolisher.ResolvedModel(modelURL: qwen3URL)
        XCTAssertTrue(qwen3Model.isQwen3)
        let qwen3Prompt = LocalLLMVoicePolisher.buildPrompt(for: "你好世界", model: qwen3Model)
        XCTAssertTrue(qwen3Prompt.hasSuffix("<think>\n\n</think>\n"))
        XCTAssertEqual(LocalLLMVoicePolisher.stripThinkBlocks("<think>思考</think>\n我后天到。"), "我后天到。")
    }

    func testLocalPolisherRespectsMemoryGuardOnlyWhenUncached() async {
        let modelURL = URL(fileURLWithPath: "/tmp/qwen2.5-0.5b-instruct-q4_k_m.gguf")

        // 未命中共享缓存且剩余内存不足 -> 跳过本地模型，返回 nil（不冒险触发 Jetsam）
        let lowMemUncached = LocalLLMVoicePolisher(
            resolveModel: { LocalLLMVoicePolisher.ResolvedModel(modelURL: modelURL) },
            isModelCached: { _ in false },
            availableMemory: { 40 * 1024 * 1024 },
            generateText: { _, _, _ in
                XCTFail("低内存且未缓存时不应调用生成")
                return nil
            }
        )
        let resUncached = await lowMemUncached.polish("嗯那个明天下午三点开会")
        XCTAssertNil(resUncached)

        // 已命中共享缓存（零额外权重加载，且生成前会先释放打分上下文）-> 允许直接复用
        let cachedPolisher = LocalLLMVoicePolisher(
            resolveModel: { LocalLLMVoicePolisher.ResolvedModel(modelURL: modelURL) },
            isModelCached: { _ in true },
            availableMemory: { 40 * 1024 * 1024 },
            generateText: { _, _, _ in "明天下午三点开会。" }
        )
        let resCached = await cachedPolisher.polish("嗯那个明天下午三点开会")
        XCTAssertEqual(resCached, "明天下午三点开会。")
    }

    func testFallbackPostCleansIsolatedErProtectsRealWordsAndBlocksNumericCorruptions() async {
        let modelURL = URL(fileURLWithPath: "/tmp/qwen2.5-0.5b-instruct-q4_k_m.gguf")
        let loraURL = URL(fileURLWithPath: "/tmp/qwen2.5-0.5b-voice-polish-lora.gguf")

        // 1) 截图二回放：LoRA 漏删实词「这个东西」被 EditGuard 拒收后，回退规则仍能稳定去掉「。呃，」
        let rejectingLora = LocalLLMVoicePolisher(
            resolveModel: { LocalLLMVoicePolisher.ResolvedModel(modelURL: modelURL, loraURL: loraURL) },
            generateText: { _, _, _ in "我上网查了一下，他能。问一个。9公分。" }
        )
        let chain1 = FallbackVoicePolisher(
            apple: StubPolisher(available: false, result: nil),
            local: rejectingLora
        )
        let out1 = await chain1.polish("我上网查了一下这个东西他是能。问一个。呃，9公分。")
        XCTAssertEqual(out1, "我上网查了一下这个东西他是能。问一个。9公分。")

        // 2) Apple 后端若漏留「。呃，」，统一出口安全清理仍能清除且通过原始文本护栏
        let leakyApple = StubPolisher(available: true, result: "明天开会。呃，下午三点。")
        let chain2 = FallbackVoicePolisher(apple: leakyApple, local: StubPolisher(available: false, result: nil))
        let out2 = await chain2.polish("明天开会。呃，下午三点。")
        XCTAssertEqual(out2, "明天开会。下午三点。")

        // 3) 保护词经完整回退链不被误删
        let timeoutLocal = StubPolisher(available: true, result: nil)
        let chain3 = FallbackVoicePolisher(apple: StubPolisher(available: false, result: nil), local: timeoutLocal)
        let out3 = await chain3.polish("额度不足请充值")
        XCTAssertEqual(out3, "额度不足请充值")
        let out4 = await chain3.polish("呃逆持续了多久")
        XCTAssertEqual(out4, "呃逆持续了多久")

        // 4) 后端破坏小数点/负号/百分号时被外层护栏拦截，回退至安全结果
        let badNumericApple = StubPolisher(available: true, result: "这里的距离是95公分。")
        let chain4 = FallbackVoicePolisher(apple: badNumericApple, local: StubPolisher(available: false, result: nil))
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
            let badApple = StubPolisher(available: true, result: bad)
            let cApple = FallbackVoicePolisher(apple: badApple, local: StubPolisher(available: false, result: nil))
            let resApple = await cApple.polish(orig)
            XCTAssertEqual(resApple, orig, "Apple 后端改变原意必须被严格护栏拦下：\(orig) -> \(bad)")

            let badBaseLocal = LocalLLMVoicePolisher(
                resolveModel: { LocalLLMVoicePolisher.ResolvedModel(modelURL: modelURL, loraURL: nil) },
                generateText: { _, _, _ in bad }
            )
            let cLocal = FallbackVoicePolisher(apple: StubPolisher(available: false, result: nil), local: badBaseLocal)
            let resLocal = await cLocal.polish(orig)
            XCTAssertEqual(resLocal, orig, "无 LoRA 本地底座改变原意必须被严格护栏拦下：\(orig) -> \(bad)")
        }

        // 6) 合理同音纠错仍可正常通过严格护栏
        let goodApple = StubPolisher(available: true, result: "他说得对，我们应该早点出发。")
        let cGood = FallbackVoicePolisher(apple: goodApple, local: StubPolisher(available: false, result: nil))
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
            availableMemory: { .max },
            generateText: { model, prompt, maxTokens in
                RustEngine.generateWithLocalModel(
                    modelURL: model.modelURL,
                    loraURL: model.loraURL,
                    prompt: prompt,
                    contextSize: 768,
                    maxTokens: maxTokens,
                    stop: "<|im_end|>"
                )
            },
            cancelGeneration: { RustEngine.cancelLocalModelGeneration() }
        )
        let chain = FallbackVoicePolisher(
            apple: StubPolisher(available: false, result: nil),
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
    }
}
