import Foundation
import os

/// 协调同一键盘扩展进程内多个 `KeyboardViewController` 的本地模型驻留。
///
/// iOS 会为不同宿主应用在同一个键盘扩展进程（共享一个内存上限）里同时保留多个 `KeyboardViewController`：
/// 例如先在「AI 拼音」App 的「试一试」框里加载了模型，再切到搜索 / 微信 / 浏览器时，系统会在同一进程里
/// 新建第二个控制器，而前一个控制器尚未销毁。若各自独立判断剩余内存、各自加载模型，第二个控制器就会因为前一个占着内存
/// 而误判「内存不足，本地模型没有加载」。
///
/// 同进程的所有控制器共用这里的串行队列与登记表（状态只在主线程读写）：
/// - 新控制器请求同一个模型时，先复用进程内已加载的模型实例（零额外内存、毫秒内完成），再从旧控制器卸下引用；
/// - 新控制器请求别的模型、关闭本地模型或收到内存警告时，先把旧控制器的模型一并卸掉，再测内存或加载。
final class LocalModelCoordinator {
    /// 收到非 critical 的系统内存压力或 UIKit 内存警告时，只要键盘进程自身剩余可用内存不低于此余量，
    /// 仅做软裁剪（释放推理上下文与空闲堆页），保留已加载模型，避免被其他 App 引发的系统级压力误伤。
    /// 裁掉的部分下次按键会再建起来，用量不会超过现在，所以不必留很多：上限低的手机带着模型打字时可能只剩 20–30 MB，
    /// 定高了，别的 App 一紧张模型就被卸掉。键盘自己快到上限时另有信号（用到 80% 时的 critical，见 `ProcessMemory`）
    static let keepModelHeadroomBytes: UInt64 = 16 * 1024 * 1024

    static let shared: LocalModelCoordinator = {
        let coordinator = LocalModelCoordinator(
            queue: DispatchQueue(label: "com.zengji.aipinyin.local-model", qos: .utility),
            trimContext: { RustEngine.trimLocalModelContext() },
            releaseCaches: { RustEngine.releaseMemoryCaches() },
            isModelCached: { RustEngine.isLocalModelCached(at: $0) },
            availableMemory: LocalModelLoader.systemAvailableMemory
        )
        coordinator.installMemoryPressureMonitor()
        return coordinator
    }()

    let queue: DispatchQueue
    private let trimContext: () -> Void
    private let releaseCaches: () -> Void
    private let isModelCached: (URL?) -> Bool
    private let availableMemory: () -> UInt64
    private var memoryPressureSource: DispatchSourceMemoryPressure?
    private var visibleControllers: Set<ObjectIdentifier> = []

    private final class Entry {
        weak var loader: LocalModelLoader?
        weak var engine: IMEEngine?

        init(loader: LocalModelLoader, engine: IMEEngine) {
            self.loader = loader
            self.engine = engine
        }
    }

    private var entries: [Entry] = []

    init(queue: DispatchQueue = DispatchQueue(label: "com.zengji.aipinyin.local-model", qos: .utility),
         trimContext: @escaping () -> Void = {},
         releaseCaches: @escaping () -> Void = {},
         isModelCached: @escaping (URL?) -> Bool = { _ in false },
         availableMemory: @escaping () -> UInt64 = LocalModelLoader.systemAvailableMemory) {
        self.queue = queue
        self.trimContext = trimContext
        self.releaseCaches = releaseCaches
        self.isModelCached = isModelCached
        self.availableMemory = availableMemory
    }

    deinit {
        memoryPressureSource?.cancel()
    }

    private func installMemoryPressureMonitor() {
        let source = DispatchSource.makeMemoryPressureSource(eventMask: [.warning, .critical], queue: .main)
        memoryPressureSource = source
        source.setEventHandler { [weak self] in
            let event = self?.memoryPressureSource?.data ?? .warning
            self?.handleMemoryPressure(critical: event.contains(.critical))
        }
        source.resume()
    }

    /// 某个键盘控制器即将出现或恢复显示
    func controllerWillAppear(_ id: ObjectIdentifier) {
        visibleControllers.insert(id)
    }

