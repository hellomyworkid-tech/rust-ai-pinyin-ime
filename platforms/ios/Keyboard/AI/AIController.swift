import Foundation

/// Nova 加载本来就在后台队列上调用引擎；用 `@unchecked Sendable` 盒子把这个既有约定写清楚，
/// 避免在 `@Sendable` 闭包里直接捕获非 Sendable 的引擎实例。
private struct NovaEngineBox: @unchecked Sendable {
    weak var engine: IMEEngine?
}

/// 按 IMESettings.aiMode 把 AI 选词接到引擎上：
/// - .apple：键盘每次出现时（apply）看一次 Apple 端侧模型能不能用。能用就由 AppleModelChooser 回答
///   engine.onChoiceRequest，并预热；用不了（设备或地区不支持、Apple 智能没开、模型没准备好）而设置里选了
///   本地模型时，改用本地模型，免得 AI 选词整个停掉；什么都没有才只按词频和规则。
///   键盘显示期间可用性变了，要到下次出现才换路线；状态文字按这次定下的路线写；
/// - .local：首帧之后按内存情况加载本地模型，引擎自己用它打分；
/// - .off：都不接。
/// 不是 .local 时，引擎里若还有本地模型（包括加载失败、过期的加载留下的）一律卸掉：引擎在两者都装上时只用本地模型。
@MainActor
final class AIController {
    var allowsCloud: () -> Bool = { false }
    private var cloudChooser: AppleModelChooser?
    let chooser: AppleModelChooser
    let localLoader: LocalModelLoader
    private weak var engine: IMEEngine?
    private(set) var settings = IMESettings()
    /// 状态变化（给空闲时的工具栏显示）
    var onStatusChange: ((String) -> Void)?
    /// 设置里选中的本地模型的位置（测试里换掉）
    private let localModelURL: (IMESettings) -> URL?

    /// Apple 模式下这次出现走哪条路
    private enum AppleRoute: Equatable {
        /// 后台正在探测 Apple 端侧模型是否可用（冷启动守护进程休眠时不阻塞主线程）
        case probing
        /// Apple 端侧模型回答选词请求
        case apple
        /// Apple 端侧模型用不了，改用设置里选中的本地模型
        case localFallback(URL)
        /// 都没有，只按词频和规则
        case rules
    }

    /// apply() 时定下的路线。接线和状态文字都按它，不在显示期间实时去读 Apple 端侧模型的可用性：
    /// 否则可用性中途变好后，本地模型一有状态变化（加载完、内存警告卸掉），状态就会说成在用 Apple 端侧模型，
    /// 而选词器其实没有接上
    private var appleRoute = AppleRoute.rules
    private var applyGeneration: UInt64 = 0
    private var probeTask: Task<Void, Never>?
    private var deferredLocalLoadWorkItem: DispatchWorkItem?
    /// Nova 加载状态（.nova 模式）：与实际引擎是否驻留模型同步。
    private enum NovaLoadState { case idle, loading, loaded, failed, missing, skippedLowMemory }
    private var novaState: NovaLoadState = .idle
    /// 当前引擎里驻留的 Nova 模型 id（设置里从 Lite 切到 GPT-2 v1 时据此判断要卸载重载）
    private var loadedNovaModelID: String?
    /// 最近一次尝试加载的 Nova 模型 id：加载中 / 最终失败时状态文字按它显示
    private var attemptedNovaModelID: String?
    /// 发生了分级回退时记录原来的首选模型 id（如选的 v1 内存不足回退到 Lite）；
    /// 与设置里的首选一致说明当前驻留的 Lite 是本次显示期内的回退结果，不再反复重试 v1
    private var novaFallbackFromID: String?
    /// Nova 加载代次：每次重新调度、卸载或收到内存警告都加一，过期的异步检查 / 加载结果据此丢弃
    private var novaGeneration: UInt64 = 0
    /// 掉线后的自动重试：首次 1 秒，之后 3/10/30/60 秒（封顶 60 秒）。
    /// 不再把 notBefore 置 nil 锁死：内存掉下来后按键仍要能补回模型。
    private var novaRetryNotBefore: Date?
    private var novaRetryCount = 0
    private var novaLastFailureReason: String?
    /// GPT-2 失败并降级到 Lite 时保留第一段失败原因（加载成功后不清掉，便于界面直接看到）
    private var novaFallbackReason: String?
    /// 最近一次 loadNovaModel 抛出的原始错误（含 tree_lm / llama.cpp 两段原因）
    private var novaLastLoadError: String?
    /// 回退类型，直接显示在空格角标（内存 / 加载失败 / 文件缺失）
    private var novaFallbackMark: String?
    /// 冷启动或从后台重载本地模型时，等待键盘滑入动画与 InputUI 握手完成后再启动加载（秒）
    private let coldLocalLoadDelay: TimeInterval
    /// 首次自动重试延迟，测试可注入（真机 1 秒）
    private let novaRetryBaseDelay: TimeInterval
    /// 当前可用内存（字节），测试可注入
    private let availableMemory: () -> UInt64
    /// Nova 模式按顺序尝试的模型链（首选 + 回退），测试可注入
    private let novaChain: (String?) -> [NovaModel]
    /// 模型对应的 (权重, charmap) 文件 URL；文件缺失时返回 nil，测试可注入
    private let novaFiles: (NovaModel) -> (model: URL, charmap: URL)?
    /// Rust 进程级缓存（SHARED_NOVA）是否已驻留该模型文件：命中时直接复用，跳过内存门槛
    private let cachedNovaModel: (URL) -> Bool
    /// Nova 加载瞬间真正计入 phys_footprint 的匿名内存门槛按模型取（见 NovaModel.minimumAvailableMiB）。
    /// 不能沿用「residentMiB + 25」：权重与词表都是只读 mmap，不计入 phys_footprint
    /// （这正是从 std::fs::read 改 mmap 的意义）。真正要一次性分配的是 llama 上下文
    /// （KV 共享前缀 / logits / 计算缓冲）与词表 HashMap，Lite 在 beam=20 / slots=40 下
    /// 实测约 15–25MiB（现已把 iOS 上下文收到 128，并行序列按 2*beam 控制，12 层 v1 的分配明显更低）；
    /// 键盘扩展上限因机型而异（iPhone 13 约 77MiB），已用 27–31MiB 时可用往往只有 40–50MiB——
    /// 因此门槛只作「系统已接近 OOM」的最后防线，不再用它预测 Nova 自身开销，否则会把本来能加载的
    /// 情况误判成内存不足而拒绝加载。门槛拦截或加载失败时按分级回退依次改试 Lite、都不行才关闭模型。
    /// 每次判定都会把实测可用内存写进 trace.log，便于真机继续校准。
    /// `apply(..., deferColdLocalLoad: true)` 在引擎尚未创建前调用时暂存，等紧随其后的 `attach(_:)` 生效
    private var pendingDeferColdLocalLoad = false

