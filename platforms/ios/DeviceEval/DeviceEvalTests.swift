import Darwin
import FoundationModels
import XCTest

/// 真机评测（也能在模拟器上跑，Apple 端侧模型那几项在 Mac 上会跳过）。
///
/// 这个测试包挂在宿主 App 里运行，所以能读 App Group 里下载好的模型，词库取自 App 包里的键盘扩展。
/// 跑法（手机连上、解锁）：
///
///     xcodebuild -project AIPinyin.xcodeproj -scheme AIPinyinDeviceEval \
///       -destination 'platform=iOS,id=<UDID>' -allowProvisioningUpdates test
///
/// 模型从哪来（App Group 里已经有的直接用）：
/// - 真机：先用 devicectl 把 GGUF 拷进 App 容器的 Library/Caches/ImportedModels/（见 README），
///   评测开始时核对大小和 SHA-256，再挪进 App Group 的模型目录（键盘也就能用了）；
/// - 也可以设 DEVICE_EVAL_DOWNLOAD=1，从 ModelCatalog 的地址下载（每个 330–400 MB）；
/// - 模拟器：DEVICE_EVAL_MODEL=<路径[:路径…]> 直接把 Mac 上的 GGUF 拷进 App Group。
///
/// 可选的环境变量（交给 xcodebuild 时加 TEST_RUNNER_ 前缀）：
/// - DEVICE_EVAL_DOWNLOAD=1、DEVICE_EVAL_MODEL=…：见上
/// - DEVICE_EVAL_ROUNDS=<n>：会话模拟的轮数（默认 3）
/// - DEVICE_EVAL_POLICIES=<逗号分隔>：testD 量哪几种 chooser_memory（默认 blocked,contested,always,taught；
///   Apple 模型每次要 0.4 秒多，四种一起跑接近一个测试的 60 分钟上限，可以分几次跑）
/// - DEVICE_EVAL_SESSION_MODEL=<ModelCatalog 的 id>：本地模型会话模拟用哪个模型（默认 Qwen2.5）
///
/// 结果打印在测试日志里，同时写进 App 容器的 Library/Caches/DeviceEval/*.json（作为测试附件也会保留）。
/// testF、testG 是评测本身的自检（用假模型或拼出来的结果），不需要下载模型，模拟器上也能跑。
@MainActor
final class DeviceEvalTests: XCTestCase {
    static let caseFiles = [
        "context_cases", "alternating_cases", "alternating_cases_b", "english_cases",
        "long_context_cases", "long_context_mixed_cases",
    ]

    private var environment: [String: String] { ProcessInfo.processInfo.environment }
    private var rounds: Int { Int(environment["DEVICE_EVAL_ROUNDS"] ?? "") ?? 3 }

    override func setUp() async throws {
        executionTimeAllowance = 60 * 60
    }

    // MARK: - 准备

    private func lexiconURL() throws -> URL {
        if let plugins = Bundle.main.builtInPlugInsURL {
            let url = plugins.appendingPathComponent("AIPinyinKeyboard.appex/merged_lexicon.bin")
            if FileManager.default.fileExists(atPath: url.path) { return url }
        }
        throw XCTSkip("宿主 App 里找不到键盘扩展的词库（先跑 scripts/build-rust.sh）")
    }

    /// 个人词库只放在内存里，评测之间互不影响
    private func makeEngine() throws -> RustEngine {
        try RustEngine(lexiconURL: lexiconURL(), userDictionaryURL: nil)
    }

    private func caseSets() -> [(name: String, cases: [EvalCase])] {
        Self.caseFiles.compactMap { name in (try? EvalCases.load(name)).map { (name, $0) } }
    }

    private func appleAvailability() -> String {
        String(describing: SystemLanguageModel.default.availability)
    }

