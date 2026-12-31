import XCTest

extension LocalModelLoader {
    /// 测试里只关心还剩多少内存：当作键盘自己什么都没用，剩下的就是整个上限
    convenience init(
        coordinator: LocalModelCoordinator? = nil,
        queue: DispatchQueue? = nil,
        availableMemory: @escaping () -> UInt64,
        now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    ) {
        self.init(coordinator: coordinator, queue: queue,
                  memory: { ProcessMemory(used: 0, available: availableMemory()) }, now: now)
    }
}

/// 刚好够加载测试里的模型文件（不在目录里，按最大的模型算）：加载后的总用量正好是上限的 80%
private let justEnoughMemory = LocalModelLoader.unknownModelResidentBytes / 4 * 5

/// AIController 按设置接线，以及本地模型的内存门槛
@MainActor
final class AIWiringTests: XCTestCase {
    private func makeModelFile() throws -> URL {
        let url = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("model-\(UUID()).gguf")
        try Data([0]).write(to: url)
        addTeardownBlock { try? FileManager.default.removeItem(at: url) }
        return url
    }

    private func waitForState(_ loader: LocalModelLoader, _ state: LocalModelLoader.State) async {
        if loader.state == state { return }
        let reached = expectation(description: "状态变为 \(state)")
        loader.onStateChange = { if $0 == state { reached.fulfill() } }
        await fulfillment(of: [reached], timeout: 2)
    }

    /// 等串行队列上已排的活干完
    private func drain(_ queue: DispatchQueue) async {
        await withCheckedContinuation { continuation in
            queue.async { continuation.resume() }
        }
    }

    // MARK: - AIController

    func testAppleModeAnswersChoiceRequestsWhenAvailable() {
        let model = FakeChoiceModel()
        let ai = AIController(chooser: AppleModelChooser(model: model))
        let engine = RecordingEngine()
        var settings = IMESettings()
        settings.aiMode = .apple
        ai.apply(settings)
        ai.attach(engine)
        XCTAssertNotNil(engine.onChoiceRequest)
        XCTAssertEqual(model.prewarmCount, 1)
        XCTAssertEqual(ai.statusText, "AI 选词 · Apple 端侧模型")
    }

    func testAppleModeWithoutModelLeavesEngineAlone() {
        let model = FakeChoiceModel()
        model.isAvailable = false
        let ai = AIController(chooser: AppleModelChooser(model: model))
        let engine = RecordingEngine()
        ai.attach(engine)
        ai.apply(IMESettings())
        XCTAssertNil(engine.onChoiceRequest)
        XCTAssertEqual(model.prewarmCount, 0)
        XCTAssertTrue(ai.statusText.contains("不可用"))
    }

    func testAppleModeFallsBackToTheSelectedLocalModelWhenAppleIsUnavailable() async throws {
        let model = FakeChoiceModel()
        model.isAvailable = false
        let file = try makeModelFile()
        let queue = DispatchQueue(label: "test.local-model")
        let loader = LocalModelLoader(queue: queue, availableMemory: { .max })
        let ai = AIController(chooser: AppleModelChooser(model: model), localLoader: loader,
                              localModelURL: { $0.localModelID == "picked" ? file : nil })
        let engine = RecordingEngine()
        ai.attach(engine)
        var settings = IMESettings()
        settings.aiMode = .apple
        settings.localModelID = "picked"
        ai.apply(settings)
        XCTAssertEqual(ai.statusText, "Apple 端侧模型不可用，正在加载本地模型…")
        await waitForState(loader, .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)
        XCTAssertNil(engine.onChoiceRequest, "Apple 模型用不了，不应发选词请求")
        XCTAssertEqual(model.prewarmCount, 0)
        XCTAssertEqual(ai.statusText, "AI 选词 · 本地模型（Apple 端侧模型不可用）")

        // Apple 端侧模型好了：换回它，本地模型卸掉
        model.isAvailable = true
        ai.apply(settings)
        await drain(queue)
        XCTAssertFalse(engine.isLocalModelLoaded)
        XCTAssertNotNil(engine.onChoiceRequest)
        XCTAssertEqual(ai.statusText, "AI 选词 · Apple 端侧模型")
    }

    func testAppleModeWithoutAnyModelUsesRules() async throws {
        let model = FakeChoiceModel()
        model.isAvailable = false
        let queue = DispatchQueue(label: "test.local-model")
        let loader = LocalModelLoader(queue: queue, availableMemory: { .max })
        // 选了模型但文件不在：不加载，状态写按词频选词
        let ai = AIController(chooser: AppleModelChooser(model: model), localLoader: loader,
                              localModelURL: { _ in URL(fileURLWithPath: "/no/such/model.gguf") })
        let engine = RecordingEngine()
        ai.attach(engine)
        var settings = IMESettings()
        settings.aiMode = .apple
        settings.localModelID = "picked"
        ai.apply(settings)
        await drain(queue)
        XCTAssertFalse(engine.isLocalModelLoaded)
        XCTAssertEqual(loader.state, .missing)
        XCTAssertEqual(ai.statusText, "Apple 端侧模型不可用，按词频选词")
        // 没选模型：同样只按词频
        settings.localModelID = nil
        ai.apply(settings)
        XCTAssertEqual(ai.statusText, "Apple 端侧模型不可用，按词频选词")
    }

    /// 轮询等加载器到某个状态。不像 waitForState 那样换掉 onStateChange：AIController 靠它刷新状态
    private func poll(_ loader: LocalModelLoader, until state: LocalModelLoader.State) async {
        for _ in 0..<200 where loader.state != state {
            try? await Task.sleep(for: .milliseconds(10))
        }
    }

    /// 键盘显示期间 Apple 端侧模型变得可用：选词器要到下次出现才接上。
    /// 在那之前，本地模型加载完、被内存警告卸掉，状态都要照实说，不能说成在用 Apple 端侧模型
    func testStatusFollowsTheRouteChosenAtAppearanceNotLiveAvailability() async throws {
        let model = FakeChoiceModel()
        model.isAvailable = false
        let file = try makeModelFile()
        let queue = DispatchQueue(label: "test.local-model")
        var memory: UInt64 = .max
        let loader = LocalModelLoader(queue: queue, availableMemory: { memory })
        let ai = AIController(chooser: AppleModelChooser(model: model), localLoader: loader,
                              localModelURL: { $0.localModelID == "picked" ? file : nil })
        var shown: [String] = []
        ai.onStatusChange = { shown.append($0) }
        let engine = RecordingEngine()
        ai.attach(engine)
        var settings = IMESettings()
        settings.aiMode = .apple
        settings.localModelID = "picked"
        ai.apply(settings)

        // 本地模型还在加载时 Apple 端侧模型好了；加载完成照样报本地模型
        model.isAvailable = true
        await poll(loader, until: .loaded)
        XCTAssertEqual(loader.state, .loaded)
        XCTAssertNil(engine.onChoiceRequest, "这次显示期间选词器没有接上")
        XCTAssertEqual(ai.statusText, "AI 选词 · 本地模型（Apple 端侧模型不可用）")
        XCTAssertEqual(shown.last, "AI 选词 · 本地模型（Apple 端侧模型不可用）")

        // 内存警告且余量不足时卸掉本地模型：实际只剩词频和规则
        memory = 10 * 1024 * 1024
        ai.didReceiveMemoryWarning()
        await drain(queue)
        XCTAssertFalse(engine.isLocalModelLoaded)
        XCTAssertEqual(loader.state, .unloadedForMemory)
        XCTAssertEqual(ai.statusText, "Apple 端侧模型不可用，按词频选词")
        XCTAssertEqual(shown.last, "Apple 端侧模型不可用，按词频选词")
        XCTAssertFalse(shown.contains("AI 选词 · Apple 端侧模型"), "从没接上 Apple 端侧模型，状态不能这么说")

        // 下次出现才换成 Apple 端侧模型
        ai.apply(settings)
        XCTAssertNotNil(engine.onChoiceRequest)
        XCTAssertEqual(ai.statusText, "AI 选词 · Apple 端侧模型")
    }