    init(chooser: AppleModelChooser, localLoader: LocalModelLoader = LocalModelLoader(),
         localModelURL: @escaping (IMESettings) -> URL? = { ModelCatalog.find($0.localModelID)?.localURL },
         coldLocalLoadDelay: TimeInterval = 0.35,
         novaRetryBaseDelay: TimeInterval = 1,
         availableMemory: @escaping () -> UInt64 = LocalModelLoader.systemAvailableMemory,
         novaChain: @escaping (String?) -> [NovaModel] = { NovaModel.loadChain(preferenceID: $0) },
         novaFiles: @escaping (NovaModel) -> (model: URL, charmap: URL)? = { model in
             guard let modelURL = model.resolvedModelURL(),
                   let charmap = model.resolvedCharmapURL(),
                   FileManager.default.fileExists(atPath: modelURL.path),
                   FileManager.default.fileExists(atPath: charmap.path) else { return nil }
             return (modelURL, charmap)
         },
         cachedNovaModel: @escaping (URL) -> Bool = { RustEngine.isLocalModelCached(at: $0) }) {
        self.chooser = chooser
        self.localLoader = localLoader
        self.localModelURL = localModelURL
        self.coldLocalLoadDelay = coldLocalLoadDelay
        self.novaRetryBaseDelay = novaRetryBaseDelay
        self.availableMemory = availableMemory
        self.novaChain = novaChain
        self.novaFiles = novaFiles
        self.cachedNovaModel = cachedNovaModel
        localLoader.onStateChange = { [weak self] _ in self?.statusChanged() }
    }

    /// 当用户在 `.local` / `.off` 模式下打开快捷设置面板时，若尚未探测过 Apple 智能可用性，
    /// 在后台异步探测并在完成后通知刷新，绝不在主线程同步读取 `isAvailable`
    func probeAppleAvailabilityIfNeeded(onUpdate: (() -> Void)? = nil) {
        guard chooser.knownAvailability == nil else { return }
        let chooser = self.chooser
        Task { @MainActor in
            _ = await chooser.refreshAvailability()
            onUpdate?()
        }
    }

    /// 根据给定的可用性结果定下 Apple 模式的路线
    private func resolveAppleRoute(_ settings: IMESettings, available: Bool) -> AppleRoute {
        if available { return .apple }
        if settings.localModelID != nil, let url = localModelURL(settings) { return .localFallback(url) }
        return .rules
    }

    convenience init() {
        self.init(chooser: AppleModelChooser(model: AppleChoiceModel(), debounce: AppleModelChooser.keyboardDebounce),
                  localLoader: LocalModelLoader(coordinator: .shared))
    }

    /// 引擎建好后接上
    func attach(_ engine: IMEEngine) {
        self.engine = engine
        chooser.deliver = { [weak engine] id, text in
            engine?.deliverChoice(id: id, text: text)
        }
        // 引擎作废了请求（输入结束等）：中止那次推理，不再交回结果
        engine.onChoiceCancel = { [weak self] id in
            self?.chooser.cancel(id: id)
            self?.cloudChooser?.cancel(id: id)
        }
        let deferLoad = pendingDeferColdLocalLoad
        pendingDeferColdLocalLoad = false
        apply(settings, deferColdLocalLoad: deferLoad)
    }

    /// 引擎被丢掉（词库换了）：停掉进行中的请求，清掉选词器为旧引擎记下的状态（新引擎的请求编号从头算）；
    /// 先把本地模型从旧引擎上卸掉，加载记录作废，新引擎 attach 时按设置重新加载
    func detachEngine() {
        pendingDeferColdLocalLoad = false
        deferredLocalLoadWorkItem?.cancel()
        deferredLocalLoadWorkItem = nil
        clearNovaRetryState()
        cloudChooser?.reset()
        cloudChooser = nil
        chooser.reset()
        novaGeneration &+= 1
        if let engine, engine.isNovaLoaded {
            engine.unloadNovaModel()
        }
        loadedNovaModelID = nil
        attemptedNovaModelID = nil
        novaFallbackFromID = nil
        novaState = .idle
        localLoader.engineReplaced(old: engine)
        engine = nil
    }

