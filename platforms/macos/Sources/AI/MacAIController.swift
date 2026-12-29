import Foundation

/// 统一管理 macOS 端的四种 AI 选词后端（仅规则 / 本地 GGUF / Apple 智能 / Ollama 及云端 API）。
/// 所有耗时操作（模型加载、网络请求、Apple 智能推理）均异步执行，绝不阻塞键盘主线程。
@MainActor
final class MacAIController: ObservableObject {
    @Published private(set) var statusText: String = "仅规则引擎"
    @Published private(set) var appleAvailability: MacAppleChoiceModel.Availability = .unavailable("检测中…")
    @Published private(set) var loadedLocalModelID: String?

    private weak var engine: MacRustEngine?
    private let paths: AppPaths
    private let probeAppleAvailability: @Sendable () -> MacAppleChoiceModel.Availability
    private var activeChooser: MacChoiceModel?
    private var activeDebounceSeconds: TimeInterval = 0.12
    private var activeTimeoutSeconds: TimeInterval = 2.0

    private struct RunningChoice {
        let id: UInt64
        let work: Task<Void, Never>
        let timer: Task<Void, Never>
    }

    private var runningChoice: RunningChoice?
    private var cancelledAhead: UInt64?
    private var localLoadGeneration: UInt64 = 0
    private var availabilityGeneration: UInt64 = 0
    private var appleProbeGeneration: UInt64 = 0
    private var appleProbeTask: Task<Void, Never>?
    private var currentSettings: MacSettings = MacSettings()

    init(
        paths: AppPaths = .shared,
        probeAppleAvailability: @escaping @Sendable () -> MacAppleChoiceModel.Availability = { MacAppleChoiceModel.probeAvailability() }
    ) {
        self.paths = paths
        self.probeAppleAvailability = probeAppleAvailability
        refreshAppleAvailability()
    }

    func refreshAppleAvailability() {
        availabilityGeneration &+= 1
        let gen = availabilityGeneration
        let probe = probeAppleAvailability
        Task { @MainActor [weak self] in
            let status = await Task.detached(priority: .utility) {
                probe()
            }.value
            guard let self, self.availabilityGeneration == gen else { return }
            self.appleAvailability = status
        }
    }

    func attach(engine: MacRustEngine, settings: MacSettings) {
        cancelRunningChoice(deliverNil: false)
        cancelAppleProbe()
        self.engine = engine
        self.loadedLocalModelID = nil
        apply(settings: settings)
    }