    /// 只按规则的路线也一样：显示期间 Apple 端侧模型变得可用，状态不跟着变
    func testRulesRouteStatusDoesNotFollowLiveAvailability() {
        let model = FakeChoiceModel()
        model.isAvailable = false
        let ai = AIController(chooser: AppleModelChooser(model: model),
                              localLoader: LocalModelLoader(availableMemory: { .max }),
                              localModelURL: { _ in nil })
        let engine = RecordingEngine()
        ai.attach(engine)
        ai.apply(IMESettings())
        model.isAvailable = true
        XCTAssertNil(engine.onChoiceRequest)
        XCTAssertEqual(ai.statusText, "Apple 端侧模型不可用，按词频选词")
    }

    func testOffAndLocalModesDoNotAskTheChooser() {
        let ai = AIController(chooser: AppleModelChooser(model: FakeChoiceModel()),
                              localLoader: LocalModelLoader(availableMemory: { 0 }))
        let engine = RecordingEngine()
        ai.attach(engine)
        XCTAssertNotNil(engine.onChoiceRequest)
        var settings = IMESettings()
        settings.aiMode = .off
        ai.apply(settings)
        XCTAssertNil(engine.onChoiceRequest)
        XCTAssertEqual(ai.statusText, "AI 选词已关闭")
        settings.aiMode = .local
        settings.localModelID = nil
        ai.apply(settings)
        XCTAssertNil(engine.onChoiceRequest)
        XCTAssertEqual(ai.localLoader.state, .missing)
    }

    /// 端到端：MockEngine 发请求 → 假模型回答 → 引擎把答案提到首位
    func testChoiceFlowsFromEngineThroughChooserBack() async throws {
        let scheduler = ManualScheduler()
        let engine = MockEngine(schedule: scheduler.schedule)
        let model = FakeChoiceModel()
        model.behavior = .answer("你号")
        let ai = AIController(chooser: AppleModelChooser(model: model))
        ai.attach(engine)
        var updates = 0
        engine.onAsyncUpdate = { updates += 1 }

        for c in "nihao" { _ = engine.handle(.character(c)) }
        scheduler.run(upTo: 0)
        XCTAssertEqual(model.requests.count, 0, "请求在模型那边是异步执行的")
        for _ in 0..<50 where scheduler.pending.isEmpty {
            try await Task.sleep(for: .milliseconds(10))
        }
        scheduler.runAll()
        XCTAssertEqual(model.requests.map(\.candidates), [["你好", "拟好", "你号"]])
        XCTAssertEqual(updates, 1)
        let view = engine.refreshAfterAI()
        XCTAssertEqual(view.visibleCandidates.first?.text, "你号")
        XCTAssertEqual(view.visibleCandidates.first?.aiBoosted, true)
    }

    // MARK: - LocalModelLoader

    func testLocalModelLoadsInBackgroundWhenMemoryAllows() async throws {
        let queue = DispatchQueue(label: "test.local-model")
        let loader = LocalModelLoader(queue: queue, availableMemory: { 200 * 1024 * 1024 })
        let engine = MockEngine()
        loader.load(try makeModelFile(), into: engine)
        XCTAssertEqual(loader.state, .loading, "加载不在调用线程上做")
        await waitForState(loader, .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)
    }

    func testLocalModelSkippedBelowMemoryThreshold() throws {
        let loader = LocalModelLoader(availableMemory: { justEnoughMemory - 1 })
        let engine = MockEngine()
        loader.load(try makeModelFile(), into: engine)
        XCTAssertEqual(loader.state, .skippedLowMemory)
        XCTAssertFalse(engine.isLocalModelLoaded)
    }

    func testMissingModelFile() {
        let loader = LocalModelLoader(availableMemory: { .max })
        let engine = MockEngine()
        loader.load(URL(fileURLWithPath: "/nonexistent/model.gguf"), into: engine)
        XCTAssertEqual(loader.state, .missing)
        loader.load(nil, into: engine)
        XCTAssertEqual(loader.state, .missing)
    }

    func testMemoryWarningUnloadsAndBlocksReloadUntilNextAppearance() async throws {
        let queue = DispatchQueue(label: "test.local-model")
        var memory: UInt64 = 200 * 1024 * 1024
        let loader = LocalModelLoader(queue: queue, availableMemory: { memory })
        let engine = MockEngine()
        let url = try makeModelFile()
        loader.load(url, into: engine)
        await waitForState(loader, .loaded)

        memory = 10 * 1024 * 1024
        loader.didReceiveMemoryWarning(engine: engine)
        XCTAssertEqual(loader.state, .unloadedForMemory)
        await drain(queue)
        XCTAssertFalse(engine.isLocalModelLoaded)

        memory = 200 * 1024 * 1024
        loader.load(url, into: engine)
        XCTAssertEqual(loader.state, .unloadedForMemory, "同一次显示里不再重试")

        loader.keyboardWillAppear()
        loader.load(url, into: engine)
        await waitForState(loader, .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)
    }

    func testMemoryWarningDuringLoadEndsUnloaded() async throws {
        let queue = DispatchQueue(label: "test.local-model")
        var memory: UInt64 = 200 * 1024 * 1024
        let loader = LocalModelLoader(queue: queue, availableMemory: { memory })
        let engine = MockEngine()
        loader.load(try makeModelFile(), into: engine)
        memory = 10 * 1024 * 1024
        loader.didReceiveMemoryWarning(engine: engine)
        await drain(queue)
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(loader.state, .unloadedForMemory, "过期的加载结果不能把状态改回已加载")
        XCTAssertFalse(engine.isLocalModelLoaded)
    }

    // MARK: - 换模型、加载失败、模式切换（SW-6、SW-A1）

    /// 模拟真机：引擎里有模型时剩余内存不够再加载一份，卸掉之后才够
    private func realisticMemory(_ engine: RecordingEngine) -> () -> UInt64 {
        { engine.isLocalModelLoaded ? 60 * 1024 * 1024 : 200 * 1024 * 1024 }
    }

    func testSwitchingModelsUnloadsFirstThenChecksMemory() async throws {
        let queue = DispatchQueue(label: "test.local-model")
        let engine = RecordingEngine()
        let loader = LocalModelLoader(queue: queue, availableMemory: realisticMemory(engine))
        let a = try makeModelFile()
        let b = try makeModelFile()
        loader.load(a, into: engine)
        await waitForState(loader, .loaded)

        loader.load(b, into: engine)
        XCTAssertEqual(loader.state, .loading, "旧模型还在时量到的内存不算数，不能报内存不足")
        await waitForState(loader, .loaded)
        XCTAssertEqual(engine.loadedModel, b)
        XCTAssertEqual(engine.modelEvents, [.load(a), .unload, .load(b)], "先卸旧的再加载新的")
    }

    func testSwitchingModelsReportsLowMemoryMeasuredAfterUnloading() async throws {
        let queue = DispatchQueue(label: "test.local-model")
        let engine = RecordingEngine()
        var memory: UInt64 = 200 * 1024 * 1024
        let loader = LocalModelLoader(queue: queue, availableMemory: { memory })
        loader.load(try makeModelFile(), into: engine)
        await waitForState(loader, .loaded)

        memory = 50 * 1024 * 1024
        loader.load(try makeModelFile(), into: engine)
        await waitForState(loader, .skippedLowMemory)
        XCTAssertFalse(engine.isLocalModelLoaded, "旧模型已经卸掉")
        XCTAssertEqual(engine.modelEvents.count, 2, "内存不够就不加载新模型")
    }

    func testFailedReplacementLeavesNoModel() async throws {
        let queue = DispatchQueue(label: "test.local-model")
        let engine = RecordingEngine()
        let loader = LocalModelLoader(queue: queue, availableMemory: realisticMemory(engine))
        let a = try makeModelFile()
        let broken = try makeModelFile()
        engine.failingModels = [broken]
        loader.load(a, into: engine)
        await waitForState(loader, .loaded)
        loader.load(broken, into: engine)
        await waitForState(loader, .failed)
        XCTAssertFalse(engine.isLocalModelLoaded)
        // 失败之后还能换回能用的模型
        loader.load(a, into: engine)
        await waitForState(loader, .loaded)
        XCTAssertEqual(engine.loadedModel, a)
    }