    /// 键盘每次出现（首帧之后）调用。
    /// `deferColdLocalLoad == true` 时，若本地模型尚未常驻进程（需冷加载），等待键盘弹出动画完成（~300ms）后再启动后台加载，
    /// 避免刚呼出键盘瞬间抢占 CPU/I/O 与内存余量导致系统切回自带输入法
    func apply(_ newSettings: IMESettings, deferColdLocalLoad: Bool = false) {
        let previous = settings
        settings = newSettings
        let novaTreeCapChanged = newSettings.novaTreeCap != previous.novaTreeCap
        if newSettings.aiMode != previous.aiMode
            || newSettings.novaModelID != previous.novaModelID
            || novaTreeCapChanged {
            clearNovaRetryState()
            novaFallbackReason = nil
            novaFallbackMark = nil
            novaLastLoadError = nil
        }
        applyGeneration &+= 1
        probeTask?.cancel()
        probeTask = nil
        deferredLocalLoadWorkItem?.cancel()
        deferredLocalLoadWorkItem = nil

        if newSettings.aiMode == .apple {
            if let known = chooser.knownAvailability {
                appleRoute = resolveAppleRoute(newSettings, available: known)
                // 顺便在后台静默刷新一次缓存，供下一次键盘出现使用（绝不改变本次已锁定的 appleRoute）
                let chooser = self.chooser
                Task { _ = await chooser.refreshAvailability() }
            } else {
                // 冷启动首次尚无可用性缓存：先走非阻塞 probing，等后台探测返回后再锁定本次路线
                appleRoute = .probing
                let generation = applyGeneration
                probeTask = Task { [weak self] in
                    guard let self else { return }
                    let available = await self.chooser.refreshAvailability()
                    guard !Task.isCancelled,
                          self.applyGeneration == generation,
                          self.settings.aiMode == .apple else { return }
                    self.appleRoute = self.resolveAppleRoute(self.settings, available: available)
                    if let engine = self.engine {
                        self.wireAppleRoute(into: engine, deferColdLocalLoad: deferColdLocalLoad)
                    }
                    self.statusChanged()
                }
            }
        } else {
            appleRoute = .rules
        }

        defer { statusChanged() }
        guard let engine else {
            pendingDeferColdLocalLoad = deferColdLocalLoad
            return
        }
        pendingDeferColdLocalLoad = false
        cloudChooser?.cancel()
        cloudChooser = nil
        switch newSettings.aiMode {
        case .cloud:
            chooser.cancel()
            unloadNova(into: engine)
            localLoader.unload(into: engine)
            guard allowsCloud(), let chat = CloudChat(newSettings) else {
                engine.onChoiceRequest = nil
                return
            }
            let cloud = AppleModelChooser(model: CloudChoiceModel(chat: chat), timeout: 1.2, debounce: 0.15)
            cloud.deliver = chooser.deliver
            cloudChooser = cloud
            engine.onChoiceRequest = { [weak cloud] request in cloud?.request(request) }
        case .apple:
            unloadNova(into: engine)
            wireAppleRoute(into: engine, deferColdLocalLoad: deferColdLocalLoad)
        case .local:
            unloadNova(into: engine)
            engine.onChoiceRequest = nil
            chooser.cancel()
            localLoader.keyboardWillAppear()
            scheduleLocalLoad(localModelURL(newSettings), into: engine, deferIfCold: deferColdLocalLoad)
        case .nova:
            // Nova 与 Apple 宿主选词器互斥；整句生成走的逐字 beam 不用候选重排回调。
            engine.onChoiceRequest = nil
            chooser.cancel()
            localLoader.unload(into: engine)
            // cap 是加载时固定的：换挡必须先卸掉旧后端，否则 scheduleNovaLoad 会
            // 因为「已加载同模型」直接复用，挡位改了但 KV 容量还是旧的。
            if novaTreeCapChanged { unloadNova(into: engine) }
            scheduleNovaLoad(into: engine, deferIfCold: deferColdLocalLoad)
        case .off:
            unloadNova(into: engine)
            engine.onChoiceRequest = nil
            chooser.cancel()
            localLoader.unload(into: engine)
        }
    }

    private func scheduleLocalLoad(_ url: URL?, into engine: IMEEngine, deferIfCold: Bool) {
        deferredLocalLoadWorkItem?.cancel()
        deferredLocalLoadWorkItem = nil
        guard deferIfCold,
              coldLocalLoadDelay > 0,
              let url,
              localLoader.hasModelFile(at: url),
              !localLoader.hasResidentModel(at: url, engine: engine) else {
            localLoader.load(url, into: engine)
            return
        }
        let generation = applyGeneration
        let item = DispatchWorkItem { [weak self, weak engine] in
            guard let self, let engine, self.applyGeneration == generation else { return }
            self.deferredLocalLoadWorkItem = nil
            self.localLoader.load(url, into: engine)
        }
        deferredLocalLoadWorkItem = item
        DispatchQueue.main.asyncAfter(deadline: .now() + coldLocalLoadDelay, execute: item)
    }

    // MARK: - 星语 Nova（进程内逐字 beam，分级回退）

    private enum NovaAttemptFailure: Equatable {
        case missing
        case lowMemory
        case loadFailed

        var traceReason: String {
            switch self {
            case .missing: return "missing"
            case .lowMemory: return "lowMemory"
            case .loadFailed: return "loadFailed"
            }
        }

        var finalState: NovaLoadState {
            switch self {
            case .missing: return .missing
            case .lowMemory: return .skippedLowMemory
            case .loadFailed: return .failed
            }
        }
    }

    /// 清掉自动重试状态。切模式 / 换模型 / 收起键盘 / 手动重启 / 加载成功时都调用。
    private func clearNovaRetryState() {
        novaRetryNotBefore = nil
        novaRetryCount = 0
        novaLastFailureReason = nil
    }