    /// 某个键盘控制器消失或宿主切后台。进程内已无可见键盘时，立刻（不用定时器：扩展进程收起后很快就被挂起，
    /// 延迟任务会拖到下次呼出时才执行）在模型队列上只释放推理上下文（KV 缓存与计算缓冲），保留模型本体：
    /// - 挂起期间常驻内存只剩模型本体（真机实测 Qwen2.5 模型本体仅占约 10 MiB）；
    /// - 即使约 1 秒后系统销毁了该控制器，Rust 层 `SHARED_LLM` 仍保留模型本体，下次呼出新控制器几毫秒内即可直接复用；
    /// - 真正卸载整个模型只在系统内存警告 / 内存压力、关闭本地模型或更换模型时发生。
    func controllerDidDisappear(_ id: ObjectIdentifier) {
        guard visibleControllers.remove(id) != nil, visibleControllers.isEmpty else { return }
        let trim = trimContext
        queue.async {
            let start = KeyboardTrace.now
            trim()
            KeyboardTrace.event("model.contextTrimmed", "\(KeyboardTrace.ms(since: start))ms")
        }
    }

    /// 软裁剪：释放推理 KV 上下文并归还空闲分配器页（保留已加载模型，不改变加载器状态）
    func softTrim() {
        let trim = trimContext
        let release = releaseCaches
        queue.async {
            let start = KeyboardTrace.now
            trim()
            release()
            KeyboardTrace.event("model.softTrimmed", "\(KeyboardTrace.ms(since: start))ms")
        }
    }

    /// 系统内存压力分级处理：非 critical 且键盘进程剩余可用内存不低于 `keepModelHeadroomBytes` 时仅做软裁剪；
    /// 仅在 critical（系统全局告急，或键盘自己用到了上限的 80%）或键盘进程自身余量不足时才整体硬卸载。
    func handleMemoryPressure(critical: Bool) {
        let avail = availableMemory()
        if !critical && avail >= Self.keepModelHeadroomBytes {
            KeyboardTrace.event("memory.pressure.soft", "avail=\(avail >> 20)")
            softTrim()
            return
        }
        evictAllForMemoryWarning()
    }

    /// UIKit `didReceiveMemoryWarning()` 在 `AIController` 尚未创建时的入口（按非 critical 内存压力处理）
    func handleUIKitMemoryWarning() {
        handleMemoryPressure(critical: false)
    }

    /// 内存真正紧张或收到 critical 内存压力信号时，无条件卸掉进程内全部本地模型并清空共享缓存
    func evictAllForMemoryWarning() {
        let engines = evictPeersForMemoryWarning(excluding: nil, keepingEngine: nil)
        KeyboardTrace.event("memory.pressure", "unloading=\(engines.count)")
        let release = releaseCaches
        queue.async {
            for engine in engines where engine.isLocalModelLoaded {
                engine.unloadLocalModel()
            }
            release()
        }
    }

    /// 为语音识别（如本地 SenseVoice 或低余量系统语音）等重内存临时任务**同步**腾出进程内全部本地模型与推理缓存：
    /// - 各加载器回到 `.idle`（不标为 `.unloadedForMemory`，无 8 秒冷却、不扣重试配额、不显示「内存紧张」告警）；
    /// - 在串行模型队列上同步完成卸载与 `releaseCaches()`，确保调用方紧接着读到的 `os_proc_available_memory()` 是释放后的真实余量，且两份重模型绝不重叠驻留。
    func yieldAllForTemporaryTask(including extraEngine: IMEEngine? = nil) {
        var engines = evictPeers(excluding: nil, keepingEngine: nil)
        if let extraEngine,
           extraEngine.isLocalModelLoaded,
           !engines.contains(where: { $0 === extraEngine }) {
            engines.append(extraEngine)
        }
        let hasCached = isModelCached(nil)
        guard !engines.isEmpty || hasCached else { return }
        KeyboardTrace.event("model.yieldForTask", "engines=\(engines.count) cached=\(hasCached)")
        let release = releaseCaches
        queue.sync {
            for engine in engines where engine.isLocalModelLoaded {
                engine.unloadLocalModel()
            }
            release()
        }
    }