    /// 状态是 .failed 等「不该有模型」的状态，引擎里却有模型：卸载和内存警告照样卸掉
    func testUnloadAndMemoryWarningActWheneverTheEngineHasAModel() async throws {
        let queue = DispatchQueue(label: "test.local-model")
        let engine = RecordingEngine()
        var memory: UInt64 = .max
        let loader = LocalModelLoader(queue: queue, availableMemory: { memory })
        let broken = try makeModelFile()
        engine.failingModels = [broken]
        loader.load(broken, into: engine)
        await waitForState(loader, .failed)

        engine.forceLoadedModel(try makeModelFile())
        memory = 10 * 1024 * 1024
        loader.didReceiveMemoryWarning(engine: engine)
        XCTAssertEqual(loader.state, .unloadedForMemory)
        await drain(queue)
        XCTAssertFalse(engine.isLocalModelLoaded, "内存警告必须卸掉引擎里的模型")

        memory = .max
        loader.keyboardWillAppear()
        engine.forceLoadedModel(try makeModelFile())
        loader.unload(into: engine)
        await drain(queue)
        XCTAssertFalse(engine.isLocalModelLoaded)
    }

    /// 换到 Apple 或关闭时，本地模型（哪怕加载失败留下的状态不对）一律卸掉，Apple 选词器不会被本地模型悄悄顶掉
    func testAppleAndOffModesNeverKeepALocalModel() async throws {
        let queue = DispatchQueue(label: "test.local-model")
        let engine = RecordingEngine()
        let loader = LocalModelLoader(queue: queue, availableMemory: { .max })
        let ai = AIController(chooser: AppleModelChooser(model: FakeChoiceModel()), localLoader: loader)
        ai.attach(engine)
        let broken = try makeModelFile()
        engine.failingModels = [broken]
        var settings = IMESettings()
        settings.aiMode = .local
        settings.localModelID = nil
        ai.apply(settings)
        XCTAssertEqual(loader.state, .missing)

        // 加载失败的状态下引擎里却有模型
        loader.load(broken, into: engine)
        await waitForState(loader, .failed)
        engine.forceLoadedModel(try makeModelFile())
        settings.aiMode = .apple
        ai.apply(settings)
        await drain(queue)
        XCTAssertFalse(engine.isLocalModelLoaded)
        XCTAssertNotNil(engine.onChoiceRequest)

        // 正常加载完成后换成关闭
        let model = try makeModelFile()
        loader.load(model, into: engine)
        await waitForState(loader, .loaded)
        settings.aiMode = .off
        ai.apply(settings)
        await drain(queue)
        XCTAssertFalse(engine.isLocalModelLoaded)
        XCTAssertEqual(loader.state, .idle)

        // 加载还在队列里时换成 Apple：加载完也会被随后排队的卸载卸掉
        settings.aiMode = .local
        ai.apply(settings)
        loader.load(model, into: engine)
        XCTAssertEqual(loader.state, .loading)
        settings.aiMode = .apple
        ai.apply(settings)
        await drain(queue)
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertFalse(engine.isLocalModelLoaded)
        XCTAssertEqual(loader.state, .idle, "过期的加载结果不能把状态改回已加载")
    }

    // MARK: - 引擎作废请求（SW-7）

    func testEngineCancelStopsTheChooserWithoutDelivering() async {
        let model = FakeChoiceModel()
        model.behavior = .hang
        let chooser = AppleModelChooser(model: model)
        let ai = AIController(chooser: chooser, localLoader: LocalModelLoader(availableMemory: { 0 }))
        let engine = RecordingEngine()
        ai.attach(engine)
        let request = IMEChoiceRequest(id: 7, context: "上文", pinyin: "shiyan", candidates: ["实验", "誓言"])
        engine.onChoiceRequest?(request)
        XCTAssertTrue(chooser.isBusy)
        engine.onChoiceCancel?(6)
        XCTAssertTrue(chooser.isBusy, "别的编号不影响")
        engine.onChoiceCancel?(7)
        XCTAssertFalse(chooser.isBusy)
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertFalse(engine.calls.contains { if case .deliverChoice = $0 { return true } else { return false } },
                       "引擎作废的请求不交回")
    }

    // MARK: - 同一扩展进程内多控制器协同（跨应用切换不误报内存不足）

    func testPeerControllerReusesModelInsteadOfReportingLowMemory() async throws {
        let queue = DispatchQueue(label: "test.local-model.shared")
        let coordinator = LocalModelCoordinator(queue: queue)
        let engine1 = RecordingEngine()
        let engine2 = RecordingEngine()
        // 模拟真机 177MB 进程上限：任意一个控制器装着模型时，进程剩余内存只剩 80MB（低于加载门槛）
        let sharedMemory: () -> UInt64 = {
            (engine1.isLocalModelLoaded || engine2.isLocalModelLoaded)
                ? 80 * 1024 * 1024
                : 160 * 1024 * 1024
        }
        let modelFile = try makeModelFile()
        let loader1 = LocalModelLoader(coordinator: coordinator, availableMemory: sharedMemory)
        let loader2 = LocalModelLoader(coordinator: coordinator, availableMemory: sharedMemory)
        let ai1 = AIController(chooser: AppleModelChooser(model: FakeChoiceModel()),
                               localLoader: loader1,
                               localModelURL: { _ in modelFile })
        let ai2 = AIController(chooser: AppleModelChooser(model: FakeChoiceModel()),
                               localLoader: loader2,
                               localModelURL: { _ in modelFile })

        var settings = IMESettings()
        settings.aiMode = .local
        settings.localModelID = "qwen3-0.6b-q4km"

        // 1. 先在「AI 拼音」App 的试一试框里加载本地模型
        ai1.attach(engine1)
        ai1.apply(settings)
        await poll(loader1, until: .loaded)
        XCTAssertTrue(engine1.isLocalModelLoaded)
        XCTAssertEqual(ai1.statusText, "AI 选词 · 本地模型")

        // 2. 切到别的 App（如搜索框 / 微信）：系统在同一扩展进程新建第二个控制器，此时进程剩余内存仅 80MB，
        //    应当复用并接管已驻留的模型，不能误报「内存不足，本地模型没有加载」
        ai2.attach(engine2)
        ai2.apply(settings)
        await poll(loader2, until: .loaded)
        await drain(queue)
        XCTAssertTrue(engine2.isLocalModelLoaded)
        XCTAssertFalse(engine1.isLocalModelLoaded, "旧控制器的引用应已卸下，同一时刻只留一份")
        XCTAssertEqual(loader1.state, .idle)
        XCTAssertEqual(ai2.statusText, "AI 选词 · 本地模型")

        // 3. 回到第一个控制器继续打字时，按需无缝接回本地模型
        ai1.restoreLocalModelIfYielded()
        await poll(loader1, until: .loaded)
        await drain(queue)
        XCTAssertTrue(engine1.isLocalModelLoaded)
        XCTAssertFalse(engine2.isLocalModelLoaded)
        XCTAssertEqual(ai1.statusText, "AI 选词 · 本地模型")
    }

    func testPeerControllerModelSwitchAndOffEvictsBackgroundPeer() async throws {
        let queue = DispatchQueue(label: "test.local-model.switch")
        let engine1 = RecordingEngine()
        let engine2 = RecordingEngine()
        var lowMemory = false
        let sharedMemory: () -> UInt64 = {
            if lowMemory { return 10 * 1024 * 1024 }
            return (engine1.isLocalModelLoaded || engine2.isLocalModelLoaded)
                ? 80 * 1024 * 1024
                : 160 * 1024 * 1024
        }
        let coordinator = LocalModelCoordinator(queue: queue, availableMemory: sharedMemory)
        let a = try makeModelFile()
        let b = try makeModelFile()
        let loader1 = LocalModelLoader(coordinator: coordinator, availableMemory: sharedMemory)
        let loader2 = LocalModelLoader(coordinator: coordinator, availableMemory: sharedMemory)

        loader1.load(a, into: engine1)
        await waitForState(loader1, .loaded)
        XCTAssertEqual(engine1.loadedModel, a)

        // 第二个控制器要换另一个模型 b：先卸掉控制器 1 的 a 腾出内存，再加载 b
        loader2.load(b, into: engine2)
        await waitForState(loader2, .loaded)
        await drain(queue)
        XCTAssertFalse(engine1.isLocalModelLoaded)
        XCTAssertEqual(loader1.state, .idle)
        XCTAssertEqual(engine2.loadedModel, b)

        // 在任意控制器上收到低内存警告，进程里所有控制器的本地模型都卸掉，且正在持有模型的控制器进入 .unloadedForMemory
        lowMemory = true
        loader1.didReceiveMemoryWarning(engine: engine1)
        await drain(queue)
        XCTAssertFalse(engine1.isLocalModelLoaded)
        XCTAssertFalse(engine2.isLocalModelLoaded)
        XCTAssertEqual(loader1.state, .idle)
        XCTAssertEqual(loader2.state, .unloadedForMemory)
    }