    /// 第一次掉线：等待一小段时间再试，避开内存警告刚发生时的余量抖动。
    private func armNovaRetry(reason: String) {
        novaLastFailureReason = reason
        if novaRetryNotBefore == nil {
            novaRetryCount = 0
            novaRetryNotBefore = Date().addingTimeInterval(novaRetryBaseDelay)
            KeyboardTrace.event("nova.retryArmed", "reason=\(reason) delay=\(Int(novaRetryBaseDelay * 1000))ms")
        } else {
            escalateNovaRetry(reason: reason)
        }
    }

    /// 重试后又失败：指数退避到 3/10/30/60 秒并封顶，但**绝不停止重试**。
    /// 之前第三次失败把 novaRetryNotBefore 置 nil，restoreLocalModelIfYielded 要求它非 nil，
    /// 于是键盘可见期间再也不会自动重载，表现就是「内存明明还有 30MiB 却一直不恢复」。
    private func escalateNovaRetry(reason: String) {
        novaLastFailureReason = reason
        novaRetryCount += 1
        let delay: TimeInterval
        switch novaRetryCount {
        case 1:
            delay = 3.0
        case 2:
            delay = 10.0
        case 3:
            delay = 30.0
        default:
            delay = 60.0
        }
        novaRetryNotBefore = Date().addingTimeInterval(delay)
        KeyboardTrace.event("nova.retryDelayed", "reason=\(reason) attempts=\(novaRetryCount) delay=\(Int(delay))s")
    }

    /// `startIndex` > 0 用于回退模型掉线后的自动重载：不再从必然失败的首选大模型重试起。
    private func scheduleNovaLoad(into engine: IMEEngine, deferIfCold: Bool, startIndex: Int = 0) {
        novaGeneration &+= 1
        let generation = novaGeneration
        let chain = novaChain(settings.novaModelID)
        guard let preferred = chain.first else {
            novaState = .missing
            statusChanged()
            return
        }
        if engine.isNovaLoaded, let loadedID = loadedNovaModelID {
            if loadedID == preferred.id {
                novaFallbackFromID = nil
                attemptedNovaModelID = loadedID
                novaState = .loaded
                statusChanged()
                return
            }
            // 本次显示期内已经回退到链上的 Lite 并驻留：保持现状，不因为再次 apply / 击键
            // 反复卸载 Lite 重试必然失败的大模型
            if novaFallbackFromID == preferred.id, chain.contains(where: { $0.id == loadedID }) {
                attemptedNovaModelID = loadedID
                novaState = .loaded
                statusChanged()
                return
            }
        }
        if engine.isNovaLoaded {
            // 设置里换了模型（Lite ↔ GPT-2 v1）：先卸掉旧的，再按新文件加载
            engine.unloadNovaModel()
            loadedNovaModelID = nil
            KeyboardTrace.event("nova.modelSwitch", "-> \(preferred.id)")
        }
        if startIndex == 0 {
            novaFallbackFromID = nil
            attemptedNovaModelID = preferred.id
        } else {
            // 从链上已有的回退模型继续（Lite 掉了就先补 Lite），保留「首选曾失败」的标记。
            attemptedNovaModelID = chain[min(startIndex, chain.count - 1)].id
        }
        novaState = .loading
        statusChanged()
        let delay = deferIfCold ? coldLocalLoadDelay : 0
        tryNovaCandidate(chain, index: min(startIndex, chain.count - 1), preferred: preferred,
                         engine: engine, generation: generation, initialDelay: delay)
    }