    func hasResidentModel(url: URL) -> Bool {
        if isModelCached(url) {
            return true
        }
        let targetURL = url.standardizedFileURL
        return entries.contains { entry in
            guard let loader = entry.loader,
                  loader.state == .loading || loader.state == .loaded,
                  loader.loadedURL?.standardizedFileURL == targetURL else { return false }
            return entry.engine?.isLocalModelLoaded == true
        }
    }

    func hasAnyCachedModel() -> Bool {
        isModelCached(nil)
    }

    func register(loader: LocalModelLoader, engine: IMEEngine) {
        entries.removeAll { $0.loader == nil && $0.engine == nil }
        if let existing = entries.first(where: { $0.loader === loader }) {
            existing.engine = engine
        } else {
            entries.append(Entry(loader: loader, engine: engine))
        }
    }

    struct Claim {
        var peerEngines: [IMEEngine] = []
        var sameModelResident = false
        var hadDifferentCachedModel = false
    }

    /// 为当前控制器接管本地模型：直接以 Rust 层 `SHARED_LLM` 与同进程活跃引擎的真实状态为准，不维护易失真的镜像字段
    func claimForLoad(by requester: LocalModelLoader, engine: IMEEngine, url: URL) -> Claim {
        register(loader: requester, engine: engine)
        var peerEngines: [IMEEngine] = []
        let targetURL = url.standardizedFileURL
        let cachedExact = isModelCached(url)
        var sameModelResident = cachedExact
        let hadDifferentCachedModel = !cachedExact && isModelCached(nil)
        for entry in entries where entry.loader !== requester {
            let otherLoader = entry.loader
            let otherActive = otherLoader?.state == .loading || otherLoader?.state == .loaded
            if otherActive,
               otherLoader?.loadedURL?.standardizedFileURL == targetURL,
               entry.engine?.isLocalModelLoaded == true {
                sameModelResident = true
            }
            if otherActive {
                otherLoader?.yieldToPeer()
            }
            if let otherEngine = entry.engine,
               otherEngine !== engine,
               (otherActive || otherEngine.isLocalModelLoaded),
               !peerEngines.contains(where: { $0 === otherEngine }) {
                peerEngines.append(otherEngine)
            }
        }
        return Claim(
            peerEngines: peerEngines,
            sameModelResident: sameModelResident,
            hadDifferentCachedModel: hadDifferentCachedModel
        )
    }

    /// 关闭本地模型时，把同进程其他控制器上的本地模型一并卸掉
    func evictPeers(excluding requester: LocalModelLoader?, keepingEngine: IMEEngine? = nil) -> [IMEEngine] {
        entries.removeAll { $0.loader == nil && $0.engine == nil }
        var peerEngines: [IMEEngine] = []
        for entry in entries where entry.loader !== requester {
            let otherLoader = entry.loader
            let otherActive = otherLoader?.state == .loading || otherLoader?.state == .loaded
            if otherActive {
                otherLoader?.yieldToPeer()
            }
            if let otherEngine = entry.engine,
               otherEngine !== keepingEngine,
               (otherActive || otherEngine.isLocalModelLoaded),
               !peerEngines.contains(where: { $0 === otherEngine }) {
                peerEngines.append(otherEngine)
            }
        }
        return peerEngines
    }

    /// 收到系统内存警告时，把同进程其他控制器上的本地模型一并卸掉，并把原持有者标成 .unloadedForMemory
    func evictPeersForMemoryWarning(excluding requester: LocalModelLoader?, keepingEngine: IMEEngine? = nil) -> [IMEEngine] {
        entries.removeAll { $0.loader == nil && $0.engine == nil }
        var peerEngines: [IMEEngine] = []
        for entry in entries where entry.loader !== requester {
            let otherLoader = entry.loader
            let otherActive = otherLoader?.state == .loading || otherLoader?.state == .loaded
            if otherActive {
                otherLoader?.markUnloadedForMemory()
            }
            if let otherEngine = entry.engine,
               otherEngine !== keepingEngine,
               (otherActive || otherEngine.isLocalModelLoaded),
               !peerEngines.contains(where: { $0 === otherEngine }) {
                peerEngines.append(otherEngine)
            }
        }
        return peerEngines
    }