    @MainActor
    private final class ColdStartChoiceModel: ChoiceModel {
        var knownAvailability: Bool?
        var resolvedAvailability = true
        var prewarmCount = 0
        private var pendingResult: Bool?
        private var continuation: CheckedContinuation<Bool, Never>?

        var isAvailable: Bool {
            XCTFail("冷启动未知可用性时不应在主线程同步读取 isAvailable")
            return resolvedAvailability
        }

        func refreshAvailability() async -> Bool {
            let value: Bool
            if let pending = pendingResult {
                pendingResult = nil
                value = pending
            } else {
                value = await withCheckedContinuation { cont in
                    continuation = cont
                }
            }
            knownAvailability = value
            return value
        }

        func resolve(_ available: Bool) {
            resolvedAvailability = available
            if let cont = continuation {
                continuation = nil
                cont.resume(returning: available)
            } else {
                pendingResult = available
            }
        }

        func prewarm() {
            prewarmCount += 1
        }

        func choose(_ request: IMEChoiceRequest) async throws -> String? {
            request.candidates.first
        }
    }

    func testColdStartAppleModeProbesAvailabilityWithoutBlockingMainThread() async {
        let model = ColdStartChoiceModel()
        let ai = AIController(chooser: AppleModelChooser(model: model))
        let engine = RecordingEngine()
        var settings = IMESettings()
        settings.aiMode = .apple

        ai.attach(engine)
        ai.apply(settings)
        // 后台探测完成前：主线程零阻塞返回，状态显示准备中，不提前触发 isAvailable
        XCTAssertEqual(ai.statusText, "AI 选词准备中…")
        XCTAssertNil(engine.onChoiceRequest)

        let ready = expectation(description: "异步可用性探测完成")
        ai.onStatusChange = { status in
            if status == "AI 选词 · Apple 端侧模型" { ready.fulfill() }
        }
        await Task.yield()
        model.resolve(true)
        await fulfillment(of: [ready], timeout: 2)
        XCTAssertNotNil(engine.onChoiceRequest)
        XCTAssertEqual(model.prewarmCount, 1)
    }

    func testPendingCompositionStoreSkipsHostXPCWhenNoSnapshotExists() {
        let missingURL = FileManager.default.temporaryDirectory
            .appendingPathComponent("nonexistent-\(UUID().uuidString).json")
        let store = PendingCompositionStore(fileURL: missingURL)
        XCTAssertFalse(store.mayHaveEntries)

        let docID = UUID()
        store.save("{\"buf\":\"ni\"}", for: docID)
        XCTAssertTrue(store.mayHaveEntries)

        store.remove(for: docID)
        try? FileManager.default.removeItem(at: missingURL)
        XCTAssertFalse(store.mayHaveEntries)
    }

    // MARK: - 后台释放、冷启动延后加载与内存余量保护

    func testHidingAllKeyboardsTrimsContextImmediatelyButKeepsModel() async throws {
        let queue = DispatchQueue(label: "test.local-model.trim")
        var trimCount = 0
        var releaseCount = 0
        let coordinator = LocalModelCoordinator(
            queue: queue,
            trimContext: { trimCount += 1 },
            releaseCaches: { releaseCount += 1 }
        )
        let loader = LocalModelLoader(coordinator: coordinator, availableMemory: { .max })
        let engine = RecordingEngine()
        let url = try makeModelFile()
        let a = ObjectIdentifier(engine)
        let b = ObjectIdentifier(loader)

        coordinator.controllerWillAppear(a)
        loader.load(url, into: engine)
        await waitForState(loader, .loaded)

        // 还有别的控制器可见（如系统搜索层叠在上面）：不释放
        coordinator.controllerWillAppear(b)
        coordinator.controllerDidDisappear(a)
        await drain(queue)
        XCTAssertEqual(trimCount, 0)

        // 全部收起：立刻（不等定时器）在模型队列上只释放推理上下文，模型和加载状态都保留
        coordinator.controllerDidDisappear(b)
        await drain(queue)
        XCTAssertEqual(trimCount, 1)
        XCTAssertEqual(releaseCount, 0, "收起键盘不清空进程级模型缓存")
        XCTAssertTrue(engine.isLocalModelLoaded)
        XCTAssertEqual(loader.state, .loaded)
        XCTAssertFalse(engine.modelEvents.contains(.unload), "收起键盘不卸载模型本体")

        // 再次出现：模型仍在，load 直接复用，不重新加载
        coordinator.controllerWillAppear(a)
        let eventsBefore = engine.modelEvents.count
        loader.load(url, into: engine)
        await drain(queue)
        XCTAssertEqual(loader.state, .loaded)
        XCTAssertEqual(engine.modelEvents.count, eventsBefore, "模型本体常驻，不应重新加载")

        // 只有内存压力才整体卸载
        coordinator.evictAllForMemoryWarning()
        await drain(queue)
        XCTAssertFalse(engine.isLocalModelLoaded)
        XCTAssertEqual(loader.state, .unloadedForMemory)
        XCTAssertEqual(releaseCount, 1)
    }

    func testProbeAppleAvailabilityInLocalModeDoesNotBlockMainThread() async {
        let model = ColdStartChoiceModel()
        let ai = AIController(chooser: AppleModelChooser(model: model))
        var settings = IMESettings()
        settings.aiMode = .local
        ai.apply(settings)
        XCTAssertNil(ai.chooser.knownAvailability)

        let updated = expectation(description: "后台异步探测完成")
        ai.probeAppleAvailabilityIfNeeded {
            updated.fulfill()
        }
        await Task.yield()
        model.resolve(true)
        await fulfillment(of: [updated], timeout: 2)
        XCTAssertEqual(ai.chooser.knownAvailability, true)
    }

    func testMemoryWarningFlushesCachesEvenWhenEngineNotCreated() async throws {
        let queue = DispatchQueue(label: "test.local-model.mem-nil-engine")
        var releaseCount = 0
        var memory: UInt64 = .max
        let coordinator = LocalModelCoordinator(
            queue: queue,
            releaseCaches: { releaseCount += 1 },
            availableMemory: { memory }
        )
        let loader1 = LocalModelLoader(coordinator: coordinator, availableMemory: { memory })
        let loader2 = LocalModelLoader(coordinator: coordinator, availableMemory: { memory })
        let engine1 = RecordingEngine()
        let url = try makeModelFile()

        loader1.load(url, into: engine1)
        await waitForState(loader1, .loaded)
        XCTAssertTrue(engine1.isLocalModelLoaded)

        // 控制器 2 尚未 attach 任何 engine 时收到低内存警告，也必须清掉同进程模型并归还静态缓存
        memory = 10 * 1024 * 1024
        let ai2 = AIController(chooser: AppleModelChooser(model: FakeChoiceModel()), localLoader: loader2)
        ai2.didReceiveMemoryWarning()
        await drain(queue)
        XCTAssertFalse(engine1.isLocalModelLoaded)
        XCTAssertEqual(loader1.state, .unloadedForMemory)
        XCTAssertGreaterThanOrEqual(releaseCount, 1)
    }

    func testMemoryWarningWithAmpleHeadroomKeepsModelLoaded() async throws {
        let queue = DispatchQueue(label: "test.local-model.soft-warning")
        var trimCount = 0
        var releaseCount = 0
        let memory: UInt64 = 150 * 1024 * 1024
        let coordinator = LocalModelCoordinator(
            queue: queue,
            trimContext: { trimCount += 1 },
            releaseCaches: { releaseCount += 1 },
            availableMemory: { memory }
        )
        let loader = LocalModelLoader(coordinator: coordinator, availableMemory: { memory })
        let engine = RecordingEngine()
        let url = try makeModelFile()

        loader.load(url, into: engine)
        await waitForState(loader, .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)

        // 进程自身余量充裕（150 MiB）：只做软裁剪，不卸载本地模型
        loader.didReceiveMemoryWarning(engine: engine)
        await drain(queue)
        XCTAssertEqual(loader.state, .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)
        XCTAssertFalse(engine.modelEvents.contains(.unload))
        XCTAssertEqual(trimCount, 1)
        XCTAssertEqual(releaseCount, 1)
    }