    /// 按 `chain` 顺序尝试加载 Nova 模型；当前候选缺失 / 内存不足 / 加载失败时由 `fallbackNova`
    /// 自动试下一个（大模型 → Lite），全部失败才把状态置为关闭模型（无模型可用）。
    private func tryNovaCandidate(_ chain: [NovaModel], index: Int, preferred: NovaModel,
                                  engine: IMEEngine, generation: UInt64, initialDelay: Double) {
        guard index < chain.count else { return }
        let model = chain[index]
        attemptedNovaModelID = model.id
        if novaState == .loading { statusChanged() }
        guard let urls = novaFiles(model) else {
            fallbackNova(.missing, chain: chain, index: index, preferred: preferred,
                         engine: engine, generation: generation)
            return
        }
        let needBytes = UInt64(model.minimumAvailableMiB) * 1024 * 1024
        KeyboardTrace.event("nova.loadQueued",
                            "model=\(model.id) need=\(model.minimumAvailableMiB)MiB candidate=\(index + 1)/\(chain.count)")
        // 加载可能耗时数百毫秒：延迟一拍再做，避免刚呼出键盘就抢占主线程 / 内存余量，
        // 同时给 .local 的异步卸载和上一轮卸载留出释放时间（回退候选不再重复等冷启动延迟）。
        let delay = index == 0 ? initialDelay : 0

        // 内存检查与状态判定留在主线程（都是轻量调用），真正耗时的引擎加载才丢到后台队列；
        // 每次重试都重新核对代次与当前设置，切走后立即停。
        func checkMemoryAndLoad(_ attempt: Int) {
            Task { @MainActor [weak self] in
                let wait = delay + Double(attempt) * 0.3
                try? await Task.sleep(for: .milliseconds(Int(wait * 1000)))
                guard let self else { return }
                guard self.novaGeneration == generation, self.settings.aiMode == .nova else { return }
                // 等待期间设置里换了模型：这次加载作废，新的 apply 会按新选择重新调度
                guard self.novaChain(self.settings.novaModelID).first?.id == preferred.id else { return }
                let available = self.availableMemory()
                // Rust SHARED_NOVA 已驻留同一模型（旧控制器 / 上次呼出留下的缓存）：load 只复用
                // Arc，不再分配权重 / 上下文，跳过内存门槛，避免误判内存不足。
                let reuseCached = self.cachedNovaModel(urls.model)
                if !reuseCached && available < needBytes {
                    KeyboardTrace.event("nova.lowMemory",
                                        "model=\(model.id) attempt=\(attempt) avail=\(available >> 20)MiB need=\(model.minimumAvailableMiB)MiB")
                    if attempt < 3 {
                        checkMemoryAndLoad(attempt + 1)
                    } else {
                        self.fallbackNova(.lowMemory, chain: chain, index: index, preferred: preferred,
                                          engine: engine, generation: generation)
                    }
                    return
                }
                KeyboardTrace.event("nova.loadStart",
                                    "model=\(model.id) attempt=\(attempt) avail=\(available >> 20)MiB reuse=\(reuseCached)")
                // 引擎装箱后再跨线程；后台只做加载，结果回主线程提交（主线程状态在主线程闭包里现读）。
                let engineBox = NovaEngineBox(engine: engine)
                DispatchQueue.global(qos: .userInitiated).async {
                    guard let engine = engineBox.engine else { return }
                    do {
                        // 先让 Swift 以 RTLD_GLOBAL 加载 AIPinyinAux.framework，Rust 侧 tree_lm
                        // 只从全局符号表解析 nova_tree_*，不再自己 dlopen。
                        // 这里已经在后台队列，避免 dlopen 阻塞主线程触发键盘看门狗。
                        AuxBridgeLoader.preloadNativeSymbols()
                        // beamWidth 传 0：Rust 按平台取默认（iOS 8 / PC 20）。
                        let start = KeyboardTrace.now
                        if engine.isNovaLoaded { engine.unloadNovaModel() }
                        try engine.loadNovaModel(model: urls.model, charmap: urls.charmap,
                                                 beamWidth: 0,
                                                 treeCap: Int32(self.settings.novaTreeCap.rawValue))
                        let ok = engine.isNovaLoaded
                        KeyboardTrace.event("nova.loadFinished",
                                            "model=\(model.id) loaded=\(ok) \(KeyboardTrace.ms(since: start))ms")
                        Task { @MainActor [weak self] in
                            guard let self else { return }
                            guard let engine = engineBox.engine else { return }
                            guard self.novaGeneration == generation, self.settings.aiMode == .nova,
                                  self.novaChain(self.settings.novaModelID).first?.id == preferred.id else {
                                // 期间切了模式 / 换了模型：没有新的 Nova 加载接手时卸掉多余 backend；
                                // 若新的加载仍在进行（state == .loading），由新加载自己先卸再装，
                                // 这里不能抢着卸载，否则会把新加载刚装好的模型卸掉
                                if ok, self.novaState != .loading { engine.unloadNovaModel() }
                                return
                            }
                            if ok {
                                self.clearNovaRetryState()
                                self.loadedNovaModelID = model.id
                                self.attemptedNovaModelID = model.id
                                self.novaFallbackFromID = model.id == preferred.id ? nil : preferred.id
                                self.novaState = .loaded
                                self.statusChanged()
                            } else {
                                self.fallbackNova(.loadFailed, chain: chain, index: index, preferred: preferred,
                                                  engine: engine, generation: generation)
                            }
                        }
                    } catch {
                        KeyboardTrace.event("nova.loadFailed", "model=\(model.id) \(error.localizedDescription)")
                        let detail = error.localizedDescription
                        Task { @MainActor [weak self] in
                            guard let self else { return }
                            guard let engine = engineBox.engine else { return }
                            guard self.novaGeneration == generation, self.settings.aiMode == .nova,
                                  self.novaChain(self.settings.novaModelID).first?.id == preferred.id else { return }
                            self.novaLastLoadError = detail
                            self.fallbackNova(.loadFailed, chain: chain, index: index, preferred: preferred,
                                              engine: engine, generation: generation)
                        }
                    }
                }
            }
        }
        checkMemoryAndLoad(0)
    }

    /// 当前候选加载失败：链上还有下一个（通常是 Lite）就降级继续加载；没有了就关闭模型
    /// （不驻留任何 Nova backend，状态文字写明原因）。只在主线程调用。
    private func fallbackNova(_ failure: NovaAttemptFailure, chain: [NovaModel], index: Int,
                              preferred: NovaModel, engine: IMEEngine, generation: UInt64) {
        guard novaGeneration == generation, settings.aiMode == .nova else { return }
        let failedModel = chain[index]
        if engine.isNovaLoaded { engine.unloadNovaModel() }
        loadedNovaModelID = nil
        let next = index + 1
        if next < chain.count {
            let nextModel = chain[next]
            let detail = failure == .loadFailed
                ? (novaLastLoadError ?? failure.traceReason)
                : failure.traceReason
            novaFallbackReason = "\(failedModel.tileTitle)：\(detail)"
            novaFallbackMark = Self.badgeMark(for: failure, detail: detail)
            KeyboardTrace.event("nova.fallback", "from=\(failedModel.id) to=\(nextModel.id) reason=\(failure.traceReason)")
            tryNovaCandidate(chain, index: next, preferred: preferred, engine: engine,
                             generation: generation, initialDelay: 0)
            return
        }
        novaFallbackFromID = nil
        let detail = failure == .loadFailed
            ? (novaLastLoadError ?? failure.traceReason)
            : failure.traceReason
        novaFallbackReason = "\(failedModel.tileTitle)：\(detail)"
        novaFallbackMark = Self.badgeMark(for: failure, detail: detail)
        novaState = failure.finalState
        KeyboardTrace.event("nova.off", "model=\(failedModel.id) reason=\(failure.traceReason)")
        // 文件缺失重试也没用；内存不足和加载失败都安排一次自动重试。
        if failure != .missing { armNovaRetry(reason: failure.traceReason) }
        statusChanged()
    }