    fileprivate func releaseProcessCaches() {
        releaseCaches()
    }
}

/// 本地 GGUF 模型（llama.cpp，在键盘进程内用 mmap 从 App Group 只读加载）的装载与卸载。
///
/// 键盘扩展用的内存有上限（iPhone 16 Pro Max 是 177MB），超过就会被系统杀掉，所以：
/// - 只在首帧之后、后台队列里加载；
/// - 加载以后打字时的总用量会超过上限的 80%，就不加载（`ProcessMemory.hasRoom`）；
/// - 换模型或跨控制器接力时，在串行队列上复用同一模型或先卸掉旧模型，再量内存：
///   两份模型不会同时驻留，也不会因为旧模型还占着内存而误报「内存不足」；
/// - 收到内存警告或系统级内存压力时按进程实际可用内存分级处理：余量充足时仅裁剪推理上下文并归还空闲页，
///   仅在余量低于阈值或 critical 压力时才硬卸载；硬卸载后冷却 8 秒、余量重新充裕时允许在本次显示期间有限次自动恢复；
/// - 卸载和硬内存警告只要引擎里真有模型就会卸，不看自己记的状态（加载失败等情况下也不会把模型留在引擎里）。
/// 状态只在主线程读写；加载、卸载在同一个串行队列上排队，先后顺序有保证。
final class LocalModelLoader {
    /// 目录外的模型文件不知道要用多少内存，按目录里最大的算
    static let unknownModelResidentBytes: UInt64 = 78 * 1024 * 1024
    /// 因内存紧张硬卸载后的最短冷却时间（秒），避免内存抖动期反复装卸
    static let memoryRetryCooldown: TimeInterval = 8
    /// 同一次键盘显示期间，因内存硬卸载后最多自动恢复的次数
    static let maxMemoryRetriesPerAppearance = 2
    /// 内存硬卸载后自动恢复时，在平常的加载条件之外还要多出的余量：说明确实又腾出了内存，免得来回装卸
    static let memoryRetryMarginBytes: UInt64 = 4 * 1024 * 1024

    /// 键盘带着这个模型文件打字时的总内存
    static func residentBytes(for url: URL) -> UInt64 {
        let name = url.lastPathComponent
        guard let model = ModelCatalog.model(forFile: name) else { return unknownModelResidentBytes }
        return UInt64(model.residentMiB(forFile: name)) * 1024 * 1024
    }

    /// 说话时能不能留着已经加载的模型，边说边整理
    func hasRoomWhileSpeaking() -> Bool {
        guard let name = loadedURL?.lastPathComponent, let model = ModelCatalog.model(forFile: name) else { return true }
        return memory().hasRoom(
            forSpeakingWith: UInt64(model.voicePolishMiB(forFile: name)) * 1024 * 1024,
            modelUsing: UInt64(model.residentMiB(forFile: name)) * 1024 * 1024
        )
    }

    enum State: Equatable {
        case idle
        /// 设置里选的模型还没下载
        case missing
        case loading
        case loaded
        case failed
        /// 剩余内存不够，没有加载
        case skippedLowMemory
        /// 因内存警告卸载
        case unloadedForMemory
    }

    private(set) var state: State = .idle {
        didSet { if state != oldValue { onStateChange?(state) } }
    }
    var onStateChange: ((State) -> Void)?

    private let coordinator: LocalModelCoordinator?
    private let queue: DispatchQueue
    private let memory: () -> ProcessMemory
    private let fileExists: (URL) -> Bool
    private let now: () -> TimeInterval
    private(set) var loadedURL: URL?
    /// 每次加载 / 卸载加一，过期的加载结果据此丢弃
    private var generation = 0
    /// 最近一次因内存紧张硬卸载的时刻（单调时钟秒）
    private var unloadedForMemoryAt: TimeInterval?
    /// 本次键盘显示期间已执行的内存卸载后自动恢复次数
    private var memoryRetriesThisAppearance = 0