    func testCoordinatorSystemPressureWarningIsSoftWhenHeadroomAmple() async throws {
        let queue = DispatchQueue(label: "test.local-model.pressure-levels")
        var trimCount = 0
        var releaseCount = 0
        var memory: UInt64 = 150 * 1024 * 1024
        let coordinator = LocalModelCoordinator(
            queue: queue,
            trimContext: { trimCount += 1 },
            releaseCaches: { releaseCount += 1 },
            availableMemory: { memory }
        )
        let loader = LocalModelLoader(coordinator: coordinator, availableMemory: { memory })
        let engine = RecordingEngine()
        let url = try makeModelFile()

        loader.load(url, into: engine)
        await waitForState(loader, .loaded)

        // 系统级 .warning 且键盘进程余量充足：仅软裁剪，不卸载
        coordinator.handleMemoryPressure(critical: false)
        await drain(queue)
        XCTAssertEqual(loader.state, .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)
        XCTAssertEqual(trimCount, 1)
        XCTAssertEqual(releaseCount, 1)

        // UIKit 无 AIController 路径的 memory warning 同样走软裁剪
        coordinator.handleUIKitMemoryWarning()
        await drain(queue)
        XCTAssertEqual(loader.state, .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)
        XCTAssertEqual(trimCount, 2)

        // 系统级 .critical 压力：即使余量高也必须硬卸载
        coordinator.handleMemoryPressure(critical: true)
        await drain(queue)
        XCTAssertEqual(loader.state, .unloadedForMemory)
        XCTAssertFalse(engine.isLocalModelLoaded)

        // 内存小的手机（上限约 77 MB）加载模型后平时就只剩 30 MB 左右：别的 App 引起的内存紧张不该把模型卸掉
        loader.keyboardWillAppear()
        loader.load(url, into: engine)
        await waitForState(loader, .loaded)
        memory = 30 * 1024 * 1024
        coordinator.handleMemoryPressure(critical: false)
        loader.didReceiveMemoryWarning(engine: engine)
        await drain(queue)
        XCTAssertEqual(loader.state, .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)
        XCTAssertEqual(trimCount, 4)

        // 键盘进程自身余量低于 keepModelHeadroomBytes：非 critical 压力也会硬卸载
        memory = LocalModelCoordinator.keepModelHeadroomBytes - 1
        coordinator.handleMemoryPressure(critical: false)
        await drain(queue)
        XCTAssertEqual(loader.state, .unloadedForMemory)
        XCTAssertFalse(engine.isLocalModelLoaded)
    }

    func testUnloadedForMemoryRecoversAfterCooldownWhenHeadroomReturns() async throws {
        let queue = DispatchQueue(label: "test.local-model.memory-retry")
        var clock: TimeInterval = 100
        var memory: UInt64 = 200 * 1024 * 1024
        let loader = LocalModelLoader(
            queue: queue,
            availableMemory: { memory },
            now: { clock }
        )
        let engine = RecordingEngine()
        let url = try makeModelFile()

        loader.load(url, into: engine)
        await waitForState(loader, .loaded)

        // 第 1 次硬卸载
        memory = 10 * 1024 * 1024
        loader.didReceiveMemoryWarning(engine: engine)
        await drain(queue)
        XCTAssertEqual(loader.state, .unloadedForMemory)
        XCTAssertFalse(engine.isLocalModelLoaded)

        // 冷却期未满（仅过去 3 秒）：不恢复
        clock = 103
        memory = 200 * 1024 * 1024
        loader.retryAfterMemoryUnload(url, into: engine)
        XCTAssertEqual(loader.state, .unloadedForMemory)
        XCTAssertFalse(engine.isLocalModelLoaded)

        // 冷却期满，但还差一点才够「平常的加载条件 + memoryRetryMarginBytes」：不恢复
        clock = 109
        memory = justEnoughMemory + LocalModelLoader.memoryRetryMarginBytes / 4 * 5 - 1
        loader.retryAfterMemoryUnload(url, into: engine)
        XCTAssertEqual(loader.state, .unloadedForMemory)
        XCTAssertFalse(engine.isLocalModelLoaded)

        // 冷却期满且余量恢复充裕：自动恢复（第 1 次）
        memory = 200 * 1024 * 1024
        loader.retryAfterMemoryUnload(url, into: engine)
        XCTAssertEqual(loader.state, .loading)
        await waitForState(loader, .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)

        // 第 2 次硬卸载 → 冷却后允许第 2 次恢复
        clock = 120
        memory = 10 * 1024 * 1024
        loader.didReceiveMemoryWarning(engine: engine)
        await drain(queue)
        XCTAssertEqual(loader.state, .unloadedForMemory)

        clock = 129
        memory = 200 * 1024 * 1024
        loader.retryAfterMemoryUnload(url, into: engine)
        await waitForState(loader, .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)

        // 第 3 次硬卸载 → 已达本次显示上限（2 次），不再重试
        clock = 140
        memory = 10 * 1024 * 1024
        loader.didReceiveMemoryWarning(engine: engine)
        await drain(queue)
        XCTAssertEqual(loader.state, .unloadedForMemory)

        clock = 150
        memory = 200 * 1024 * 1024
        loader.retryAfterMemoryUnload(url, into: engine)
        XCTAssertEqual(loader.state, .unloadedForMemory)
        XCTAssertFalse(engine.isLocalModelLoaded)

        // 下次键盘出现后重置计数，恢复正常加载
        loader.keyboardWillAppear()
        loader.load(url, into: engine)
        await waitForState(loader, .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)
    }

    func testAIControllerRestoresLocalModelAfterMemoryUnloadCooldown() async throws {
        let queue = DispatchQueue(label: "test.local-model.ai-memory-retry")
        var clock: TimeInterval = 50
        let limit: UInt64 = 200 * 1024 * 1024
        var memory = limit
        let loader = LocalModelLoader(
            queue: queue,
            memory: { ProcessMemory(used: limit - memory, available: memory) },
            now: { clock }
        )
        let url = try makeModelFile()
        let ai = AIController(
            chooser: AppleModelChooser(model: FakeChoiceModel()),
            localLoader: loader,
            localModelURL: { $0.localModelID == "picked" ? url : nil }
        )
        let engine = RecordingEngine()
        var settings = IMESettings()
        settings.aiMode = .local
        settings.localModelID = "picked"

        ai.attach(engine)
        ai.apply(settings)
        await poll(loader, until: .loaded)
        XCTAssertEqual(ai.statusText, "AI 选词 · 本地模型")

        // 真正低内存导致硬卸载：显示暂态提示，等待冷却后自动恢复
        memory = 10 * 1024 * 1024
        ai.didReceiveMemoryWarning()
        await drain(queue)
        XCTAssertEqual(loader.state, .unloadedForMemory)
        XCTAssertEqual(ai.statusText, "内存紧张，本地模型已暂停，稍后自动恢复")

        // 冷却期内打字不触发恢复
        clock = 54
        memory = 200 * 1024 * 1024
        ai.restoreLocalModelIfYielded()
        XCTAssertEqual(loader.state, .unloadedForMemory)

        // 冷却期满且内存恢复后，打字/语音上屏自动重载并恢复工具栏状态
        clock = 59
        ai.restoreLocalModelIfYielded()
        await poll(loader, until: .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)
        XCTAssertEqual(ai.statusText, "AI 选词 · 本地模型")
    }

    /// 内存上限低的手机：卸掉以后就算全退干净也不够再装一次，不能说「稍后自动恢复」；键盘再次出现时才会再试
    func testUnloadedModelIsNotPromisedBackWhenTheLimitIsTooLow() async throws {
        let queue = DispatchQueue(label: "test.local-model.low-limit")
        // 刚好装得下，但装不下恢复时另外要留的余量
        let limit = justEnoughMemory
        var memory = limit
        let loader = LocalModelLoader(queue: queue, memory: { ProcessMemory(used: limit - memory, available: memory) })
        let url = try makeModelFile()
        let ai = AIController(chooser: AppleModelChooser(model: FakeChoiceModel()), localLoader: loader,
                              localModelURL: { $0.localModelID == "picked" ? url : nil })
        let engine = RecordingEngine()
        var settings = IMESettings()
        settings.aiMode = .local
        settings.localModelID = "picked"
        ai.attach(engine)
        ai.apply(settings)
        await poll(loader, until: .loaded)

        memory = 10 * 1024 * 1024
        ai.didReceiveMemoryWarning()
        await drain(queue)
        XCTAssertEqual(loader.state, .unloadedForMemory)
        XCTAssertEqual(ai.statusText, "内存不足，本地模型已暂停")
        memory = limit
        XCTAssertFalse(loader.willRetryAfterMemoryUnload(url: url))
    }