    private func unloadNova(into engine: IMEEngine) {
        novaGeneration &+= 1
        clearNovaRetryState()
        if novaState != .idle || engine.isNovaLoaded {
            engine.unloadNovaModel()
        }
        loadedNovaModelID = nil
        attemptedNovaModelID = nil
        novaFallbackFromID = nil
        novaState = .idle
    }

    private func wireAppleRoute(into engine: IMEEngine, deferColdLocalLoad: Bool) {
        switch appleRoute {
        case .probing:
            engine.onChoiceRequest = nil
        case .apple:
            localLoader.unload(into: engine)
            engine.onChoiceRequest = { [weak self] request in self?.chooser.request(request) }
            chooser.prewarm()
        case .localFallback(let url):
            engine.onChoiceRequest = nil
            chooser.cancel()
            localLoader.keyboardWillAppear()
            scheduleLocalLoad(url, into: engine, deferIfCold: deferColdLocalLoad)
        case .rules:
            localLoader.unload(into: engine)
            engine.onChoiceRequest = nil
        }
    }

    /// 键盘一直可见时，若同进程里的另一个键盘控制器（如弹出的系统搜索层）曾借走本地模型使本控制器回到 .idle，按需重新接回
    func restoreLocalModelIfYielded() {
        guard let engine, localLoader.state == .idle, deferredLocalLoadWorkItem == nil else { return }
        switch settings.aiMode {
        case .local:
            localLoader.load(localModelURL(settings), into: engine)
        case .apple:
            if case .localFallback(let url) = appleRoute {
                localLoader.load(url, into: engine)
            }
        case .nova:
            // Swift 以为还在 `.loaded` 但 Rust 侧已经卸载（被 Jetsam 收掉 / 内存警告后未同步）：
            // 必须先把状态纠正为掉线，否则下面的 guard 会永远不触发重载，角标也骗人。
            if novaState == .loaded && !engine.isNovaLoaded {
                KeyboardTrace.event("nova.detectedUnloaded", "was=\(loadedNovaModelID ?? "unknown")")
                loadedNovaModelID = nil
                novaState = .idle
                armNovaRetry(reason: "backendUnloaded")
                statusChanged()
            }
            // 已在加载 / 已加载：不要每次击键都重新调度。只有「完全没模型」且冷却/内存都满足
            // 时才补一次加载；这段逻辑现在对字母、退格、符号、空格、上屏一视同仁。
            guard !engine.isNovaLoaded else { return }
            guard novaState == .idle || novaState == .failed || novaState == .skippedLowMemory else { return }
            guard let notBefore = novaRetryNotBefore, Date() >= notBefore else { return }

            let chain = novaChain(settings.novaModelID)
            guard let preferred = chain.first else { return }
            // 首选大模型本次显示期内已经失败过：从 Lite 补起，别反复重启必然失败的 GPT-2。
            let startIndex = (novaFallbackFromID == preferred.id && chain.count > 1) ? 1 : 0
            let candidate = chain[min(startIndex, chain.count - 1)]
            guard let urls = novaFiles(candidate) else {
                escalateNovaRetry(reason: "missingFile")
                return
            }
            let needBytes = UInt64(candidate.minimumAvailableMiB) * 1024 * 1024
            let reuseCached = cachedNovaModel(urls.model)
            if !reuseCached && availableMemory() < needBytes {
                escalateNovaRetry(reason: "memoryGate")
                return
            }
            scheduleNovaLoad(into: engine, deferIfCold: false, startIndex: startIndex)
        case .off, .cloud:
            break
        }
    }

    /// 手动重启 Nova：快捷设置里的「重启模型」磁贴走这里。卸载当前 backend 后按设置重新加载。
    @discardableResult
    func restartNova() -> Bool {
        guard settings.aiMode == .nova, let engine else { return false }
        KeyboardTrace.event("nova.manualRestart", "model=\(settings.novaModelID ?? "default")")
        unloadNova(into: engine)
        scheduleNovaLoad(into: engine, deferIfCold: false)
        return true
    }

    func keyboardWillHide() {
        applyGeneration &+= 1
        novaGeneration &+= 1
        pendingDeferColdLocalLoad = false
        deferredLocalLoadWorkItem?.cancel()
        deferredLocalLoadWorkItem = nil
        chooser.cancel()
        cloudChooser?.cancel()
        cloudChooser = nil
        // 键盘收起时整份卸载 Nova：Rust 在「没有活跃引擎」时连 `SHARED_NOVA` 一起清掉
        // （tree_lm 的权重 mmap、前缀树与 KV 都会放手），这是拿回内存最直接的一步；
        // 想让下次呼出更快，可改成只 `trim` 掉 KV（见 `LocalModelLoader.controllerDidDisappear`）。
        // 不再用 `engine.isNovaLoaded` 挡着：Swift 与 Rust 的状态可能已经不同步（加载失败的残帧、
        // 引擎被换过、上一次显示期里模型被 Jetsam 收走），那种情况下模型其实还挂在进程级
        // `SHARED_NOVA` 里，只有让引擎真的走一遍卸载，Rust 才能在「没有活跃引擎」时把它清掉。
        // 同进程还有可见键盘时，Rust 侧 `ACTIVE_LLM_ENGINES != 0`，不会动别人的模型。
        engine?.unloadNovaModel()
        loadedNovaModelID = nil
        attemptedNovaModelID = nil
        novaFallbackFromID = nil
        clearNovaRetryState()
        // loading / skippedLowMemory / failed 等状态在收起时一并归零，下次呼出按当前内存重新判定。
        novaState = .idle
    }