    /// 把模型放进 App Group：先收下 devicectl 拷进来的文件，模拟器从 Mac 上拷，真机按需下载。完成后返回已就位的目录模型
    private func prepareModels() async throws -> [LocalModel] {
        let files = FileManager.default
        let imported = files.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("ImportedModels", isDirectory: true)
        for model in ModelCatalog.all where !model.isUpToDate {
            let source = imported.appendingPathComponent(model.fileName)
            guard files.fileExists(atPath: source.path), let destination = model.installURL else { continue }
            let size = (try? source.resourceValues(forKeys: [.fileSizeKey]).fileSize).map(Int64.init) ?? -1
            let start = CFAbsoluteTimeGetCurrent()
            let hash = sha256Hex(of: source)
            print(String(format: "导入 %@：%lld 字节，SHA-256 用时 %.1f 秒", model.id, size, CFAbsoluteTimeGetCurrent() - start))
            guard size == model.bytes, hash == model.sha256 else {
                XCTFail("\(model.id) 拷进来的文件不对：\(size) 字节，SHA-256 \(hash ?? "读不了")")
                continue
            }
            try files.createDirectory(at: destination.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? files.removeItem(at: destination)
            try files.moveItem(at: source, to: destination)
        }
        for path in (environment["DEVICE_EVAL_MODEL"] ?? "").split(separator: ":").map(String.init) where !path.isEmpty {
            let source = URL(fileURLWithPath: path)
            guard let model = ModelCatalog.all.first(where: { $0.fileName == source.lastPathComponent }),
                  !model.isUpToDate, let destination = model.installURL else { continue }
            try files.createDirectory(at: destination.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? files.removeItem(at: destination)
            try files.copyItem(at: source, to: destination)
        }
        if environment["DEVICE_EVAL_DOWNLOAD"] == "1" {
            for model in ModelCatalog.all where !model.isUpToDate {
                guard let destination = model.installURL else { continue }
                print("下载 \(model.title)（\(model.bytes) 字节）…")
                let start = CFAbsoluteTimeGetCurrent()
                let (temporary, response) = try await URLSession.shared.download(from: model.downloadURL)
                let size = (try? temporary.resourceValues(forKeys: [.fileSizeKey]).fileSize).map(Int64.init) ?? -1
                guard (response as? HTTPURLResponse)?.statusCode == 200, size == model.bytes else {
                    XCTFail("\(model.id) 下载结果不对：HTTP \(String(describing: (response as? HTTPURLResponse)?.statusCode))，\(size) 字节")
                    continue
                }
                try files.createDirectory(at: destination.deletingLastPathComponent(), withIntermediateDirectories: true)
                let part = destination.appendingPathExtension("part")
                try? files.removeItem(at: part)
                try files.moveItem(at: temporary, to: part)
                try? files.removeItem(at: destination)
                try files.moveItem(at: part, to: destination)
                print(String(format: "  完成，用时 %.0f 秒", (CFAbsoluteTimeGetCurrent() - start)))
            }
        }
        return ModelCatalog.all.filter(\.isDownloaded)
    }

    /// 按 AIController 的方式接上本地模型，等它加载完
    private func attachLocalModel(_ model: LocalModel, to engine: RustEngine) async throws -> (AIController, Double) {
        let ai = AIController(chooser: AppleModelChooser(model: AppleChoiceModel()), localLoader: LocalModelLoader())
        ai.attach(engine)
        var settings = IMESettings()
        settings.aiMode = .local
        settings.localModelID = model.id
        let start = CFAbsoluteTimeGetCurrent()
        ai.apply(settings)
        let deadline = start + 120
        while ai.localLoader.state == .loading, CFAbsoluteTimeGetCurrent() < deadline {
            try await Task.sleep(for: .milliseconds(10))
        }
        let loadMs = elapsedMs(since: start)
        guard ai.localLoader.state == .loaded, engine.isLocalModelLoaded else {
            throw XCTSkip("\(model.id) 没有加载：\(ai.localLoader.state)，\(ai.statusText)")
        }
        return (ai, loadMs)
    }

    /// 按 AIController 的方式把选词模型（Apple 端侧模型，或自检用的假模型）接成宿主选词器，
    /// 并在两头数选词往来（ChoiceTally）
    private func attachChooser(_ model: ChoiceModel, debounce: TimeInterval,
                               to engine: RustEngine) -> (AIController, ChoiceTally) {
        let chooser = AppleModelChooser(model: model, debounce: debounce)
        let ai = AIController(chooser: chooser, localLoader: LocalModelLoader(memory: { ProcessMemory(used: 0, available: 0) }))
        ai.attach(engine)
        var settings = IMESettings()
        settings.aiMode = .apple
        ai.apply(settings)
        return (ai, ChoiceTally(engine: engine, chooser: chooser))
    }

    /// 按 AIController 的方式接上 Apple 端侧模型，预热好
    private func attachAppleModel(to engine: RustEngine) async throws -> (AIController, ChoiceTally) {
        let model = AppleChoiceModel()
        guard model.isAvailable else {
            throw XCTSkip("Apple 端侧模型不可用：\(appleAvailability())")
        }
        let attached = attachChooser(model, debounce: AppleModelChooser.keyboardDebounce, to: engine)
        // 预热：键盘出现时就开始，第一次真正用到通常在一两秒之后
        try await Task.sleep(for: .seconds(2))
        return attached
    }

    private func sessionSummaries(_ prefix: String, _ rounds: [[EvalOutcome]]) -> [EvalSummary] {
        rounds.enumerated().map { EvalSummary(name: "\(prefix) 第 \($0.offset + 1) 轮", outcomes: $0.element) }
    }

    private func skewSummaries(_ result: (habit: [EvalOutcome], rare: [EvalOutcome], back: [EvalOutcome])) -> [EvalSummary] {
        [EvalSummary(name: "习惯词连打 8 遍（第 2 遍起）", outcomes: result.habit),
         EvalSummary(name: "随后各自上文里的其余同音词", outcomes: result.rare),
         EvalSummary(name: "再回到习惯词", outcomes: result.back)]
    }

    /// 「教会的词」：44 组，每组同一个目标词、5 个中性上文（与 ffi_session --teach 5 相同）。
    /// 按每组第 1 次的结果分开统计（见 TeachResult）：第 1 次首选不对、点选了目标的组才算教过，
    /// 看换上文第 1 次还在不在首位、其余 4 次是不是全在首位（中途没再纠正）；第 1 次本来就对的组没教过，单列；
    /// 所有组其余各次的合计是旧口径，只作对照
    private func teach(_ engine: RustEngine) async throws -> [EvalSummary] {
        let cases = try EvalCases.load("habit_neutral_cases")
        let result = await EvalRunner(engine: engine, hasAI: true).runTeach(cases, groupSize: 5)
        return teachSummaries(result)
    }

    /// 反向检验：44 组，每组 3 次（与 ffi_session --teach 3 相同）。前 2 次和「教会的词」一样在中性上文里教一个词、
    /// 换上文再看一次；第 3 次换成同音的另一个词，上文明确指向它：教过之后还选不选得回来，记忆太强在这里会错
    private func reversal(_ engine: RustEngine) async throws -> [EvalSummary] {
        let cases = try EvalCases.load("habit_reversal_cases")
        let result = await EvalRunner(engine: engine, hasAI: true).runTeach(cases, groupSize: 3)
        return teachSummaries(result)
    }

    /// 只空格接受过的词（与 ffi_session --teach 5 跑 habit_space_cases 相同）：每组第 1 次是这个词自己明确的上文，
    /// 通常本来就是首选、按空格上屏；之后 4 次换成中性上文。要看的是「第 1 次本来就对、没改选过的组，其余各次」：
    /// 只被接受过、没被主动改选过的词，到了中性上文还在不在首位
    private func spaceAccepted(_ engine: RustEngine) async throws -> [EvalSummary] {
        let cases = try EvalCases.load("habit_space_cases")
        let result = await EvalRunner(engine: engine, hasAI: true).runTeach(cases, groupSize: 5)
        return teachSummaries(result, label: "只空格接受过的词")
    }

    /// 「教会的词」和反向检验的各项汇总。没有反向行时与以前相同；有反向行时名字前加「反向检验 · 」，
    /// 不报旧口径，另报反向行（按所在组的归类）。只有一条保持行时不报「其余全在首位」（就是「换上文第 1 次」）。
    /// 给了 `label` 时名字前加它，也不报旧口径
    private func teachSummaries(_ result: TeachResult, label: String? = nil) -> [EvalSummary] {
        let reversed = result.hasReversal
        let prefix = label.map { $0 + " · " } ?? (reversed ? "反向检验 · " : "")
        var summaries = [
            EvalSummary(name: label != nil ? prefix + "每组第 1 次（上文明确指向它）"
                            : reversed ? prefix + "每组第 1 次（教之前）" : "教会之前（每组第 1 次）", outcomes: result.first),
            EvalSummary(name: prefix + "第 1 次改选过的 \(result.taught.count) 组，换上文第 1 次仍在首位",
                        outcomes: result.taught.compactMap(\.first)),
        ]
        if result.keptRows > 1 {
            summaries.append(EvalSummary(
                name: prefix + "第 1 次改选过的组，其余 \(result.keptRows) 次全在首位（中途没再纠正，按组计）",
                groups: result.taught))
        }
        summaries.append(EvalSummary(name: prefix + "第 1 次本来就对、没改选过的 \(result.neverTaught.count) 组，其余各次",
                                     outcomes: result.neverTaught.flatMap { $0 }))
        if !result.unteachable.isEmpty {
            summaries.append(EvalSummary(name: prefix + "目标不在候选里的 \(result.unteachable.count) 组，其余各次",
                                         outcomes: result.unteachable.flatMap { $0 }))
        }
        guard reversed else {
            if label == nil {
                summaries.append(EvalSummary(name: "所有组的其余各次合计（旧口径）", outcomes: result.later))
            }
            return summaries
        }
        summaries.append(EvalSummary(name: prefix + "改选过的组，换成同音的另一个词、上文明确指向它",
                                     outcomes: result.taughtReversal))
        summaries.append(EvalSummary(name: prefix + "没改选过的组，换成同音的另一个词、上文明确指向它",
                                     outcomes: result.neverTaughtReversal))
        if !result.unteachableReversal.isEmpty {
            summaries.append(EvalSummary(name: prefix + "目标不在候选里的组，换成同音的另一个词、上文明确指向它",
                                         outcomes: result.unteachableReversal))
        }
        return summaries
    }

    /// 选词器没有真的答过（见 ChooserGuard）：某次运行一个答案也没拿到（比如 AIController 提前释放了，
    /// 选词请求没人接），或者某一组结果每一条都等到了引擎的宿主选词时限。这些数字只是规则和个人记忆的成绩，
    /// 不能拿来比较
    private func failIfAINeverAnswered(_ title: String, _ summaries: [EvalSummary],
                                       runs: [(name: String, counts: ChoiceTally.Counts)], timeout: TimeInterval) {
        for problem in ChooserGuard.problems(title, summaries: summaries, runs: runs, runnerTimeout: timeout) {
            XCTFail(problem)
        }
    }

    // MARK: - 评测

    /// 只有规则重排：基线，也量逐键耗时
    func testA_RulesOnly() async throws {
        let report = EvalReport(name: "rules")
        let runner = EvalRunner(engine: try makeEngine(), hasAI: false)
        var summaries: [EvalSummary] = []
        var outcomes: [String: [EvalOutcome]] = [:]
        for set in caseSets() {
            let result = await runner.runAll(set.cases)
            summaries.append(EvalSummary(name: set.name, outcomes: result))
            outcomes[set.name] = result
        }
        report.add("只有规则重排", summaries: summaries,
                   notes: ["进程内存 " + megabytes(RustEngine.memoryFootprint)], outcomes: outcomes)
        report.write(to: self)
    }

    /// 本地模型：每个已下载的目录模型各跑一遍（第一次见到每条用例，没有个人记忆）
    func testB_LocalModels() async throws {
        guard RustEngine.supportsLocalModel else { throw XCTSkip("这个构建不含本地模型") }
        let models = try await prepareModels()
        guard !models.isEmpty else {
            throw XCTSkip("App Group 里没有下载好的模型：先在 App 里下载，或设置 DEVICE_EVAL_DOWNLOAD=1 / DEVICE_EVAL_MODEL")
        }
        let report = EvalReport(name: "local-models")
        for model in models {
            let engine = try makeEngine()
            let before = RustEngine.memoryFootprint
            let (ai, loadMs) = try await attachLocalModel(model, to: engine)
            let afterLoad = RustEngine.memoryFootprint
            var peak = afterLoad
            let runner = EvalRunner(engine: engine, hasAI: true)
            var summaries: [EvalSummary] = []
            var outcomes: [String: [EvalOutcome]] = [:]
            for set in caseSets() {
                let result = await runner.runAll(set.cases)
                peak = max(peak, RustEngine.memoryFootprint)
                summaries.append(EvalSummary(name: set.name, outcomes: result))
                outcomes[set.name] = result
            }
            report.add("本地模型 \(model.id)", summaries: summaries, notes: [
                String(format: "加载 %.0f ms", loadMs),
                "进程内存：加载前 \(megabytes(before))，加载后 \(megabytes(afterLoad))，评测中最高 \(megabytes(peak))",
            ], outcomes: outcomes)
            var off = IMESettings()
            off.aiMode = .off
            ai.apply(off)
        }
        report.write(to: self)
    }

    /// Apple 端侧模型（经 AppleModelChooser，和键盘里一样带 120ms 防抖）
    func testC_AppleModel() async throws {
        let engine = try makeEngine()
        let report = EvalReport(name: "apple-model")
        report.note("availability", appleAvailability())
        let before = RustEngine.memoryFootprint
        let (ai, tally) = try await attachAppleModel(to: engine)
        let runner = EvalRunner(engine: engine, hasAI: true)
        var summaries: [EvalSummary] = []
        var outcomes: [String: [EvalOutcome]] = [:]
        for set in caseSets() {
            let result = await runner.runAll(set.cases)
            summaries.append(EvalSummary(name: set.name, outcomes: result))
            outcomes[set.name] = result
        }
        let counts = tally.counts
        report.add("Apple 端侧模型", summaries: summaries, notes: [
            "进程内存：接模型前 \(megabytes(before))，评测后 \(megabytes(RustEngine.memoryFootprint))",
            "状态：\(ai.statusText)",
            counts.line,
        ], outcomes: outcomes)
        failIfAINeverAnswered("Apple 端侧模型", summaries, runs: [("全部用例", counts)], timeout: runner.aiTimeout)
        report.write(to: self)
    }

    /// Apple 端侧模型给不出分数，个人记忆首选遇到它时怎么办（chooser_memory 四种取值）。
    /// 会话模拟：先在 alternating_cases 上连续输入几轮，再换一批上文（alternating_cases_b），最后做习惯词压力测试、
    /// 教会的词测试、反向检验和只空格接受过的词（各用一个新引擎）。DEVICE_EVAL_POLICIES 可以只量其中几种。
    /// 每个引擎的 AIController 都要留到这种取值测完：引擎的回调只弱引用它，提前释放了，选词请求就没人接，
    /// 四种取值量出来都只是规则和个人记忆的成绩。每个引擎各数一份选词往来，一个答案也没拿到就判失败
    func testD_AppleMemoryPolicies() async throws {
        let a = try EvalCases.load("alternating_cases")
        let b = try EvalCases.load("alternating_cases_b")
        let report = EvalReport(name: "apple-memory-policies")
        report.note("availability", appleAvailability())
        let policies = (environment["DEVICE_EVAL_POLICIES"] ?? "blocked,contested,always,taught")
            .split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        for policy in policies {
            let engine = try makeEngine()
            XCTAssertTrue(engine.configure(#"{"chooser_memory":"\#(policy)"}"#), "引擎不接受 chooser_memory=\(policy)")
            let (ai, tally) = try await attachAppleModel(to: engine)
            let runner = EvalRunner(engine: engine, hasAI: true)
            let roundsA = await runner.runSession(a, rounds: rounds)
            let roundsB = await runner.runSession(b, rounds: 2)
            let skewEngine = try makeEngine()
            XCTAssertTrue(skewEngine.configure(#"{"chooser_memory":"\#(policy)"}"#))
            let (skewAI, skewTally) = try await attachAppleModel(to: skewEngine)
            let skew = await EvalRunner(engine: skewEngine, hasAI: true).runSkewed(a, repeats: 8)
            let teachEngine = try makeEngine()
            XCTAssertTrue(teachEngine.configure(#"{"chooser_memory":"\#(policy)"}"#))
            let (teachAI, teachTally) = try await attachAppleModel(to: teachEngine)
            let taught = try await teach(teachEngine)
            let reversalEngine = try makeEngine()
            XCTAssertTrue(reversalEngine.configure(#"{"chooser_memory":"\#(policy)"}"#))
            let (reversalAI, reversalTally) = try await attachAppleModel(to: reversalEngine)
            let reversed = try await reversal(reversalEngine)
            let spaceEngine = try makeEngine()
            XCTAssertTrue(spaceEngine.configure(#"{"chooser_memory":"\#(policy)"}"#))
            let (spaceAI, spaceTally) = try await attachAppleModel(to: spaceEngine)
            let accepted = try await spaceAccepted(spaceEngine)
            let summaries = sessionSummaries("同一批上文", roundsA) + sessionSummaries("换一批上文", roundsB)
                + skewSummaries(skew) + taught + reversed + accepted
            let runs = [(name: "会话模拟", counts: tally.counts), (name: "习惯词", counts: skewTally.counts),
                        (name: "教会的词", counts: teachTally.counts), (name: "反向检验", counts: reversalTally.counts),
                        (name: "只空格接受过的词", counts: spaceTally.counts)]
            report.add("策略 \(policy)", summaries: summaries, notes: runs.map { "\($0.name)：\($0.counts.line)" })
            failIfAINeverAnswered("策略 \(policy)", summaries, runs: runs, timeout: runner.aiTimeout)
            // 和 testE 一样最后关掉：既让四个 AIController 活到这里，也把选词器从引擎上摘下来
            var off = IMESettings()
            off.aiMode = .off
            for controller in [ai, skewAI, teachAI, reversalAI, spaceAI] {
                controller.apply(off)
            }
        }
        report.write(to: self)
    }

    /// 本地模型的会话模拟（个人记忆作先验，默认策略）
    func testE_LocalModelSession() async throws {
        guard RustEngine.supportsLocalModel else { throw XCTSkip("这个构建不含本地模型") }
        let models = try await prepareModels()
        // DEVICE_EVAL_SESSION_MODEL 选模型（ModelCatalog 的 id），默认 Qwen2.5
        let wanted = ModelCatalog.find(environment["DEVICE_EVAL_SESSION_MODEL"]) ?? ModelCatalog.all[0]
        guard let model = models.first(where: { $0.id == wanted.id }) ?? models.first else {
            throw XCTSkip("App Group 里没有下载好的模型")
        }
        let a = try EvalCases.load("alternating_cases")
        let b = try EvalCases.load("alternating_cases_b")
        let report = EvalReport(name: "local-model-session")
        let engine = try makeEngine()
        let (ai, _) = try await attachLocalModel(model, to: engine)
        let runner = EvalRunner(engine: engine, hasAI: true)
        let roundsA = await runner.runSession(a, rounds: rounds)
        let roundsB = await runner.runSession(b, rounds: 2)
        let skewEngine = try makeEngine()
        let (skewAI, _) = try await attachLocalModel(model, to: skewEngine)
        let skew = await EvalRunner(engine: skewEngine, hasAI: true).runSkewed(a, repeats: 8)
        let teachEngine = try makeEngine()
        let (teachAI, _) = try await attachLocalModel(model, to: teachEngine)
        let taught = try await teach(teachEngine)
        // 进程内存在反向检验之前读，和以前一样是同时留着 3 个装着模型的引擎时的读数（README 里的数是这样量的）
        let memory = RustEngine.memoryFootprint
        let reversalEngine = try makeEngine()
        let (reversalAI, _) = try await attachLocalModel(model, to: reversalEngine)
        let reversed = try await reversal(reversalEngine)
        let spaceEngine = try makeEngine()
        let (spaceAI, _) = try await attachLocalModel(model, to: spaceEngine)
        let accepted = try await spaceAccepted(spaceEngine)
        report.add("本地模型 \(model.id)",
                   summaries: sessionSummaries("同一批上文", roundsA) + sessionSummaries("换一批上文", roundsB)
                       + skewSummaries(skew) + taught + reversed + accepted,
                   notes: ["进程内存 " + megabytes(memory) + "（反向检验之前，同时留着 3 个装着模型的引擎）"])
        report.write(to: self)
        var off = IMESettings()
        off.aiMode = .off
        for controller in [ai, skewAI, teachAI, reversalAI, spaceAI] {
            controller.apply(off)
        }
    }

    // MARK: - 自检

    /// 护栏自检（ChooserGuard，不需要 Apple 端侧模型）：选词器一个答案也没交回时要报出来，照常作答时不报。
    /// 现在的引擎在宿主选词时限（4 秒）一到就让 aiPending 转为假：选词器一直不交回时每条只等 4 秒，
    /// 只看「每一条都等满了评测的 6 秒」是认不出来的
    func testF_ChooserGuardCatchesASilentChooser() async throws {
        let cases = Array(try EvalCases.load("alternating_cases").prefix(2))
        var off = IMESettings()
        off.aiMode = .off

        // 1. 假模型立即作答：拿到了答案，护栏不报
        let engine = try makeEngine()
        let (ai, tally) = attachChooser(SelfTestChoiceModel(answers: true), debounce: 0, to: engine)
        let runner = EvalRunner(engine: engine, hasAI: true)
        let answered = await runner.runAll(cases)
        XCTAssertGreaterThan(tally.counts.answers, 0, tally.counts.line)
        XCTAssertEqual(ChooserGuard.problems("自检", summaries: [EvalSummary(name: "照常作答", outcomes: answered)],
                                             runs: [("照常作答的选词器", tally.counts)],
                                             runnerTimeout: runner.aiTimeout), [])
        ai.apply(off)

        // 2. 模型每次都答不出（交回 nil）：每条都不用等，等待时间看不出来，只有数答案看得出来
        let emptyEngine = try makeEngine()
        let (emptyAI, emptyTally) = attachChooser(SelfTestChoiceModel(answers: false), debounce: 0, to: emptyEngine)
        let empty = await EvalRunner(engine: emptyEngine, hasAI: true).runAll(cases)
        XCTAssertGreaterThan(emptyTally.counts.deliveries, 0, emptyTally.counts.line)
        XCTAssertEqual(emptyTally.counts.answers, 0, emptyTally.counts.line)
        let emptyProblems = ChooserGuard.problems("自检", summaries: [EvalSummary(name: "空答案的结果", outcomes: empty)],
                                                  runs: [("只交回空答案的选词器", emptyTally.counts)],
                                                  runnerTimeout: runner.aiTimeout)
        XCTAssertTrue(emptyProblems.contains { $0.hasPrefix("自检 · 只交回空答案的选词器：") }, "\(emptyProblems)")
        emptyAI.apply(off)

        // 3. 接好之后 AIController 提前释放（testD 以前出过的错）：请求没人接，一次也不交回
        let silentEngine = try makeEngine()
        weak var released: AIController?
        var silentTally: ChoiceTally?
        do {
            let (controller, tally) = attachChooser(SelfTestChoiceModel(answers: true), debounce: 0, to: silentEngine)
            released = controller
            silentTally = tally
        }
        XCTAssertNil(released, "AIController 应当已经释放了")
        let silentRunner = EvalRunner(engine: silentEngine, hasAI: true)
        let silent = await silentRunner.runAll(cases)
        let silentCounts = try XCTUnwrap(silentTally).counts
        XCTAssertGreaterThan(silentCounts.requests, 0, silentCounts.line)
        XCTAssertEqual(silentCounts.deliveries, 0, silentCounts.line)
        let silentProblems = ChooserGuard.problems("自检", summaries: [EvalSummary(name: "没人接的结果", outcomes: silent)],
                                                   runs: [("没人接的选词器", silentCounts)],
                                                   runnerTimeout: silentRunner.aiTimeout)
        XCTAssertTrue(silentProblems.contains { $0.hasPrefix("自检 · 没人接的选词器：") }, "\(silentProblems)")
        // 每条都等到了引擎的时限（链接的引擎较早时等满评测的 6 秒），两种都在门槛之上
        XCTAssertTrue(silentProblems.contains { $0.hasPrefix("自检 · 没人接的结果：") }, "\(silentProblems)")
        print("没人接时每条等了 \(silent.map { String(format: "%.0f ms", $0.waitMs) })")
        silentEngine.onChoiceRequest = nil

        // 4. 等待时间那一项的门槛是引擎的时限：每一条都等了 4 秒的一组要报；
        //    Apple 选词器自己 1.5 秒超时、交回 nil 的（加上 120ms 防抖）不报
        func waited(_ ms: Double) -> [EvalOutcome] {
            cases.map {
                EvalOutcome(pinyin: $0.pinyin, context: $0.context, target: $0.target, top: "", tag: "", correct: false,
                            targetIndex: nil, waitMs: ms, worstKeyMs: 0)
            }
        }
        let answeredCounts = ChoiceTally.Counts(requests: 2, deliveries: 2, answers: 1)
        let atDeadline = ChooserGuard.problems("自检", summaries: [EvalSummary(name: "等了 4 秒", outcomes: waited(4002))],
                                               runs: [("选词器", answeredCounts)], runnerTimeout: 6)
        XCTAssertEqual(atDeadline.count, 1, "\(atDeadline)")
        XCTAssertEqual(ChooserGuard.problems("自检", summaries: [EvalSummary(name: "Apple 超时", outcomes: waited(1625))],
                                             runs: [("选词器", answeredCounts)], runnerTimeout: 6), [])
        XCTAssertEqual(ChooserGuard.waitLimit(runnerTimeout: 2), 2, "评测自己的时限更短时以它为准")
    }

    /// TeachResult 的分组（不需要引擎）：反向行（目标和第 1 条不同）不算进任何保持的数，按所在组的归类另放
    func testG_TeachResultKeepsReversalRowsApart() {
        func outcome(_ target: String, _ index: Int?) -> EvalOutcome {
            EvalOutcome(pinyin: "shiyan", context: "", target: target, top: index == 0 ? target : "", tag: "",
                        correct: index == 0, targetIndex: index, waitMs: 0, worstKeyMs: 0)
        }
        var result = TeachResult()
        // 教过：第 1 次目标排第 3；换上文保持住了，但上文明确要「实验」时还是给了「誓言」
        result.add(first: outcome("誓言", 2), rest: [outcome("誓言", 0), outcome("实验", 1)])
        // 没教过：第 1 次本来就对
        result.add(first: outcome("誓言", 0), rest: [outcome("誓言", 0), outcome("实验", 0)])
        // 教不了
        result.add(first: outcome("誓言", nil), rest: [outcome("誓言", nil), outcome("实验", 0)])
        XCTAssertEqual(result.first.count, 3)
        XCTAssertEqual(result.taught.map { $0.map(\.target) }, [["誓言"]])
        XCTAssertEqual(result.neverTaught.map { $0.map(\.target) }, [["誓言"]])
        XCTAssertEqual(result.unteachable.map { $0.map(\.target) }, [["誓言"]])
        XCTAssertEqual(result.later.map(\.target), ["誓言", "誓言", "誓言"])
        XCTAssertEqual(result.taughtReversal.map(\.correct), [false])
        XCTAssertEqual(result.neverTaughtReversal.map(\.correct), [true])
        XCTAssertEqual(result.unteachableReversal.map(\.correct), [true])
        XCTAssertTrue(result.hasReversal)
        XCTAssertEqual(result.keptRows, 1)

        // 没有反向行（habit_neutral_cases）：其余各条全是保持行
        var neutral = TeachResult()
        neutral.add(first: outcome("誓言", 2), rest: Array(repeating: outcome("誓言", 0), count: 4))
        XCTAssertFalse(neutral.hasReversal)
        XCTAssertEqual(neutral.keptRows, 4)
        XCTAssertEqual(neutral.taught.first?.count, 4)
        XCTAssertEqual(neutral.later.count, 4)
    }

    // MARK: - 2026-12-22 真机补测（按键耗时 / SenseVoice 连说 10 次内存 / Apple vs 本地 Qwen2.5 未见过句子）

    private struct AuditRow {
        let id: String
        let ctx: String
        let target: String
        let input: String
    }

    private func auditStageDir() -> URL {
        FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("AuditStage", isDirectory: true)
    }

    private func loadAuditRows(file: String, isT9: Bool, limit: Int, strided: Bool) throws -> [AuditRow] {
        let url = auditStageDir().appendingPathComponent(file)
        guard FileManager.default.fileExists(atPath: url.path) else {
            throw XCTSkip("未找到真机暂存用例 \(url.path)")
        }
        let content = try String(contentsOf: url, encoding: .utf8)
        var all: [AuditRow] = []
        for (idx, rawLine) in content.split(separator: "\n", omittingEmptySubsequences: true).enumerated() {
            let cols = rawLine.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard cols.count >= 7 else { continue }
            if idx == 0 && (cols[0].lowercased() == "id" || cols[4].lowercased() == "target") { continue }
            let inp = isT9 ? cols[6] : cols[5]
            if inp.isEmpty { continue }
            all.append(AuditRow(id: cols[0], ctx: cols[3], target: cols[4], input: inp))
        }
        guard limit > 0, all.count > limit else { return all }
        if !strided { return Array(all.prefix(limit)) }
        var picked: [AuditRow] = []
        picked.reserveCapacity(limit)
        for i in 0..<limit {
            let idx = Int(Double(i) * Double(all.count) / Double(limit))
            picked.append(all[min(idx, all.count - 1)])
        }
        return picked
    }

    private func prepareStagedLexiconURL(withTrigram: Bool) throws -> URL {
        let realLex = try lexiconURL()
        let fm = FileManager.default
        let dir = withTrigram
            ? auditStageDir()
            : auditStageDir().appendingPathComponent("no_tri", isDirectory: true)
        try fm.createDirectory(at: dir, withIntermediateDirectories: true)
        let linkURL = dir.appendingPathComponent("merged_lexicon.bin")
        try? fm.removeItem(at: linkURL)
        try fm.createSymbolicLink(at: linkURL, withDestinationURL: realLex)
        return linkURL
    }

    private static func currentFootprintAndPeakMB() -> (curMB: Double, peakMB: Double) {
        var info = task_vm_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size)
        let kr = withUnsafeMutablePointer(to: &info) { ptr in
            ptr.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count)
            }
        }
        guard kr == KERN_SUCCESS else { return (0, 0) }
        let mb = 1024.0 * 1024.0
        return (Double(info.phys_footprint) / mb, Double(info.ledger_phys_footprint_peak) / mb)
    }

    private static func writeAuditJSON(_ payload: [String: Any], fileName: String) throws {
        let dir = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("DeviceEval", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let outURL = dir.appendingPathComponent(fileName)
        let data = try JSONSerialization.data(withJSONObject: payload, options: [.prettyPrinted, .sortedKeys])
        try data.write(to: outURL, options: .atomic)
        print("WROTE_AUDIT_JSON: \(outURL.path)")
    }

    /// 真机补测 1：A18 Pro 真实按键延迟（有/无三元语言模型，全键 + 九宫格）+ SenseVoice 连续 10 次推理内存与耗时曲线
    func testH_AuditLatencyAndSenseVoice() async throws {
        var root: [String: Any] = [
            "device": ProcessInfo.processInfo.operatingSystemVersionString,
            "physicalMemoryBytes": ProcessInfo.processInfo.physicalMemory,
            "processors": ProcessInfo.processInfo.activeProcessorCount,
            "appleAvailability": appleAvailability(),
            "appGroupLexiconFiles": (try? FileManager.default.contentsOfDirectory(atPath: AppGroup.lexiconDirectory?.path ?? "")) ?? [],
            "appGroupModelFiles": (try? FileManager.default.contentsOfDirectory(atPath: AppGroup.modelsDirectory?.path ?? "")) ?? [],
            "appGroupSharedFiles": (try? FileManager.default.contentsOfDirectory(atPath: AppGroup.sharedDirectory?.path ?? "")) ?? [],
        ]

        // 1) 按键延迟（200 句 blind_q 全键 + 200 句 blind_t 九宫格 + 200 句 user_noctx 九宫格）
        let suites: [(name: String, file: String, isT9: Bool)] = [
            ("blind_q_qwerty", "blind_q.tsv", false),
            ("blind_t_t9", "blind_t.tsv", true),
            ("user_noctx_t9", "user_noctx.tsv", true),
        ]
        var latencyResults: [[String: Any]] = []
        for withTri in [false, true] {
            let lexURL = try prepareStagedLexiconURL(withTrigram: withTri)
            let beforeFP = Self.currentFootprintAndPeakMB().curMB
            let engine = try RustEngine(lexiconURL: lexURL, userDictionaryURL: nil)
            let afterFP = Self.currentFootprintAndPeakMB().curMB
            for s in suites {
                let rows = try loadAuditRows(file: s.file, isT9: s.isT9, limit: 200, strided: true)
                XCTAssertTrue(engine.configure(#"{"t9_mode":\#(s.isT9),"emoji":false}"#))
                var allKeyMs: [Double] = []
                var lastKeyMs: [Double] = []
                var top1 = 0
                var visTop5 = 0
                for row in rows {
                    engine.reset()
                    engine.setContext(row.ctx)
                    let chars = Array(row.input)
                    var lastMs = 0.0
                    for ch in chars {
                        let t0 = CFAbsoluteTimeGetCurrent()
                        _ = engine.handle(.character(ch))
                        let dt = (CFAbsoluteTimeGetCurrent() - t0) * 1000.0
                        allKeyMs.append(dt)
                        lastMs = dt
                    }
                    lastKeyMs.append(lastMs)
                    let view = engine.currentView()
                    let target = EvalRunner.strip(row.target)
                    let vis5 = view.visibleCandidates.prefix(5).map { EvalRunner.strip($0.text) }
                    if vis5.first == target { top1 += 1 }
                    if vis5.contains(target) { visTop5 += 1 }
                }
                allKeyMs.sort()
                lastKeyMs.sort()
                let entry: [String: Any] = [
                    "trigram": withTri,
                    "suite": s.name,
                    "n": rows.count,
                    "totalKeys": allKeyMs.count,
                    "frame1Top1": top1,
                    "frame1VisTop5": visTop5,
                    "allKeyP50ms": EvalSummary.percentile(allKeyMs, 0.50),
                    "allKeyP95ms": EvalSummary.percentile(allKeyMs, 0.95),
                    "allKeyP99ms": EvalSummary.percentile(allKeyMs, 0.99),
                    "allKeyMaxms": allKeyMs.last ?? 0,
                    "lastKeyP50ms": EvalSummary.percentile(lastKeyMs, 0.50),
                    "lastKeyP95ms": EvalSummary.percentile(lastKeyMs, 0.95),
                    "lastKeyMaxms": lastKeyMs.last ?? 0,
                    "engineLoadDeltaMB": afterFP - beforeFP,
                ]
                latencyResults.append(entry)
                print(String(
                    format: "LATENCY tri=%@ %@ (n=%d, keys=%d): F1=%d/%d Vis5=%d | allKey P50=%.2f P95=%.2f P99=%.2f max=%.2f ms | lastKey P50=%.2f P95=%.2f ms",
                    withTri ? "ON " : "OFF", s.name, rows.count, allKeyMs.count,
                    top1, rows.count, visTop5,
                    EvalSummary.percentile(allKeyMs, 0.50),
                    EvalSummary.percentile(allKeyMs, 0.95),
                    EvalSummary.percentile(allKeyMs, 0.99),
                    allKeyMs.last ?? 0,
                    EvalSummary.percentile(lastKeyMs, 0.50),
                    EvalSummary.percentile(lastKeyMs, 0.95)
                ))
            }
        }
        root["keystrokeLatency"] = latencyResults

        // 2) SenseVoice-Small 真机连续 10 次加载-推理-释放内存曲线
        let svModelURL = auditStageDir().appendingPathComponent("sense-voice-small-q4_k.gguf")
        if FileManager.default.fileExists(atPath: svModelURL.path) {
            _ = AuxBridgeLoader.shared()
            let auxPath = Bundle.main.privateFrameworksURL?
                .appendingPathComponent("AIPinyinAux.framework/AIPinyinAux").path ?? "@rpath/AIPinyinAux.framework/AIPinyinAux"
            let dlHandle = dlopen(auxPath, RTLD_NOW | RTLD_GLOBAL)
            typealias LoadFn = @convention(c) (UnsafePointer<CChar>, Int32) -> UnsafeMutableRawPointer?
            typealias FreeFn = @convention(c) (UnsafeMutableRawPointer?) -> Void
            typealias TranscribeFn = @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<Int16>, Int32, UnsafePointer<CChar>?, Int32) -> UnsafeMutablePointer<CChar>?
            typealias FreeStrFn = @convention(c) (UnsafeMutablePointer<CChar>?) -> Void

            let symLoad = dlsym(dlHandle, "ime_sv_load").map { unsafeBitCast($0, to: LoadFn.self) }
            let symFree = dlsym(dlHandle, "ime_sv_free").map { unsafeBitCast($0, to: FreeFn.self) }
            let symRun = dlsym(dlHandle, "ime_sv_transcribe_pcm16").map { unsafeBitCast($0, to: TranscribeFn.self) }
            let symFreeStr = dlsym(dlHandle, "ime_sv_free_string").map { unsafeBitCast($0, to: FreeStrFn.self) }

            if let svLoad = symLoad, let svFree = symFree, let svRun = symRun, let svFreeStr = symFreeStr {
                let schedule: [(label: String, file: String)] = [
                    ("1_5.5s", "sv_5_5s.raw"),
                    ("2_10s", "sv_10s.raw"),
                    ("3_15s", "sv_15s.raw"),
                    ("4_20s", "sv_20s.raw"),
                    ("5_10s", "sv_10s.raw"),
                    ("6_15s", "sv_15s.raw"),
                    ("7_20s", "sv_20s.raw"),
                    ("8_10s", "sv_10s.raw"),
                    ("9_15s", "sv_15s.raw"),
                    ("10_20s", "sv_20s.raw"),
                ]
                try? await Task.sleep(for: .milliseconds(300))
                let baselineMB = Self.currentFootprintAndPeakMB().curMB
                var svRuns: [[String: Any]] = []
                for item in schedule {
                    let pcmData = try Data(contentsOf: auditStageDir().appendingPathComponent(item.file))
                    let nSamples = pcmData.count / MemoryLayout<Int16>.size
                    var samples = [Int16](repeating: 0, count: nSamples)
                    _ = samples.withUnsafeMutableBytes { pcmData.copyBytes(to: $0) }

                    let beforeMB = Self.currentFootprintAndPeakMB().curMB
                    let peakBox = PeakFootprintSampler()
                    peakBox.start(initialMB: beforeMB)

                    let tLoad0 = CFAbsoluteTimeGetCurrent()
                    let h = svModelURL.path.withCString { svLoad($0, 1) }
                    let loadMs = (CFAbsoluteTimeGetCurrent() - tLoad0) * 1000.0
                    let afterLoadMB = Self.currentFootprintAndPeakMB().curMB

                    let tRun0 = CFAbsoluteTimeGetCurrent()
                    var transcript = ""
                    if let h {
                        transcript = samples.withUnsafeBufferPointer { buf in
                            guard let base = buf.baseAddress else { return "" }
                            let raw = "auto".withCString { svRun(h, base, Int32(buf.count), $0, 4) }
                            guard let raw else { return "" }
                            defer { svFreeStr(raw) }
                            return String(cString: raw)
                        }
                        svFree(h)
                        if ProcessInfo.processInfo.environment["SV_PRESSURE_RELIEF"] == "1" {
                            malloc_zone_pressure_relief(nil, 0)
                        }
                    }
                    let decodeMs = (CFAbsoluteTimeGetCurrent() - tRun0) * 1000.0
                    let peakMB = peakBox.stop()
                    let afterFreeMB = Self.currentFootprintAndPeakMB().curMB
                    try? await Task.sleep(for: .milliseconds(250))
                    let afterSettleMB = Self.currentFootprintAndPeakMB().curMB

                    let row: [String: Any] = [
                        "run": item.label,
                        "samples": nSamples,
                        "baselineMB": baselineMB,
                        "beforeMB": beforeMB,
                        "afterLoadMB": afterLoadMB,
                        "peakMB": peakMB,
                        "deltaPeakFromBaselineMB": peakMB - baselineMB,
                        "deltaPeakFromBeforeMB": peakMB - beforeMB,
                        "afterFreeMB": afterFreeMB,
                        "afterSettleMB": afterSettleMB,
                        "retainedFromBaselineMB": afterSettleMB - baselineMB,
                        "loadMs": loadMs,
                        "decodeMs": decodeMs,
                        "transcriptLen": transcript.count,
                        "transcriptHead": String(transcript.prefix(24)),
                    ]
                    svRuns.append(row)
                    print(String(
                        format: "SV_RUN %@: before=%.1f load=%.1f peak=%.1f (Δbase=+%.1f, Δpre=+%.1f) afterFree=%.1f settle=%.1f (ret=+%.1f MiB) | load=%.0fms decode=%.0fms | chars=%d",
                        item.label, beforeMB, afterLoadMB, peakMB, peakMB - baselineMB, peakMB - beforeMB,
                        afterFreeMB, afterSettleMB, afterSettleMB - baselineMB, loadMs, decodeMs, transcript.count
                    ))
                }
                root["senseVoice10Runs"] = svRuns
            }
        }

        try Self.writeAuditJSON(root, fileName: "audit-latency-sv.json")
    }

    /// 真机补测 2：同一台 iPhone 16 Pro Max 上，带三元语言模型的新候选池对比：规则+三元 vs Apple 端侧模型 vs 本地 Qwen2.5-0.5B
    func testI_AuditAppleVsLocalUnseen() async throws {
        let lexURL = try prepareStagedLexiconURL(withTrigram: true)
        let suites: [(name: String, file: String, isT9: Bool, limit: Int)] = [
            ("blind_q_qwerty", "blind_q.tsv", false, 50),
            ("blind_t_t9", "blind_t.tsv", true, 50),
            ("user_noctx_qwerty", "user_noctx.tsv", false, 50),
            ("user_ctx_qwerty", "user_ctx.tsv", false, 50),
            ("user_noctx_t9", "user_noctx.tsv", true, 50),
        ]
        var loadedSuites: [(name: String, isT9: Bool, rows: [AuditRow])] = []
        for s in suites {
            let rows = try loadAuditRows(file: s.file, isT9: s.isT9, limit: s.limit, strided: true)
            loadedSuites.append((s.name, s.isT9, rows))
        }

        func evalRoute(
            routeName: String,
            engine: RustEngine,
            hasAI: Bool,
            aiTimeout: TimeInterval = 4.5
        ) async -> [String: Any] {
            var suiteSummaries: [[String: Any]] = []
            var totN = 0
            var totTop1 = 0
            var totVis5 = 0
            var allWaits: [Double] = []
            var peakMB = Self.currentFootprintAndPeakMB().curMB

            for s in loadedSuites {
                XCTAssertTrue(engine.configure(#"{"t9_mode":\#(s.isT9),"emoji":false}"#))
                var top1 = 0
                var vis5 = 0
                var waits: [Double] = []
                for row in s.rows {
                    engine.reset()
                    engine.setContext(row.ctx)
                    for ch in row.input {
                        _ = engine.handle(.character(ch))
                        await Task.yield()
                    }
                    var waitMs = 0.0
                    if hasAI {
                        let t0 = CFAbsoluteTimeGetCurrent()
                        let deadline = t0 + aiTimeout
                        try? await Task.sleep(for: .milliseconds(1))
                        while engine.aiPending, CFAbsoluteTimeGetCurrent() < deadline {
                            try? await Task.sleep(for: .milliseconds(2))
                        }
                        waitMs = (CFAbsoluteTimeGetCurrent() - t0) * 1000.0
                        waits.append(waitMs)
                        allWaits.append(waitMs)
                    }
                    let view = engine.refreshAfterAI()
                    let target = EvalRunner.strip(row.target)
                    let top5Texts = view.visibleCandidates.prefix(5).map { EvalRunner.strip($0.text) }
                    if top5Texts.first == target { top1 += 1 }
                    if top5Texts.contains(target) { vis5 += 1 }
                    peakMB = max(peakMB, Self.currentFootprintAndPeakMB().curMB)
                }
                totN += s.rows.count
                totTop1 += top1
                totVis5 += vis5
                waits.sort()
                let entry: [String: Any] = [
                    "suite": s.name,
                    "n": s.rows.count,
                    "top1": top1,
                    "visTop5": vis5,
                    "waitP50ms": EvalSummary.percentile(waits, 0.50),
                    "waitP90ms": EvalSummary.percentile(waits, 0.90),
                    "waitMaxms": waits.last ?? 0,
                ]
                suiteSummaries.append(entry)
                print(String(
                    format: "ROUTE[%@] %@: Top1=%d/%d (%.1f%%) Vis5=%d/%d (%.1f%%) | wait P50=%.0f P90=%.0f max=%.0f ms",
                    routeName, s.name, top1, s.rows.count, 100.0 * Double(top1) / Double(s.rows.count),
                    vis5, s.rows.count, 100.0 * Double(vis5) / Double(s.rows.count),
                    EvalSummary.percentile(waits, 0.50), EvalSummary.percentile(waits, 0.90), waits.last ?? 0
                ))
            }
            allWaits.sort()
            print(String(
                format: "ROUTE[%@] TOTAL: Top1=%d/%d (%.1f%%) Vis5=%d/%d (%.1f%%) | wait P50=%.0f P90=%.0f ms | peak=%.1f MiB",
                routeName, totTop1, totN, 100.0 * Double(totTop1) / Double(totN),
                totVis5, totN, 100.0 * Double(totVis5) / Double(totN),
                EvalSummary.percentile(allWaits, 0.50), EvalSummary.percentile(allWaits, 0.90), peakMB
            ))
            return [
                "route": routeName,
                "totalN": totN,
                "totalTop1": totTop1,
                "totalVisTop5": totVis5,
                "waitP50ms": EvalSummary.percentile(allWaits, 0.50),
                "waitP90ms": EvalSummary.percentile(allWaits, 0.90),
                "waitMaxms": allWaits.last ?? 0,
                "peakFootprintMB": peakMB,
                "suites": suiteSummaries,
            ]
        }

        var routesOut: [[String: Any]] = []

        // Route 1: Rules + Trigram only
        do {
            let eng = try RustEngine(lexiconURL: lexURL, userDictionaryURL: nil)
            routesOut.append(await evalRoute(routeName: "rules_trigram", engine: eng, hasAI: false))
        }

        // Route 2: Apple Intelligence (FoundationModels)
        let appleAvail = appleAvailability()
        if AppleChoiceModel().isAvailable {
            let eng = try RustEngine(lexiconURL: lexURL, userDictionaryURL: nil)
            let beforeMB = Self.currentFootprintAndPeakMB().curMB
            let (ai, tally) = try await attachAppleModel(to: eng)
            var res = await evalRoute(routeName: "apple_intelligence", engine: eng, hasAI: true)
            res["beforeFootprintMB"] = beforeMB
            res["afterFootprintMB"] = Self.currentFootprintAndPeakMB().curMB
            res["requests"] = tally.counts.requests
            res["deliveries"] = tally.counts.deliveries
            res["answers"] = tally.counts.answers
            print("APPLE_TALLY: \(tally.counts.line)")
            routesOut.append(res)
            var off = IMESettings()
            off.aiMode = .off
            ai.apply(off)
        } else {
            routesOut.append(["route": "apple_intelligence", "skipped": appleAvail])
        }

        // Route 3: Local Qwen2.5-0.5B
        let models = try await prepareModels()
        if let q25 = models.first(where: { $0.id == ModelCatalog.all[0].id }) ?? models.first {
            let eng = try RustEngine(lexiconURL: lexURL, userDictionaryURL: nil)
            let beforeMB = Self.currentFootprintAndPeakMB().curMB
            let (ai, loadMs) = try await attachLocalModel(q25, to: eng)
            let afterLoadMB = Self.currentFootprintAndPeakMB().curMB
            var res = await evalRoute(routeName: "local_\(q25.id)", engine: eng, hasAI: true)
            res["beforeFootprintMB"] = beforeMB
            res["afterLoadFootprintMB"] = afterLoadMB
            res["loadMs"] = loadMs
            routesOut.append(res)
            var off = IMESettings()
            off.aiMode = .off
            ai.apply(off)
        } else {
            routesOut.append(["route": "local_qwen2.5", "skipped": "no local model in App Group"])
        }

        try Self.writeAuditJSON([
            "device": ProcessInfo.processInfo.operatingSystemVersionString,
            "appleAvailability": appleAvail,
            "routes": routesOut,
        ], fileName: "audit-apple-vs-local.json")
    }
}

private final class PeakFootprintSampler: @unchecked Sendable {
    private let lock = NSLock()
    private var running = false
    private var peakMB: Double = 0
    private let queue = DispatchQueue(label: "audit.footprint.sampler", qos: .userInteractive)

    func start(initialMB: Double) {
        lock.lock()
        running = true
        peakMB = initialMB
        lock.unlock()
        queue.async { [weak self] in
            while let self {
                self.lock.lock()
                let alive = self.running
                self.lock.unlock()
                if !alive { break }
                var info = task_vm_info_data_t()
                var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size)
                let kr = withUnsafeMutablePointer(to: &info) { ptr in
                    ptr.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                        task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count)
                    }
                }
                if kr == KERN_SUCCESS {
                    let mb = Double(info.phys_footprint) / (1024.0 * 1024.0)
                    self.lock.lock()
                    if mb > self.peakMB { self.peakMB = mb }
                    self.lock.unlock()
                }
                usleep(5_000)
            }
        }
    }

    func stop() -> Double {
        lock.lock()
        running = false
        let peak = peakMB
        lock.unlock()
        return peak
    }
}

/// 自检用的选词模型：立即作答。answers 为假时总是答不出（交回 nil），像一个一直出错的模型
@MainActor
private final class SelfTestChoiceModel: ChoiceModel {
    private let answers: Bool

    init(answers: Bool) {
        self.answers = answers
    }

    var isAvailable: Bool { true }
    func prewarm() {}

    func choose(_ request: IMEChoiceRequest) async throws -> String? {
        // 答候选里的最后一个：和规则重排的首选多半不同，答案被采纳时看得出来
        answers ? request.candidates.last : nil
    }
}