    init(coordinator: LocalModelCoordinator? = nil,
         queue: DispatchQueue? = nil,
         memory: @escaping () -> ProcessMemory = ProcessMemory.current,
         fileExists: @escaping (URL) -> Bool = { FileManager.default.fileExists(atPath: $0.path) },
         now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) {
        self.coordinator = coordinator
        self.queue = queue ?? coordinator?.queue ?? DispatchQueue(label: "com.zengji.aipinyin.local-model", qos: .utility)
        self.memory = memory
        self.fileExists = fileExists
        self.now = now
    }

    /// 进程内是否已经常驻同一个本地模型（本引擎已加载/加载中，或同进程其他控制器已加载可零耗时复用）
    func hasResidentModel(at url: URL, engine: IMEEngine) -> Bool {
        let target = url.standardizedFileURL
        if (state == .loading || state == .loaded), loadedURL?.standardizedFileURL == target {
            return true
        }
        return coordinator?.hasResidentModel(url: target) ?? false
    }

    func hasModelFile(at url: URL) -> Bool {
        fileExists(url)
    }

    /// 离系统的内存上限还有多少
    static func systemAvailableMemory() -> UInt64 {
        ProcessMemory.current().available
    }

    /// 键盘重新出现：清掉上次内存警告或内存不足的记录，允许再试
    func keyboardWillAppear() {
        memoryRetriesThisAppearance = 0
        unloadedForMemoryAt = nil
        if state == .unloadedForMemory || state == .skippedLowMemory { state = .idle }
    }

    /// 让位给同进程里刚激活的另一个控制器：清掉本控制器的加载记录，切回原宿主应用时再按需接回
    fileprivate func yieldToPeer() {
        generation += 1
        loadedURL = nil
        if state == .loading || state == .loaded {
            state = .idle
        }
    }

    /// 系统内存警告由同进程其他控制器先收到并触发统一卸载时，把原本持有模型的控制器也记成 .unloadedForMemory
    fileprivate func markUnloadedForMemory() {
        generation += 1
        loadedURL = nil
        unloadedForMemoryAt = now()
        state = .unloadedForMemory
    }

    /// 因内存紧张硬卸载后，经过冷却期且剩余内存已重新充裕时，允许在本次显示期间有限次自动恢复
    func canRetryAfterMemoryUnload(url: URL?) -> Bool {
        guard state == .unloadedForMemory,
              let url,
              fileExists(url),
              let unloadedAt = unloadedForMemoryAt,
              now() - unloadedAt >= Self.memoryRetryCooldown,
              memoryRetriesThisAppearance < Self.maxMemoryRetriesPerAppearance else {
            return false
        }
        return memory().hasRoom(forModelUsing: Self.residentBytes(for: url), spare: Self.memoryRetryMarginBytes)
    }

    /// 因内存紧张卸掉以后，这次显示期间还会不会自动恢复。内存上限低的手机，界面缓存全退掉也不够再装一次
    func willRetryAfterMemoryUnload(url: URL?) -> Bool {
        guard state == .unloadedForMemory, let url,
              memoryRetriesThisAppearance < Self.maxMemoryRetriesPerAppearance else { return false }
        return memory().allows(Self.residentBytes(for: url) + Self.memoryRetryMarginBytes)
    }

    func retryAfterMemoryUnload(_ url: URL?, into engine: IMEEngine) {
        guard canRetryAfterMemoryUnload(url: url) else { return }
        memoryRetriesThisAppearance += 1
        KeyboardTrace.event("model.memoryRetry", "attempt=\(memoryRetriesThisAppearance)")
        unloadedForMemoryAt = nil
        state = .idle
        load(url, into: engine)
    }

    /// 上次因为内存不够没有加载（例如语音刚说完，识别用的内存还没退干净）：按键时再看一眼，够了就加载
    func retryAfterLowMemorySkip(_ url: URL?, into engine: IMEEngine) {
        guard state == .skippedLowMemory, let url,
              memory().hasRoom(forModelUsing: Self.residentBytes(for: url)) else { return }
        load(url, into: engine)
    }