    /// 临时同步让出本地模型（如进入语音输入前腾出内存）：状态回到 `.idle`，语音结束或取消后可立即经 `restoreLocalModelIfYielded()` 恢复，无冷却期。
    func yieldForTemporaryTask() {
        pendingDeferColdLocalLoad = false
        deferredLocalLoadWorkItem?.cancel()
        deferredLocalLoadWorkItem = nil
        localLoader.yieldForTemporaryTask(engine: engine)
        // Nova 与本地模型互斥，进入语音前同样让出 Nova 的 KV / 计算缓冲。
        // 用 armNovaRetry（而非 clearNovaRetryState）保留重试时钟，语音结束后
        // restoreLocalModelIfYielded 才能据此把 Nova 重新加载回来。
        if let engine, engine.isNovaLoaded {
            novaGeneration &+= 1
            engine.unloadNovaModel()
            loadedNovaModelID = nil
            attemptedNovaModelID = nil
            novaFallbackFromID = nil
            novaState = .idle
            armNovaRetry(reason: "voiceYield")
        }
    }

    func didReceiveMemoryWarning() {
        pendingDeferColdLocalLoad = false
        deferredLocalLoadWorkItem?.cancel()
        deferredLocalLoadWorkItem = nil
        localLoader.didReceiveMemoryWarning(engine: engine)
        let novaWasActive = novaState == .loading || (engine?.isNovaLoaded == true)
        novaGeneration &+= 1
        if let engine, engine.isNovaLoaded {
            engine.unloadNovaModel()
        }
        loadedNovaModelID = nil
        attemptedNovaModelID = nil
        novaFallbackFromID = nil
        if settings.aiMode == .nova, novaWasActive {
            // 内存警告时立刻卸载，但不再「本次显示期彻底关掉」：等余量恢复后由下一次按键自动重试。
            clearNovaRetryState()
            novaState = .idle
            armNovaRetry(reason: "memoryWarning")
            statusChanged()
        } else {
            let wasActive = novaState != .idle
            novaState = .idle
            if wasActive { statusChanged() }
        }
    }

    /// 空格键左上角角标：当前实际在用的模型短名（Qwen / GPT-2 / Lite）。
    /// AI 关闭时不显示；Apple 端侧模型不属于这三个，只有它回退到本地模型时才显示 Qwen。
    ///
    /// Nova 模式下**没加载成功也要显示**：以前只有 `novaState == .loaded` 才画角标，
    /// 模型没起来时左上角一片空白，和「AI 没开」看起来完全一样，只能去翻 2 秒就消失的状态行。
    /// 现在失败态显示 `Lite⚠内存` / `Lite⚠加载` / `Lite⚠缺文件`，加载中显示 `Lite…`，
    /// 一眼就能看出是哪种原因（完整原因仍看状态行与 trace.log）。
    var activeModelBadge: String? {
        switch settings.aiMode {
        case .cloud: return cloudChooser == nil ? nil : "云端"
        case .off:
            return nil
        case .apple:
            // Apple 端侧模型不是这三个短名之一；它回退到本地模型时才显示 Qwen
            switch appleRoute {
            case .localFallback:
                return localLoader.state == .loaded ? "Qwen" : nil
            default:
                return nil
            }
        case .local:
            return localLoader.state == .loaded ? "Qwen" : nil
        case .nova:
            // Swift 的 novaState 只是调度状态；空格角标必须反映 Rust 侧真的驻留了模型。
            // 之前后端已被卸掉（内存 30MiB 那种情况）角标仍写 GPT-2，误导排查。
            if novaState == .loaded, let engine, engine.isNovaLoaded {
                let id = loadedNovaModelID ?? attemptedNovaModelID
                let base = NovaModel.find(id)?.badgeShortName
                    ?? NovaModel.resolved(preferenceID: settings.novaModelID).badgeShortName
                // 空格角标必须短，但要一眼看出是不是降级以及卡在哪条后端路径。
                guard let mark = novaFallbackMark else { return base }
                return base + "⚠" + mark
            }
            let name = (NovaModel.find(attemptedNovaModelID)
                ?? NovaModel.resolved(preferenceID: settings.novaModelID)).badgeShortName
            switch novaState {
            case .loading: return name + "…"
            case .failed: return name + "⚠加载"
            case .skippedLowMemory: return name + "⚠内存"
            case .missing: return name + "⚠缺文件"
            // Swift 记着已加载、引擎里却没有模型：后端被内存警告或 Jetsam 收走了
            case .loaded: return name + "⚠掉线"
            case .idle: return novaRetryNotBefore != nil ? name + "⚠恢复中" : nil
            }
        }
    }