    /// 语音刚说完，识别用的内存还没退干净：这一刻不够就先不加载，接着打字时够了再加载，不用等键盘重新出现
    func testLocalModelSkippedForLowMemoryLoadsOnALaterKey() async throws {
        let queue = DispatchQueue(label: "test.local-model.skip-then-load")
        var memory = justEnoughMemory - 1
        let loader = LocalModelLoader(queue: queue, availableMemory: { memory })
        let url = try makeModelFile()
        let ai = AIController(
            chooser: AppleModelChooser(model: FakeChoiceModel()),
            localLoader: loader,
            localModelURL: { $0.localModelID == "picked" ? url : nil }
        )
        let engine = RecordingEngine()
        var settings = IMESettings()
        settings.aiMode = .local
        settings.localModelID = "picked"

        ai.attach(engine)
        ai.apply(settings)
        XCTAssertEqual(loader.state, .skippedLowMemory)
        XCTAssertEqual(ai.statusText, "内存不足，本地模型没有加载")

        ai.restoreLocalModelIfYielded()
        XCTAssertEqual(loader.state, .skippedLowMemory, "还是不够：按键时不加载")

        memory = justEnoughMemory
        ai.restoreLocalModelIfYielded()
        await poll(loader, until: .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)
        XCTAssertEqual(ai.statusText, "AI 选词 · 本地模型")
    }

    func testDeferredColdLocalLoadPropagatesThroughAttachAndCancelsOnHide() async throws {
        let queue = DispatchQueue(label: "test.local-model.defer-cold")
        let loader = LocalModelLoader(queue: queue, availableMemory: { .max })
        let url = try makeModelFile()
        let ai = AIController(
            chooser: AppleModelChooser(model: FakeChoiceModel()),
            localLoader: loader,
            localModelURL: { _ in url },
            coldLocalLoadDelay: 0.08
        )
        let engine = RecordingEngine()
        var settings = IMESettings()
        settings.aiMode = .local
        settings.localModelID = "qwen2.5-0.5b-2026.12.26"

        // 模拟冷启动顺序：先 apply(deferColdLocalLoad: true)，再 attach(engine)
        ai.apply(settings, deferColdLocalLoad: true)
        ai.attach(engine)
        XCTAssertEqual(loader.state, .idle, "冷启动本地模型应等待键盘弹出动画完成后再加载")
        XCTAssertEqual(ai.statusText, "正在加载本地模型…")
        XCTAssertFalse(engine.isLocalModelLoaded)

        // 延迟窗口内键盘收起：取消冷加载，不抢占内存
        ai.keyboardWillHide()
        try await Task.sleep(for: .milliseconds(120))
        await drain(queue)
        XCTAssertEqual(loader.state, .idle)
        XCTAssertFalse(engine.isLocalModelLoaded)

        // 再次出现并保持可见：延后窗口结束后正常加载完成
        ai.apply(settings, deferColdLocalLoad: true)
        XCTAssertEqual(loader.state, .idle)
        await poll(loader, until: .loaded)
        XCTAssertEqual(loader.state, .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)
    }

    /// 带着模型打字时的总用量不超过上限的 80% 才加载。上限不同的手机、键盘刚启动和用过一阵，都按同一条规则
    func testModelLoadsOnlyWhereTypingStaysUnderTheWarningLine() {
        func hasRoom(_ fileName: String, limit: UInt64, used: UInt64) -> Bool {
            ProcessMemory(used: used << 20, available: (limit - used) << 20)
                .hasRoom(forModelUsing: LocalModelLoader.residentBytes(for: URL(fileURLWithPath: "/tmp/\(fileName)")))
        }
        let current = "qwen2.5-0.5b-instruct-ime-2026.12.26.gguf"
        let earlier = "qwen2.5-0.5b-instruct-ime-2026.12.23.gguf"
        let qwen3 = "Qwen3-0.6B-Q4_K_M.gguf"
        // iPhone 16 Pro Max 的上限是 177 MB
        for name in [current, earlier, "qwen2.5-0.5b-instruct-q4_k_m.gguf", qwen3] {
            XCTAssertTrue(hasRoom(name, limit: 177, used: 10), name)
            XCTAssertTrue(hasRoom(name, limit: 177, used: 60), name)
        }
        // 上限 77 MB：Qwen2.5 新旧文件都能用；说完一段话、键盘自己已经用了 29 MB，也能马上接着加载。Qwen3 放不下
        for name in [current, earlier] {
            XCTAssertTrue(hasRoom(name, limit: 77, used: 10), name)
            XCTAssertTrue(hasRoom(name, limit: 77, used: 29), name)
        }
        XCTAssertFalse(hasRoom(qwen3, limit: 77, used: 10))
        // 键盘自己现在用得比平时多，多的也算上
        XCTAssertFalse(hasRoom(current, limit: 77, used: 50))
        // 上限更低：加载了也会碰到系统的警告线，干脆不加载
        XCTAssertFalse(hasRoom(current, limit: 50, used: 10))
        // 模拟器没有上限
        XCTAssertTrue(ProcessMemory(used: 300 << 20, available: .max).hasRoom(forModelUsing: 78 << 20))
    }

    /// 带着模型打字时点麦克风（Apple 的识别）：留着它边说边整理，总用量也不超过上限的 80% 才留；放不下就先卸掉，整理时腾出的地方够再加载
    func testModelStaysWhileSpeakingOnlyUnderTheWarningLine() throws {
        func hasRoom(_ fileName: String, limit: UInt64, used: UInt64) throws -> Bool {
            let model = try XCTUnwrap(ModelCatalog.model(forFile: fileName))
            return ProcessMemory(used: used << 20, available: (limit - used) << 20)
                .hasRoom(forSpeakingWith: UInt64(model.voicePolishMiB(forFile: fileName)) << 20,
                         modelUsing: UInt64(model.residentMiB(forFile: fileName)) << 20)
        }
        let current = "qwen2.5-0.5b-instruct-ime-2026.12.26.gguf"
        let earlier = "qwen2.5-0.5b-instruct-ime-2026.12.23.gguf"
        let qwen3 = "Qwen3-0.6B-Q4_K_M.gguf"
        for (name, used) in [(current, UInt64(45)), (earlier, 53), ("qwen2.5-0.5b-instruct-q4_k_m.gguf", 53), (qwen3, 72)] {
            XCTAssertTrue(try hasRoom(name, limit: 177, used: used), name)
        }
        // 上限 77 MB：现在的文件留得住，1.5.0 下载的留不住
        XCTAssertTrue(try hasRoom(current, limit: 77, used: 45))
        XCTAssertFalse(try hasRoom(earlier, limit: 77, used: 53))
        // 键盘自己用得比平时多，多的也算上
        XCTAssertFalse(try hasRoom(current, limit: 77, used: 55))
        XCTAssertFalse(try hasRoom(current, limit: 66, used: 45))
    }