    func apply(settings: MacSettings) {
        currentSettings = settings
        guard let engine else {
            if settings.aiMode == .apple {
                refreshAppleAvailability()
            }
            return
        }

        switch settings.aiMode {
        case .off:
            cancelAppleProbe()
            uninstallChooser(on: engine)
            unloadLocalModel(on: engine)
            statusText = "仅规则引擎（< 0.5 ms）"

        case .local:
            cancelAppleProbe()
            uninstallChooser(on: engine)
            guard MacRustEngine.supportsLocalLLM else {
                statusText = "当前构建未启用 llama.cpp"
                return
            }
            guard let model = MacModelCatalog.find(settings.localModelID) ?? MacModelCatalog.all.first else {
                statusText = "未选择本地模型"
                return
            }
            let modelURL = model.localURL(in: paths.modelsDirectory)
            guard model.isDownloaded(in: paths.modelsDirectory) else {
                unloadLocalModel(on: engine)
                statusText = "请先下载 \(model.title)"
                return
            }
            if loadedLocalModelID == model.id && engine.isLLMLoaded {
                statusText = "已就绪：\(model.title)"
                return
            }
            localLoadGeneration &+= 1
            let gen = localLoadGeneration
            statusText = "正在加载 \(model.title)…"
            Task.detached(priority: .userInitiated) { [weak engine] in
                guard let engine else { return }
                let result: Result<Void, Error>
                do {
                    try engine.loadLLM(at: modelURL, threads: 0)
                    result = .success(())
                } catch {
                    result = .failure(error)
                }
                await MainActor.run { [weak self] in
                    guard let self, self.localLoadGeneration == gen else { return }
                    switch result {
                    case .success:
                        self.loadedLocalModelID = model.id
                        self.statusText = "已就绪：\(model.title)"
                    case .failure(let err):
                        self.loadedLocalModelID = nil
                        self.statusText = "加载失败：\(err.localizedDescription)"
                    }
                }
            }

        case .apple:
            unloadLocalModel(on: engine)
            cancelAppleProbe()
            let alreadyInstalled = (activeChooser is MacAppleChoiceModel) && appleAvailability.isAvailable
            if !alreadyInstalled {
                uninstallChooser(on: engine)
                statusText = "正在检测 Apple 智能…"
            }
            availabilityGeneration &+= 1
            let availGen = availabilityGeneration
            let gen = appleProbeGeneration
            let probe = probeAppleAvailability
            appleProbeTask = Task { @MainActor [weak self, weak engine] in
                let availability = await Task.detached(priority: .utility) {
                    probe()
                }.value
                guard let self else { return }
                if self.availabilityGeneration == availGen {
                    self.appleAvailability = availability
                }
                guard let engine,
                      self.engine === engine,
                      self.appleProbeGeneration == gen,
                      self.currentSettings.aiMode == .apple,
                      !Task.isCancelled else { return }
                self.appleProbeTask = nil
                guard availability.isAvailable else {
                    self.uninstallChooser(on: engine)
                    self.statusText = "Apple 智能不可用，已自动退回规则引擎"
                    return
                }
                if !(self.activeChooser is MacAppleChoiceModel) {
                    self.activeChooser = MacAppleChoiceModel()
                    self.activeDebounceSeconds = 0.12
                    self.activeTimeoutSeconds = 1.8
                    self.installChooser(on: engine)
                }
                self.statusText = "已就绪：Apple 端侧智能"
            }

        case .remote:
            cancelAppleProbe()
            unloadLocalModel(on: engine)
            let remote = settings.remoteAI
            let profile = remote.activeProfile
            if remote.provider.requiresAPIKey && profile.apiKey.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                uninstallChooser(on: engine)
                statusText = "请先填写 \(remote.provider.displayName) API Key"
                return
            }
            activeChooser = RemoteChoiceModel(config: remote)
            activeDebounceSeconds = 0.15
            activeTimeoutSeconds = max(1.0, Double(remote.timeoutMs) / 1000.0)
            installChooser(on: engine)
            statusText = "已就绪：\(remote.provider.displayName)（\(profile.model)）"
        }
    }

    func handleLocalModelRemoved(_ model: MacLocalModel) {
        if loadedLocalModelID == model.id, let engine {
            unloadLocalModel(on: engine)
            if currentSettings.aiMode == .local {
                statusText = "模型已删除，请重新下载或切换 AI 后端"
            }
        }
    }

    func cancelActiveWork() {
        cancelRunningChoice(deliverNil: true)
    }

    private func cancelAppleProbe() {
        appleProbeGeneration &+= 1
        appleProbeTask?.cancel()
        appleProbeTask = nil
    }

    private func unloadLocalModel(on engine: MacRustEngine) {
        localLoadGeneration &+= 1
        loadedLocalModelID = nil
        if engine.isLLMLoaded {
            engine.unloadLLM()
        }
    }

    private func installChooser(on engine: MacRustEngine) {
        engine.onChoiceRequest = { [weak self] request in
            Task { @MainActor [weak self] in
                self?.enqueueChoice(request)
            }
        }
        engine.onChoiceCancel = { [weak self] id in
            Task { @MainActor [weak self] in
                self?.cancelChoice(id: id)
            }
        }
    }

    private func uninstallChooser(on engine: MacRustEngine) {
        cancelRunningChoice(deliverNil: false)
        activeChooser = nil
        engine.onChoiceRequest = nil
        engine.onChoiceCancel = nil
    }

    private func enqueueChoice(_ request: MacChoiceRequest) {
        cancelRunningChoice(deliverNil: true)
        if request.id == cancelledAhead {
            cancelledAhead = nil
            return
        }
        guard let chooser = activeChooser, request.candidates.count >= 2 else {
            engine?.deliverChoice(id: request.id, text: nil)
            return
        }
        let id = request.id
        let delay = activeDebounceSeconds
        let timeout = activeTimeoutSeconds

        let work = Task { [weak self] in
            if delay > 0 {
                try? await Task.sleep(for: .seconds(delay))
                guard !Task.isCancelled else { return }
            }
            let answer: String?
            do {
                answer = try await chooser.choose(request)
            } catch {
                answer = nil
            }
            guard !Task.isCancelled else { return }
            let valid = answer.flatMap { request.candidates.contains($0) ? $0 : nil }
            self?.finishChoice(id: id, answer: valid)
        }

        let timer = Task { [weak self] in
            try? await Task.sleep(for: .seconds(timeout))
            guard !Task.isCancelled else { return }
            self?.finishChoice(id: id, answer: nil)
        }

        runningChoice = RunningChoice(id: id, work: work, timer: timer)
    }

    private func cancelRunningChoice(deliverNil: Bool) {
        guard let current = runningChoice else { return }
        runningChoice = nil
        current.work.cancel()
        current.timer.cancel()
        if deliverNil {
            engine?.deliverChoice(id: current.id, text: nil)
        }
    }

    private func cancelChoice(id: UInt64) {
        guard let current = runningChoice, current.id == id else {
            cancelledAhead = id
            return
        }
        runningChoice = nil
        current.work.cancel()
        current.timer.cancel()
    }

    private func finishChoice(id: UInt64, answer: String?) {
        guard let current = runningChoice, current.id == id else { return }
        runningChoice = nil
        current.work.cancel()
        current.timer.cancel()
        engine?.deliverChoice(id: id, text: answer)
    }
}