    /// 给用户看的一句话状态。Apple 模式按 apply() 时定下的路线写，不实时读 Apple 端侧模型的可用性
    var statusText: String {
        switch settings.aiMode {
        case .cloud: return cloudChooser == nil ? "请检查完全访问和云端配置" : "AI 选词 · 云端模型"
        case .off:
            return "AI 选词已关闭"
        case .apple:
            switch appleRoute {
            case .probing:
                return "AI 选词准备中…"
            case .apple:
                return "AI 选词 · Apple 端侧模型"
            case .localFallback:
                switch localLoader.state {
                case .loaded: return "AI 选词 · 本地模型（Apple 端侧模型不可用）"
                case .loading: return "Apple 端侧模型不可用，正在加载本地模型…"
                case .idle where deferredLocalLoadWorkItem != nil:
                    return "Apple 端侧模型不可用，正在加载本地模型…"
                // 没下载、加载失败、内存不够没加载或被内存警告卸掉：实际只按词频和规则
                default: return "Apple 端侧模型不可用，按词频选词"
                }
            case .rules:
                return "Apple 端侧模型不可用，按词频选词"
            }
        case .local:
            switch localLoader.state {
            case .loaded: return "AI 选词 · 本地模型"
            case .loading: return "正在加载本地模型…"
            case .missing: return "本地模型还没下载，请在 App 里下载"
            case .failed: return "本地模型加载失败"
            case .skippedLowMemory: return "内存不足，本地模型没有加载"
            case .unloadedForMemory: return "内存紧张，本地模型已卸载"
            case .idle:
                return deferredLocalLoadWorkItem != nil ? "正在加载本地模型…" : "本地模型未加载"
            }
        case .nova:
            let preferred = novaChain(settings.novaModelID).first ?? .lite
            let active = NovaModel.find(loadedNovaModelID ?? attemptedNovaModelID) ?? preferred
            switch novaState {
            case .loaded:
                if active.id != preferred.id {
                    return "AI 选词 · \(active.shortTitle)（已从 \(preferred.tileTitle) 回退）\(Self.shortReason(novaFallbackReason))"
                }
                return "AI 选词 · \(active.shortTitle)（进程内）"
            case .loading: return "正在加载 \(active.shortTitle)…"
            case .missing: return "\(preferred.shortTitle) 模型未内置，AI 选词已关闭"
            case .failed:
                let reason = Self.shortReason(novaLastFailureReason ?? novaFallbackReason)
                return novaRetryNotBefore != nil
                    ? "\(active.shortTitle) 加载失败，正在恢复…\(reason)"
                    : "\(active.shortTitle) 加载失败，AI 选词已关闭\(reason)"
            case .skippedLowMemory:
                return novaRetryNotBefore != nil ? "内存不足，正在恢复…" : "内存不足，AI 选词已关闭"
            case .idle:
                if novaRetryNotBefore != nil { return "正在恢复 \(active.shortTitle)…" }
                if novaRetryCount >= 3 { return "内存紧张，\(active.shortTitle) 暂时停用" }
                return "\(preferred.shortTitle) 未加载"
            }
        }
    }

    /// 顶栏只显示需要注意的状态。正常加载完成不显示：模型名和内存读数都在空格键上。
    var topBarNotice: String? {
        switch settings.aiMode {
        case .cloud: return cloudChooser == nil ? "请检查完全访问和云端配置" : nil
        case .off:
            return nil
        case .apple:
            switch appleRoute {
            case .probing, .apple:
                return nil
            case .localFallback:
                switch localLoader.state {
                case .loaded:
                    return nil
                case .loading:
                    return "正在加载本地模型…"
                case .idle where deferredLocalLoadWorkItem != nil:
                    return "正在加载本地模型…"
                default:
                    return "Apple 智能不可用，按词频选词"
                }
            case .rules:
                return "Apple 智能不可用，按词频选词"
            }
        case .local:
            switch localLoader.state {
            case .loaded:
                return nil
            case .loading:
                return "正在加载本地模型…"
            case .missing:
                return "本地模型还没下载"
            case .failed:
                return "本地模型加载失败"
            case .skippedLowMemory:
                return "内存不足，本地模型未加载"
            case .unloadedForMemory:
                return "内存紧张，本地模型已卸载"
            case .idle:
                return deferredLocalLoadWorkItem != nil ? "正在加载本地模型…" : "本地模型未加载"
            }
        case .nova:
            switch novaState {
            case .loaded:
                let preferred = novaChain(settings.novaModelID).first ?? .lite
                let active = NovaModel.find(loadedNovaModelID ?? attemptedNovaModelID) ?? preferred
                guard active.id != preferred.id else { return nil }
                return "Nova 已回退\(Self.shortReason(novaFallbackReason))"
            case .loading:
                return "正在加载 Nova…"
            case .missing:
                return "Nova 模型未内置"
            case .failed:
                let reason = Self.shortReason(novaLastFailureReason ?? novaFallbackReason)
                return novaRetryNotBefore != nil ? "Nova 加载失败，正在恢复…\(reason)" : "Nova 加载失败\(reason)"
            case .skippedLowMemory:
                return novaRetryNotBefore != nil ? "内存不足，正在恢复…" : "内存不足，Nova 未加载"
            case .idle:
                if novaRetryNotBefore != nil { return "正在恢复 Nova…" }
                if novaRetryCount >= 3 { return "内存紧张，Nova 暂时停用" }
                return "Nova 未加载"
            }
        }
    }

    /// 空格角标上的短标记：一眼区分是内存门槛、加载失败还是文件缺失。
    private static func badgeMark(for failure: NovaAttemptFailure, detail: String) -> String {
        if failure == .lowMemory { return "内存" }
        if failure == .missing { return "缺文件" }
        if detail.contains("tree_lm") { return "树" }
        if detail.contains("llama.cpp") { return "llama" }
        return "加载"
    }

    /// 供快捷设置提示条点击复制的完整错误文本。
    var novaFailureCopyText: String? {
        novaLastLoadError ?? novaFallbackReason
    }

    /// 状态栏里只放一小段失败原因，避免把整行撑爆；完整原因仍在 trace.log。
    private static func shortReason(_ reason: String?) -> String {
        guard let reason, !reason.isEmpty else { return "" }
        let oneLine = reason.replacingOccurrences(of: "\n", with: " ")
        // 提示位只放短摘要，完整原文点一下复制到剪贴板。
        let short = oneLine.count > 90 ? String(oneLine.prefix(90)) + "…（点按复制）" : oneLine
        return " [\(short)]"
    }

    private func statusChanged() {
        onStatusChange?(statusText)
    }
}