    func testResidentModelReusesAfterPeerControllerDeallocated() async throws {
        let queue = DispatchQueue(label: "test.local-model.dealloc-peer")
        let urlA = try makeModelFile()
        let urlB = try makeModelFile()
        var cachedURL: URL?
        var trimCount = 0
        let coordinator = LocalModelCoordinator(
            queue: queue,
            trimContext: { trimCount += 1 },
            releaseCaches: { cachedURL = nil },
            isModelCached: { query in
                guard let current = cachedURL else { return false }
                guard let query else { return true }
                return current.standardizedFileURL == query.standardizedFileURL
            }
        )
        // 模拟旧控制器加载模型后被销毁，但进程级 SHARED_LLM 仍驻留导致剩余内存仅 75MB（低于门槛）
        let lowAfterResident: () -> UInt64 = {
            cachedURL != nil ? 75 * 1024 * 1024 : 165 * 1024 * 1024
        }

        do {
            let id1 = ObjectIdentifier(NSObject())
            coordinator.controllerWillAppear(id1)
            let loader1 = LocalModelLoader(coordinator: coordinator, availableMemory: lowAfterResident)
            let engine1 = RecordingEngine()
            loader1.load(urlA, into: engine1)
            await waitForState(loader1, .loaded)
            cachedURL = urlA
            // iOS 连续发两次 viewWillDisappear + 随后 deinit，只应执行一次上下文裁剪
            coordinator.controllerDidDisappear(id1)
            coordinator.controllerDidDisappear(id1)
            await drain(queue)
            XCTAssertEqual(trimCount, 1, "同一控制器重复回调 disappear 只应裁剪一次推理上下文")
        }

        // 1. 同进程下次呼出同一模型：Rust SHARED_LLM 确实常驻，毫秒级复用且不误报内存不足
        let loader2 = LocalModelLoader(coordinator: coordinator, availableMemory: lowAfterResident)
        let engine2 = RecordingEngine()
        XCTAssertTrue(loader2.hasResidentModel(at: urlA, engine: engine2))
        XCTAssertFalse(loader2.hasResidentModel(at: urlB, engine: engine2), "别的模型未常驻，不能误标为 reuse=true")
        loader2.load(urlA, into: engine2)
        await waitForState(loader2, .loaded)
        XCTAssertTrue(engine2.isLocalModelLoaded)

        // 2. 旧控制器销毁后，用户在 App 中改为换用模型 B：先清空 SHARED_LLM 释放内存，再测内存并加载模型 B
        let loader3 = LocalModelLoader(coordinator: coordinator, availableMemory: lowAfterResident)
        let engine3 = RecordingEngine()
        engine2.unloadLocalModel() // 模拟控制器 2 也已销毁、只剩 SHARED_LLM
        loader3.load(urlB, into: engine3)
        await waitForState(loader3, .loaded)
        XCTAssertNil(cachedURL, "切换其他模型时应先清空旧的进程缓存")
        XCTAssertTrue(engine3.isLocalModelLoaded)

        // 3. 关闭本地模型（切到 .off / .apple）时，即便当前控制器尚未加载模型，也会一并清空残留的 SHARED_LLM
        cachedURL = urlB
        let loader4 = LocalModelLoader(coordinator: coordinator, availableMemory: lowAfterResident)
        let engine4 = RecordingEngine()
        loader4.unload(into: engine4)
        await drain(queue)
        XCTAssertNil(cachedURL, "关闭本地模型后不应残留进程级缓存")
    }

    func testPendingCompositionStoreDefersURLResolutionAndChecksExactMatchWithoutHostContext() {
        var urlEvaluated = 0
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("lazy-pending-\(UUID().uuidString).json")
        addTeardownBlock { try? FileManager.default.removeItem(at: url) }

        func resolveURL() -> URL? {
            urlEvaluated += 1
            return url
        }

        let store = PendingCompositionStore(fileURL: resolveURL())
        XCTAssertEqual(urlEvaluated, 0, "控制器 init 阶段不应提前解析容器目录 URL")

        let docA = UUID()
        let docB = UUID()
        store.save("{\"buf\":\"shunfeng\"}", for: docA)
        XCTAssertEqual(urlEvaluated, 1)
        XCTAssertTrue(store.hasExactEntry(for: docA))
        XCTAssertFalse(store.hasExactEntry(for: docB))
    }