    private enum Outcome {
        case loaded, failed, lowMemory
    }

    /// 按需加载。url 为 nil 表示设置里还没选模型
    func load(_ url: URL?, into engine: IMEEngine) {
        guard state != .unloadedForMemory else { return }
        if state == .loading || state == .loaded, loadedURL?.standardizedFileURL == url?.standardizedFileURL {
            coordinator?.register(loader: self, engine: engine)
            return
        }
        guard let url, fileExists(url) else {
            unload(into: engine)
            state = .missing
            return
        }
        let claim = coordinator?.claimForLoad(by: self, engine: engine, url: url) ?? .init()
        let resident = Self.residentBytes(for: url)
        let memory = self.memory
        let hasRoom = { memory().hasRoom(forModelUsing: resident) }
        // 引擎、同进程其他控制器以及进程级 SHARED_LLM 里都没有常驻模型时，现在量到的就是加载前的内存：不够就直接报
        if state != .loading,
           !engine.isLocalModelLoaded,
           !claim.sameModelResident,
           !claim.hadDifferentCachedModel,
           claim.peerEngines.isEmpty,
           !hasRoom() {
            KeyboardTrace.event("model.skippedLowMemory", "model=\(url.lastPathComponent) resident=\(resident >> 20)")
            state = .skippedLowMemory
            return
        }
        generation += 1
        let current = generation
        loadedURL = url
        state = .loading
        let peerEngines = claim.peerEngines
        let sameModelResident = claim.sameModelResident
        let hadDifferentCachedModel = claim.hadDifferentCachedModel
        let coordinator = self.coordinator
        let modelName = url.lastPathComponent
        KeyboardTrace.event("model.loadQueued", "model=\(modelName) reuse=\(sameModelResident)")
        queue.async { [weak self, weak engine] in
            let start = KeyboardTrace.now
            let outcome: Outcome
            if let engine {
                if sameModelResident {
                    // 同进程旧控制器或进程级 SHARED_LLM 已常驻同一模型：直接装到新引擎上（零额外物理内存），再卸掉旧引擎引用
                    if engine.isLocalModelLoaded { engine.unloadLocalModel() }
                    let reused = (try? engine.loadLocalModel(at: url)) != nil
                    for peer in peerEngines where peer.isLocalModelLoaded { peer.unloadLocalModel() }
                    if reused {
                        outcome = .loaded
                    } else if !hasRoom() {
                        outcome = .lowMemory
                    } else {
                        outcome = (try? engine.loadLocalModel(at: url)) != nil ? .loaded : .failed
                    }
                } else {
                    // 换模型或首次加载：先卸掉旧的（含同进程其他控制器的旧模型及残留进程缓存）再量内存
                    for peer in peerEngines where peer.isLocalModelLoaded { peer.unloadLocalModel() }
                    if engine.isLocalModelLoaded { engine.unloadLocalModel() }
                    if hadDifferentCachedModel {
                        coordinator?.releaseProcessCaches()
                    }
                    if !hasRoom() {
                        outcome = .lowMemory
                    } else {
                        // 失败时引擎里不会留着模型（引擎先卸载旧的再加载）
                        outcome = (try? engine.loadLocalModel(at: url)) != nil ? .loaded : .failed
                    }
                }
            } else {
                for peer in peerEngines where peer.isLocalModelLoaded { peer.unloadLocalModel() }
                outcome = .failed
            }
            KeyboardTrace.event("model.loadFinished", "model=\(modelName) outcome=\(outcome) \(KeyboardTrace.ms(since: start))ms")
            DispatchQueue.main.async {
                guard let self, self.generation == current else { return }
                switch outcome {
                case .loaded:
                    self.state = .loaded
                case .failed:
                    self.loadedURL = nil
                    self.state = .failed
                case .lowMemory:
                    self.loadedURL = nil
                    self.state = .skippedLowMemory
                }
            }
        }
    }