    func testKeyboardTraceRotatesBoundedLogFile() throws {
        XCTAssertGreaterThanOrEqual(KeyboardTrace.sinceProcessSpawnMs, 0)
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("trace-\(UUID().uuidString)", isDirectory: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        let logURL = dir.appendingPathComponent("trace.log")
        let prevURL = dir.appendingPathComponent("trace.prev.log")

        let chunk = String(repeating: "a", count: 140) + "\n"
        KeyboardTrace.appendRecord(chunk, maxBytes: 300, to: logURL)
        KeyboardTrace.appendRecord(chunk, maxBytes: 300, to: logURL)
        XCTAssertFalse(FileManager.default.fileExists(atPath: prevURL.path))

        // 第 3 条（282 + 30 > 300 上限）：旧内容轮转到 trace.prev.log，新文件只保留最新一条
        let latest = String(repeating: "b", count: 29) + "\n"
        KeyboardTrace.appendRecord(latest, maxBytes: 300, to: logURL)
        XCTAssertTrue(FileManager.default.fileExists(atPath: prevURL.path))
        let current = try String(contentsOf: logURL, encoding: .utf8)
        let previous = try String(contentsOf: prevURL, encoding: .utf8)
        XCTAssertEqual(current, latest)
        XCTAssertEqual(previous.count, chunk.count * 2)
    }

    func testKeystrokeLatencyStatsPercentilesBoundedAndReset() {
        var stats = KeyboardTrace.KeystrokeLatencyStats()
        XCTAssertNil(stats.summary(), "空会话不应输出耗时摘要")

        stats.recordDecode(ms: .nan)
        stats.recordDecode(ms: .infinity)
        XCTAssertNil(stats.summary(), "非法浮点值应被忽略")

        for i in 1...100 {
            stats.recordDecode(ms: Double(i) / 10.0) // 0.1 ... 10.0 ms
        }
        stats.recordAIWait(ms: 20)
        stats.recordAIWait(ms: 50)
        stats.recordAIWait(ms: 120)
        XCTAssertEqual(
            stats.summary(),
            "keys=100 decode=p50:5.0/p95:9.5/max:10.0ms aiWait=n:3,p50:50/p95:120/max:120ms"
        )

        // 超过 512 上限时使用环形覆盖，保持内存有界且总按键数准确
        for _ in 0..<600 {
            stats.recordDecode(ms: 1.5)
        }
        XCTAssertEqual(stats.totalKeystrokes, 700)
        XCTAssertTrue(stats.summary()?.hasPrefix("keys=700 decode=p50:1.5/p95:1.5/max:1.5ms") == true)

        stats.reset()
        XCTAssertNil(stats.summary(), "reset 后应恢复为空")
    }

    func testInputControllerRecordsDecodeAndAIWaitLatencyAndFlushesOnce() {
        let engine = RecordingEngine()
        let controller = InputController(makeEngine: { engine })
        var tick = 0
        // 每次调用 now() 的预设时刻（秒）：
        // typeLetter("n"): start=1.0000, end=1.0012 (1.2ms)
        // typeLetter("i"): start=2.0000, end=2.0024 (2.4ms, aiPending=true -> aiRequestedAt=2.0024)
        // fireAsyncUpdate(): now=2.0444 (42ms AI wait)
        // backspace(): start=3.0000, end=3.0006 (0.6ms)
        let stamps: [TimeInterval] = [1.0000, 1.0012, 2.0000, 2.0024, 2.0444, 3.0000, 3.0006]
        controller.now = {
            defer { tick += 1 }
            return stamps[min(tick, stamps.count - 1)]
        }

        XCTAssertNil(controller.takeLatencySummary())

        engine.aiPending = false
        controller.typeLetter("n")
        // requestAIRefresh 只是触发重排，不是异步结果到达，不应误记 aiWait
        controller.requestAIRefresh()

        engine.aiPending = true
        controller.typeLetter("i")
        engine.fireAsyncUpdate()

        engine.aiPending = false
        controller.backspace()

        let summary = controller.takeLatencySummary()
        XCTAssertEqual(
            summary,
            "keys=3 decode=p50:1.2/p95:2.4/max:2.4ms aiWait=n:1,p50:42/p95:42/max:42ms"
        )
        // 隐私断言：摘要中绝不能出现任何拼音字母或候选词
        XCTAssertFalse(summary?.contains("ni") == true)
        XCTAssertFalse(summary?.contains("c0") == true)

        // 模拟 iOS 连续触发两次 viewWillDisappear：第二次应返回 nil，避免重复记录
        XCTAssertNil(controller.takeLatencySummary())
    }

    func testSpaceCommitReadinessAndDiagnosticsSnapshotRoundTrip() throws {
        var stats = KeyboardTrace.KeystrokeLatencyStats()
        stats.recordDecode(ms: 1.4)
        stats.recordDecode(ms: 3.2)
        stats.recordAIWait(ms: 48)
        stats.recordSpaceCommit(.applied)
        stats.recordSpaceCommit(.pending)
        stats.recordSpaceCommit(.applied)
        stats.recordSpaceCommit(.notRequested)

        XCTAssertEqual(
            stats.summary(),
            "keys=2 decode=p50:1.4/p95:3.2/max:3.2ms aiWait=n:1,p50:48/p95:48/max:48ms spaceAI=2/3(total=4,unreq=1,pend=1,held=0,miss=0)"
        )
        let fixedDate = Date(timeIntervalSince1970: 1_797_500_000)
        let snap = stats.makeSnapshot(
            lexiconKind: "完整词库（已下载）", aiRoute: "本地模型（通义千问 2.5）", memory: (52.6, 124.4), at: fixedDate
        )
        XCTAssertEqual(snap.memoryUsedMB, 53)
        XCTAssertEqual(snap.memoryAvailableMB, 124)
        // 模拟器没有内存上限
        XCTAssertNil(stats.makeSnapshot(lexiconKind: "", aiRoute: "", memory: (52.6, nil)).memoryAvailableMB)
        XCTAssertEqual(snap.spaceHitRatePercent, 67)
        XCTAssertEqual(snap.spaceCommits, 4)
        XCTAssertEqual(snap.spaceHitRefreshed, 2)
        XCTAssertEqual(snap.spaceAIPending, 1)
        XCTAssertEqual(snap.spaceAIHeld, 0)
        XCTAssertEqual(snap.spaceAINotApplied, 0)
        XCTAssertEqual(snap.spaceAINotRequested, 1)
        XCTAssertEqual(snap.totalKeystrokes, 2)
        XCTAssertEqual(snap.totalAIWaits, 1)

        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        let file = dir.appendingPathComponent("diagnostics.json")
        defer { try? FileManager.default.removeItem(at: dir) }

        DiagnosticsSnapshot.save(snap, to: file)
        let loaded = DiagnosticsSnapshot.load(from: file)
        XCTAssertEqual(loaded, snap)

        // 兼容旧版诊断快照 JSON（没有后来加的字段）：正常解码，缺的是 nil
        let legacyJSON = """
        {
          "updatedAt": "2026-12-17T00:00:00Z",
          "lexiconKind": "完整词库（已下载）",
          "aiRoute": "本地模型（通义千问 2.5）",
          "totalKeystrokes": 5,
          "decodeP50Ms": 1.0,
          "decodeP95Ms": 2.0,
          "totalAIWaits": 0,
          "spaceCommits": 2,
          "spaceHitRefreshed": 2
        }
        """
        try legacyJSON.data(using: .utf8)!.write(to: file)
        let legacy = DiagnosticsSnapshot.load(from: file)
        XCTAssertNotNil(legacy)
        XCTAssertNil(legacy?.spaceAINotRequested)
        XCTAssertNil(legacy?.spaceAIPending)
        XCTAssertNil(legacy?.memoryUsedMB)
        XCTAssertEqual(legacy?.spaceCommits, 2)

        DiagnosticsSnapshot.clear(at: file)
        XCTAssertNil(DiagnosticsSnapshot.load(from: file))
    }

    func testAIControllerYieldForTemporaryTaskSynchronouslyUnloadsAndImmediatelyRestoresWithoutCooldown() async throws {
        let queue = DispatchQueue(label: "test.local-model.yield-task")
        var clock: TimeInterval = 200
        // 剩余 80 MiB：高于 keepModelHeadroomBytes，但不够和 SenseVoice 一起用
        var memory: UInt64 = 80 * 1024 * 1024
        var cacheReleasedCount = 0
        let coordinator = LocalModelCoordinator(
            queue: queue,
            releaseCaches: {
                cacheReleasedCount += 1
                memory = 140 * 1024 * 1024
            },
            isModelCached: { _ in true },
            availableMemory: { memory }
        )
        let loader = LocalModelLoader(
            coordinator: coordinator,
            queue: queue,
            availableMemory: { memory },
            now: { clock }
        )
        let url = try makeModelFile()
        let ai = AIController(
            chooser: AppleModelChooser(model: FakeChoiceModel()),
            localLoader: loader,
            localModelURL: { $0.localModelID == "picked" ? url : nil }
        )
        let engine = RecordingEngine()
        var settings = IMESettings()
        settings.aiMode = .local
        settings.localModelID = "picked"

        memory = 140 * 1024 * 1024
        ai.attach(engine)
        ai.apply(settings)
        await poll(loader, until: .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)

        // 进入本地 SenseVoice 语音识别前让出模型：即使当前剩余 80 MiB、不算紧张，也必须**同步**卸载并释放缓存
        cacheReleasedCount = 0
        memory = 80 * 1024 * 1024
        ai.yieldForTemporaryTask()
        // 不需要 await drain(queue) —— 返回当下就已完成同步卸载与缓存释放
        XCTAssertFalse(engine.isLocalModelLoaded)
        XCTAssertEqual(cacheReleasedCount, 1)
        XCTAssertEqual(memory, 140 * 1024 * 1024)
        XCTAssertEqual(loader.state, .idle, "主动让出应回到 .idle，不能误标为 .unloadedForMemory")
        XCTAssertEqual(ai.statusText, "本地模型未加载")

        // 语音仅过 2 秒结束（远小于 8 秒内存冷却期）：restoreLocalModelIfYielded 应立即无延迟恢复
        clock = 202
        ai.restoreLocalModelIfYielded()
        await poll(loader, until: .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)
        XCTAssertEqual(ai.statusText, "AI 选词 · 本地模型")
    }

    /// 模型还在加载就开始说话：要等它装完、卸掉，再去加载语音模型。以前这时引擎说自己没有模型，就漏掉了，两份模型叠在一起
    func testYieldingWhileTheModelIsStillLoadingUnloadsItFirst() async throws {
        for usesCoordinator in [true, false] {
            let queue = DispatchQueue(label: "test.local-model.yield-loading")
            let coordinator = usesCoordinator
                ? LocalModelCoordinator(queue: queue, isModelCached: { _ in false }, availableMemory: { .max }) : nil
            let loader = LocalModelLoader(coordinator: coordinator, queue: queue, availableMemory: { 200 * 1024 * 1024 })
            let url = try makeModelFile()
            let engine = RecordingEngine()
            // 队列堵着，加载排在后面
            let gate = DispatchSemaphore(value: 0)
            queue.async { gate.wait() }
            loader.load(url, into: engine)
            XCTAssertEqual(loader.state, .loading)
            DispatchQueue.global().asyncAfter(deadline: .now() + 0.1) { gate.signal() }
            loader.yieldForTemporaryTask(engine: engine)
            XCTAssertEqual(engine.modelEvents, [.load(url), .unload], "协调器 \(usesCoordinator)")
            XCTAssertFalse(engine.isLocalModelLoaded)
            XCTAssertEqual(loader.state, .idle)
            // 晚到的加载结果不能把状态改回「已加载」
            await drain(queue)
            await Task.yield()
            try await Task.sleep(for: .milliseconds(30))
            XCTAssertEqual(loader.state, .idle)

            loader.load(url, into: engine)
            await poll(loader, until: .loaded)
            XCTAssertTrue(engine.isLocalModelLoaded, "说完以后照样装回来")
        }
    }

    func testAppleUnavailableFallsBackToDownloadedLocalModelEvenWhenLocalModelIDIsNil() async throws {
        let model = FakeChoiceModel()
        model.isAvailable = false
        let loader = LocalModelLoader(availableMemory: { 200 * 1024 * 1024 })
        let fallbackURL = try makeModelFile()
        let ai = AIController(
            chooser: AppleModelChooser(model: model),
            localLoader: loader,
            localModelURL: { _ in nil },
            fallbackLocalModelURL: { fallbackURL },
            coldLocalLoadDelay: 0
        )
        let engine = RecordingEngine()
        var settings = IMESettings()
        settings.aiMode = .apple
        settings.localModelID = nil

        ai.attach(engine)
        ai.apply(settings)
        await poll(loader, until: .loaded)
        XCTAssertTrue(engine.isLocalModelLoaded)
        XCTAssertEqual(engine.loadedModel, fallbackURL)
        XCTAssertEqual(ai.statusText, "AI 选词 · 本地模型（Apple 端侧模型不可用）")
    }
}