    /// 换了引擎（词库换了）：加载记录作废，排着的加载结果也丢掉，新引擎接上时 load 会重新加载。
    /// 旧引擎上有模型（或正在加载）时，在串行队列上先把它卸掉：这个块强引用着旧引擎，卸完才放手。
    /// 之后排进来的新引擎的加载在它后面，量到的是卸掉以后的内存，两份模型不会同时驻留
    func engineReplaced(old: IMEEngine?) {
        let active = state == .loading || state == .loaded
        generation += 1
        loadedURL = nil
        if let old, active || old.isLocalModelLoaded {
            queue.async { old.unloadLocalModel() }
        }
        if active { state = .idle }
    }

    /// 设置里关掉了本地模型（或换成了别的 AI 模式）：连同已销毁控制器留在 SHARED_LLM 里的缓存一并清空
    func unload(into engine: IMEEngine) {
        coordinator?.register(loader: self, engine: engine)
        let peerEngines = coordinator?.evictPeers(excluding: self, keepingEngine: engine) ?? []
        let active = state == .loading || state == .loaded
        let hasSharedCache = coordinator?.hasAnyCachedModel() ?? false
        guard active || engine.isLocalModelLoaded || !peerEngines.isEmpty || hasSharedCache else { return }
        enqueueUnload(engine, extraEngines: peerEngines, releaseCaches: hasSharedCache)
        if active { state = .idle }
    }

    /// 临时同步让出本地模型给语音识别等重内存任务（回到 `.idle`，任务结束后由 `restoreLocalModelIfYielded` 立即恢复，无冷却延迟）
    func yieldForTemporaryTask(engine: IMEEngine?) {
        if let engine {
            coordinator?.register(loader: self, engine: engine)
        }
        // 正在加载的也要让出来：引擎这时还说没有模型，要按加载器的状态判断，所以不能先把状态清掉。
        // 卸载排在加载后面，这里会等它装完（冷加载多半 0.1–0.5 秒）
        let active = state == .loading || state == .loaded
        if let coordinator {
            coordinator.yieldAllForTemporaryTask(including: engine)
        } else if let engine, active || engine.isLocalModelLoaded {
            queue.sync {
                engine.unloadLocalModel()
                RustEngine.releaseMemoryCaches()
            }
        }
        yieldToPeer()
    }

    /// 内存警告：若进程可用余量仍不低于 `keepModelHeadroomBytes`，仅做软裁剪并保留已加载模型；
    /// 余量不足时立刻卸载（即便本控制器 engine 尚未创建，也要卸掉同进程其他控制器和静态缓存）
    func didReceiveMemoryWarning(engine: IMEEngine?) {
        let avail = memory().available
        if avail >= LocalModelCoordinator.keepModelHeadroomBytes {
            KeyboardTrace.event("memory.warning.soft", "avail=\(avail >> 20) state=\(state)")
            coordinator?.softTrim()
            return
        }
        KeyboardTrace.event("memory.warning", "avail=\(avail >> 20) state=\(state)")
        if let engine {
            coordinator?.register(loader: self, engine: engine)
        }
        let peerEngines = coordinator?.evictPeersForMemoryWarning(excluding: self, keepingEngine: engine) ?? []
        let selfHasModel = state == .loading || state == .loaded || (engine?.isLocalModelLoaded == true)
        if selfHasModel || !peerEngines.isEmpty {
            enqueueUnload(engine, extraEngines: peerEngines, releaseCaches: true)
            if selfHasModel {
                unloadedForMemoryAt = now()
                state = .unloadedForMemory
            }
        } else if let coordinator {
            queue.async { coordinator.releaseProcessCaches() }
        }
    }

    private func enqueueUnload(_ engine: IMEEngine?, extraEngines: [IMEEngine] = [], releaseCaches: Bool = false) {
        generation += 1
        loadedURL = nil
        let coordinator = self.coordinator
        // 和加载排在同一个队列上：正在加载的话，等它加载完再卸载
        queue.async { [weak engine] in
            for peer in extraEngines where peer.isLocalModelLoaded {
                peer.unloadLocalModel()
            }
            engine?.unloadLocalModel()
            if releaseCaches {
                coordinator?.releaseProcessCaches()
            }
        }
    }
}
