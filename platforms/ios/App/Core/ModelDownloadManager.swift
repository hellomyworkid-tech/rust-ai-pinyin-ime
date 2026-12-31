import Foundation
import Combine
import Compression
import CryptoKit

/// 本地模型用的下载管理器
typealias ModelDownloadManager = DownloadManager<LocalModel>
/// 完整词库用的下载管理器（另一条后台下载会话、另一个目录）
typealias LexiconDownloadManager = DownloadManager<LexiconRelease>
/// 本地离线语音模型（SenseVoice）用的下载管理器
typealias VoiceASRDownloadManager = DownloadManager<VoiceASRModel>
/// 从几个镜像地址里挑一个能用的，第二个参数是文件应有的字节数
typealias MirrorChooser = @Sendable ([URL], Int64) async -> Result<URL, DownloadMirror.Unavailable>

/// 可下载文件（本地模型、完整词库）的下载状态机。下面说的「模型」「Models 目录」对词库同样适用，
/// 词库的目录是 App Group 里的 Lexicon。
///
/// 文件落地的规则（键盘用 mmap 直接读 Models 目录里的 fileName，所以不能让它看到没下完的文件）：
/// 1. 传输层把下好的文件放进 App 自己的暂存目录（stagingDirectory，排除在备份之外），名字是 <id>.download；
/// 2. 管理器核对大小，不等于目录里写的字节数就丢弃；目录里有 SHA-256 的，先把文件改名成 <id>.verify，
///    再在后台线程上核对内容，不一致也丢弃。传输层迟到或重复的完成事件（会删掉事件里的文件）、
///    下一次下载完成（会覆盖 <id>.download）都只碰 <id>.download，碰不到正在核对的文件。
///    核对期间状态是 .finishing，界面显示「正在校验文件」；同时向系统要一段后台时间，
///    免得 App 被后台下载唤醒、还没核对完就被挂起；
/// 3. 先挪到 Models/<fileName>.part，再改名成 Models/<fileName>。键盘只认最后这个名字。
///    下载的是 xz 压缩包（词库）时，核对完压缩包先在后台解压到 Models/<fileName>.<随机串>.part，
///    核对解压后的大小和 SHA-256，再改名成 Models/<fileName>；每次解压用自己的 .part，
///    解压途中取消、紧接着又下完一次时，两次解压不会写同一个文件。
/// 暂停时传输层交回续传数据，存在暂存目录里，App 重新打开后还能接着下。
/// 下载源选了镜像站的，每次开始前先挑一个能用的镜像地址（DownloadMirror），再交给传输层。
/// 给过坏文件的地址记在暂存目录的 <id>.bad 里：用户点重试时排到最后，自动下载不再用它（worthRepeating）。
/// 每次下载只用 Wi‑Fi 和用户答应过的网络（MeteredNetwork），换到别的网络上就停下来等。
/// 核对途中进程被杀，或者完成事件还没交到管理器手里 App 就退出了，暂存目录里会留下下完的文件：
/// 启动时模型已经装好的就删掉它，否则重新核对大小和 SHA-256，通过就装上，不通过就删掉。
@MainActor
final class DownloadManager<Item: DownloadableFile>: ObservableObject {
    @Published private(set) var states: [String: ModelDownloadState] = [:] {
        didSet { updateMarkers() }
    }
    /// 这一版没装好、但以前下载的旧版还能用的模型
    @Published private(set) var updatableIDs: Set<String> = []

    /// 某个模型下完并通过校验
    var onCompleted: ((Item) -> Void)?
    /// 某个模型被删掉
    var onRemoved: ((Item) -> Void)?

    let catalog: [Item]
    /// 从哪里下载。换了以后，正在下的马上改从新的源重新下；暂停、失败的等用户点继续、重试时再换
    var source: DownloadSource = .original {
        didSet {
            guard source != oldValue else { return }
            for model in catalog {
                switch state(of: model) {
                case .downloading:
                    // 用户答应过用流量的，还没下多少就照样算数（见 networks(for:remaining:)）
                    drop(model)
                    launch(model)
                case .paused(_, let total) where !awaitingPause.contains(model.id):
                    // 换源后接不上之前的进度，照实显示；换回来又接得上
                    states[model.id] = .paused(received: knownReceivedBytes(of: model), total: total)
                default:
                    break
                }
            }
        }
    }
    private let transport: DownloadTransport
    /// 装好的文件放在这里（键盘读的目录）
    private let modelsDirectory: URL?
    private let stagingDirectory: URL
    private let freeSpace: () -> Int64
    private let network: NetworkConditions
    private let fileManager = FileManager.default

    private var resumeData: [String: Data] = [:]
    /// 已点暂停、还在等传输层交回续传数据的任务
    private var awaitingPause: Set<String> = []
    /// 暂停还没完成就要接着下（点了继续，或者能用的网络变了）：等续传数据到了接着下
    private var resumeAfterPause: Set<String> = []
    /// 用户答应过的：除了 Wi‑Fi 还能用哪些网络，以及答应的时候写着还要下多少（跟着进度减少）
    private struct Permission: Equatable {
        var networks: MeteredNetwork
        var bytes: Int64
    }
    @Published private var permissions: [String: Permission] = [:]
    /// 正在下的模型用的地址
    private var addresses: [String: URL] = [:]
    /// 给过坏文件的地址：整个下完了，大小或内容却不对，再下一遍还是一样。存在 <id>.bad 里，重新打开 App 也记得
    private var badAddresses: [String: Set<URL>] = [:]
    /// 本次运行里答复过 HTTP 错误的地址和错误码。不存盘：问一次不费流量，下次打开 App 时文件可能已经补上了
    private var refusals: [String: [URL: Int]] = [:]
    /// 本次运行里取消过的任务；它们迟到的完成事件要丢掉
    private var cancelledIDs: Set<String> = []
    /// 正在后台核对 SHA-256（或解压）的模型。取消或删除时清掉，核对、解压结果回来时据此丢弃
    private var verifying: [String: UUID] = [:]
    /// 正在挑镜像地址、还没交给传输层的模型。暂停、取消时清掉，挑好的地址回来时据此丢弃
    private var choosingMirror: [String: UUID] = [:]
    /// 放了「正在下载」标记（DownloadMarker）的模型；nil 表示还没和上次运行留下的标记对过
    private var markedIDs: Set<String>?
    /// 传输层已经查完上次留在后台的任务（收到 .reconnected）
    private(set) var hasReconnected = false
    /// 等 .reconnected 到了再做的事
    private var afterReconnectActions: [() -> Void] = []
    /// 是否核对 SHA-256（调试用的假下载通道写的是空数据，要关掉）
    private let verifiesChecksums: Bool
    /// 开始一段后台运行时间（参数是名字），返回结束它的闭包。核对 SHA-256、挑镜像地址期间用
    private let beginBackgroundActivity: @MainActor (String) -> @MainActor () -> Void
    /// 挑镜像地址（测试和假下载通道里换掉，不联网）
    private let chooseMirror: MirrorChooser

    /// beginBackgroundActivity：App 里接 UIApplication.beginBackgroundTask（见 AppModel.live()）。
    /// 默认什么都不做：单元测试不挂宿主 App，没有 UIApplication
    init(catalog: [Item],
         transport: DownloadTransport,
         directory: URL?,
         stagingDirectory: URL,
         network: NetworkConditions,
         freeSpace: @escaping () -> Int64 = { StorageCheck.availableBytes() },
         verifiesChecksums: Bool = true,
         chooseMirror: @escaping MirrorChooser = { await DownloadMirror.firstUsable(of: $0, bytes: $1) },
         beginBackgroundActivity: @escaping @MainActor (String) -> @MainActor () -> Void = { _ in {} }) {
        self.catalog = catalog
        self.verifiesChecksums = verifiesChecksums
        self.chooseMirror = chooseMirror
        self.beginBackgroundActivity = beginBackgroundActivity
        self.transport = transport
        self.modelsDirectory = directory
        self.stagingDirectory = stagingDirectory
        self.network = network
        self.freeSpace = freeSpace

        prepareStagingDirectory()
        prepareModelsDirectory()
        removeStalePartialFiles()
        removeUnknownStagedFiles()
        scanDisk()
        // 要在接上传输层之前：传输层积压的完成事件随后才送到，送到时留下的文件已经改名、在核对了
        recoverStagedFiles()
        transport.onEvent = { [weak self] event in
            MainActor.assumeIsolated { self?.handle(event) }
        }
        transport.reconnect()
    }

    // MARK: - 查询

    func state(of model: Item) -> ModelDownloadState {
        states[model.id] ?? .notDownloaded
    }

    /// 有能用的文件：这一版已经装好，或者以前下载的旧版还在
    func isUsable(_ model: Item) -> Bool {
        state(of: model) == .downloaded || updatableIDs.contains(model.id)
    }

    /// 有能用的文件的模型
    var downloadedIDs: [String] {
        catalog.filter(isUsable).map(\.id)
    }

    /// 点「下载」或「继续」之前先问一下：空间够不够、是不是蜂窝网络
    func preflight(_ model: Item) -> DownloadPreflight {
        let remaining = remainingBytes(of: model) + model.expansionBytes
        let available = freeSpace()
        if !StorageCheck.hasEnoughSpace(remaining: remaining, available: available) {
            return .insufficientSpace(needed: StorageCheck.requiredBytes(remaining: remaining), available: available)
        }
        return network.metered.isEmpty ? .ok : .metered(network.metered)
    }

    /// 正在下、却停着等的模型：当前网络是哪几种用户没答应过的。空的表示没有停
    func blockedNetworks(of model: Item) -> MeteredNetwork {
        guard case .downloading = state(of: model) else { return [] }
        return network.metered.subtracting(permissions[model.id]?.networks ?? [])
    }

    /// 还要下多少。问能不能用流量时写给用户看，答应的就是这么多。失败过、进度还接得上的也只算剩下的
    func remainingBytes(of model: Item) -> Int64 {
        switch state(of: model) {
        case .downloading(let received, _), .paused(let received, _): return max(0, model.bytes - received)
        default: return max(0, model.bytes - knownReceivedBytes(of: model))
        }
    }

    /// 还要下 remaining 字节，除了 Wi‑Fi 能用哪些网络。比用户答应的多出整个文件的 5% 以上，说明之前的进度丢了、
    /// 要从头下：那次答应不算数，先只用 Wi‑Fi，没有 Wi‑Fi 时停着等，按现在的大小重新问
    private func networks(for model: Item, remaining: Int64) -> MeteredNetwork {
        guard var permission = permissions[model.id] else { return [] }
        if (remaining - permission.bytes) * 20 > model.bytes { permission.networks = [] }
        permission.bytes = min(permission.bytes, remaining)
        permissions[model.id] = permission
        return permission.networks
    }

    /// 要不要自动开始（没有用户点按钮）。重复也没用的失败不自动重试：当前下载源的地址都给过坏文件、
    /// 或者都说没有这个文件（4xx），以及下完了存不下来。用户点重试不受这个限制
    func canStartAutomatically(_ model: Item) -> Bool {
        if case .failed(.storage) = state(of: model) { return false }
        let mirrors = mirrors(of: model)
        return (mirrors.isEmpty ? [model.downloadURL] : mirrors).contains { worthRepeating(model, from: $0) }
    }

    private func worthRepeating(_ model: Item, from url: URL) -> Bool {
        guard badAddresses[model.id]?.contains(url) != true else { return false }
        guard let code = refusals[model.id]?[url] else { return true }
        // 超时、限流过一会儿可能就好；5xx 是服务器一时出错
        return !(400..<500).contains(code) || [408, 425, 429].contains(code)
    }

    /// 失败原因，写明还能怎么办
    func message(for failure: DownloadFailure, of model: Item) -> String {
        failure.message(fromMirror: failedOnMirror(model), current: source)
    }

    /// 出错的是不是镜像站。看当时的地址：失败以后用户可能已经换过下载源。重新打开 App 后地址不记得了，
    /// 看给过坏文件的是哪些；也没有的话按现在的下载源
    private func failedOnMirror(_ model: Item) -> Bool {
        if let address = addresses[model.id] { return address != model.downloadURL }
        if let bad = badAddresses[model.id] { return !bad.contains(model.downloadURL) }
        return source == .mirror
    }

    /// 等传输层查完上次留在后台的任务再做（已经查完就马上做）。自动开始下载要等它：
    /// 还在后台跑的任务这时才报 .active、状态才变成下载中，提前开始会重复下载
    func afterReconnect(_ action: @escaping () -> Void) {
        if hasReconnected {
            action()
        } else {
            afterReconnectActions.append(action)
        }
    }

    // MARK: - 操作

    /// 开始下载；暂停过或失败过的会用保存的续传数据接着下。
    /// allowing：用户刚答应的网络（preflight、blockedNetworks 给出的那几种）；不写就是只用 Wi‑Fi。
    /// 对正在等 Wi‑Fi 的下载，就是改用这些网络接着下。
    /// automatically：没有用户点按钮，再试也没用的镜像地址不试（见 canStartAutomatically）
    func start(_ model: Item, allowing: MeteredNetwork = [], automatically: Bool = false) {
        switch state(of: model) {
        case .downloading:
            extend(model, to: allowing)
            return
        case .finishing, .downloaded:
            return
        default:
            break
        }
        permissions[model.id] = Permission(networks: allowing, bytes: remainingBytes(of: model))
        if case .paused(let received, _) = state(of: model), awaitingPause.contains(model.id) {
            // 暂停还没落定：先标记，续传数据一到就继续
            resumeAfterPause.insert(model.id)
            states[model.id] = .downloading(received: received, total: model.bytes)
            return
        }
        launch(model, automatically: automatically)
    }

    /// 真正开始，能用哪些网络看 permissions
    private func launch(_ model: Item, automatically: Bool = false) {
        guard modelsDirectory != nil else {
            states[model.id] = .failed(.storage("读不到 App 和键盘共用的存储位置"))
            return
        }
        let data = usableResumeData(of: model)
        let received = data.flatMap(ResumeInfo.bytesReceived(in:)) ?? 0
        let remaining = max(0, model.bytes - received) + model.expansionBytes
        let available = freeSpace()
        guard StorageCheck.hasEnoughSpace(remaining: remaining, available: available) else {
            states[model.id] = .failed(.insufficientSpace(
                needed: StorageCheck.requiredBytes(remaining: remaining), available: available))
            return
        }
        prepareModelsDirectory()
        cancelledIDs.remove(model.id)
        let mirrors = mirrors(of: model)
        if mirrors.isEmpty {
            begin(model, from: model.downloadURL, resumeData: data)
        } else {
            states[model.id] = .downloading(received: received, total: model.bytes)
            chooseMirrorAndBegin(model, mirrors: automatically ? mirrors.filter { worthRepeating(model, from: $0) } : mirrors,
                                 resumeData: data)
        }
    }

    /// 正在下的再放开几种网络。能用哪些网络在任务建好时就定了，要停下来、拿着续传数据重新开始
    private func extend(_ model: Item, to networks: MeteredNetwork) {
        let current = permissions[model.id]?.networks ?? []
        guard !networks.isSubset(of: current) else { return }
        permissions[model.id] = Permission(networks: current.union(networks), bytes: remainingBytes(of: model))
        // 还在挑镜像地址的，挑好以后直接按新的来
        if choosingMirror[model.id] == nil { restart(model.id) }
    }

    /// 停下来，拿到续传数据再按 permissions 接着下
    private func restart(_ id: String) {
        resumeAfterPause.insert(id)
        // 上一次暂停还没落定（紧接着点了继续）：等它就行
        if awaitingPause.insert(id).inserted { transport.pause(id: id) }
    }

    /// 选了镜像站时这个文件的镜像地址；选的是原站、或者没有镜像时是空的
    private func mirrors(of model: Item) -> [URL] {
        source == .mirror ? DownloadMirror.urls(for: model.downloadURL) : []
    }

    private func begin(_ model: Item, from url: URL, resumeData data: Data?) {
        resumeData[model.id] = nil
        removeResumeFile(model.id)
        let received = data.flatMap(ResumeInfo.bytesReceived(in:))
        states[model.id] = .downloading(received: received ?? 0, total: model.bytes)
        addresses[model.id] = url
        // 续传数据读不懂时不知道还剩多少，先照用户答应的来，有了进度再看
        let allowed = data != nil && received == nil ? permissions[model.id]?.networks ?? []
            : networks(for: model, remaining: model.bytes - (received ?? 0))
        transport.start(id: model.id, url: url, resumeData: data, allowing: allowed)
    }

    /// 先挑一个能用的镜像地址再开始。有续传数据的先试它原来的地址，还能用就接着下，不能用才换别的、从头下。
    /// 出过错的排到最后：挑地址时只要第一个字节，看不出后面的内容不对
    /// 续传数据等真正开始了才清掉：挑地址这几秒里暂停、一个都用不了，进度都还在
    private func chooseMirrorAndBegin(_ model: Item, mirrors: [URL], resumeData data: Data?) {
        let previous = data.flatMap(ResumeInfo.originalURL(in:))
        let others = mirrors.filter { $0 != previous }
        let failed = (badAddresses[model.id] ?? []).union(refusals[model.id].map { Set($0.keys) } ?? [])
        let candidates = mirrors.filter { $0 == previous }
            + others.filter { !failed.contains($0) } + others.filter(failed.contains)
        let choose = chooseMirror
        let token = UUID()
        choosingMirror[model.id] = token
        // 点了下载马上切走 App 也能挑完、交给后台会话
        let endActivity = beginBackgroundActivity("mirror-\(model.id)")
        Task { [weak self] in
            defer { endActivity() }
            let choice = await choose(candidates, model.bytes)
            guard let self, self.choosingMirror[model.id] == token else { return }
            self.choosingMirror[model.id] = nil
            switch choice {
            case .success(let url):
                let continues = previous == nil || previous == url
                self.begin(model, from: url, resumeData: continues ? data : nil)
            case .failure(let reason):
                self.states[model.id] = .failed(reason == .noMirror ? .mirrorUnavailable : .network(reason.message))
            }
        }
    }

    func pause(_ model: Item) {
        guard case .downloading(let received, let total) = state(of: model) else { return }
        states[model.id] = .paused(received: received, total: total)
        // 还在挑镜像地址，传输层那边没有任务可停
        if choosingMirror.removeValue(forKey: model.id) != nil { return }
        // 正在停下来准备接着下的（点过继续、改用流量）：这次是真的要停
        resumeAfterPause.remove(model.id)
        if awaitingPause.insert(model.id).inserted { transport.pause(id: model.id) }
    }

    func resume(_ model: Item) { start(model) }

    /// 取消下载，或丢掉暂停 / 失败的半成品。已下完的模型用 delete。
    func cancel(_ model: Item) {
        drop(model)
        forgetFailures(of: model.id)
    }

    private func drop(_ model: Item) {
        transport.cancel(id: model.id)
        cancelledIDs.insert(model.id)
        verifying[model.id] = nil
        choosingMirror[model.id] = nil
        awaitingPause.remove(model.id)
        resumeAfterPause.remove(model.id)
        resumeData[model.id] = nil
        removeResumeFile(model.id)
        removeStagedFile(model.id)
        if state(of: model) != .downloaded { states[model.id] = nil }
    }

    /// 删除已下载的模型（旧版，以及一切没下完的东西）
    func delete(_ model: Item) {
        let wasUsable = isUsable(model)
        cancel(model)
        if let directory = modelsDirectory {
            try? fileManager.removeItem(at: directory.appendingPathComponent(model.fileName))
            try? fileManager.removeItem(at: directory.appendingPathComponent(model.fileName + ".part"))
            model.removeEarlierFiles(in: directory)
        }
        states[model.id] = nil
        updatableIDs.remove(model.id)
        if wasUsable { onRemoved?(model) }
    }

    /// 回到前台时重新对一遍磁盘：别处删了文件，状态要跟着变
    func refresh() {
        for model in catalog {
            let wasUsable = isUsable(model)
            switch state(of: model) {
            case .downloaded where !fileIsComplete(model):
                states[model.id] = nil
            case .notDownloaded where fileIsComplete(model):
                states[model.id] = .downloaded
            default:
                break
            }
            checkEarlierFile(model)
            if wasUsable, !isUsable(model) { onRemoved?(model) }
        }
    }

    // MARK: - 传输层事件

    private func handle(_ event: DownloadEvent) {
        switch event {
        case .progress(let id, let received, let total):
            // 还在挑镜像地址时，传输层发来的只能是换源前那个旧任务的，不算数（失败也一样）
            guard let model = model(id), choosingMirror[id] == nil, case .downloading = state(of: model) else { return }
            states[id] = .downloading(received: received, total: total > 0 ? total : model.bytes)
            // 服务器不认续传、从头给：进度倒退，用户答应的不是这么多
            let allowed = permissions[id]?.networks ?? []
            if networks(for: model, remaining: model.bytes - received) != allowed { restart(id) }

        case .active(let id, let received, let total, let allowed):
            guard let model = model(id) else {
                // App 升级后换了文件，上一版还在后台下的没用了，别再费流量
                transport.cancel(id: id)
                return
            }
            // 重新打开 App、还没查到它时用户就点了取消：现在停掉
            guard !cancelledIDs.contains(id) else { return transport.cancel(id: id) }
            // 换了下载源、正在挑镜像地址：说的是之前那个任务
            guard choosingMirror[id] == nil else { return }
            switch state(of: model) {
            case .paused where awaitingPause.contains(id), .finishing, .downloaded:
                return
            case .notDownloaded, .failed, .paused:
                // App 重新打开时发现任务还在后台跑
                removeResumeFile(id)
                permissions[id] = Permission(networks: allowed, bytes: model.bytes - received)
            case .downloading:
                // 临时链接过期，传输层从头重下了。正要停下来重新开始的，到时候用哪些网络由管理器定，
                // 其余的以传输层实际用的为准
                _ = networks(for: model, remaining: model.bytes - received)
                if !awaitingPause.contains(id) { permissions[id]?.networks = allowed }
            }
            states[id] = .downloading(received: received, total: total > 0 ? total : model.bytes)

        case .finished(let id, let file, let source):
            // 取消过的任务迟到的文件不要；其余（包括 App 重新打开后后台补发的）都收下
            guard let model = model(id), !cancelledIDs.contains(id) else {
                try? fileManager.removeItem(at: file)
                return
            }
            switch state(of: model) {
            case .finishing, .downloaded:
                // 迟到或重复的完成事件（比如启动时已经接手了留下的文件，传输层积压的事件随后才送到）：
                // 事件里的 <id>.download 不要了。正在核对的是 <id>.verify，不受影响
                try? fileManager.removeItem(at: file)
            default:
                awaitingPause.remove(id)
                resumeAfterPause.remove(id)
                choosingMirror[id] = nil
                if let source { addresses[id] = source }
                removeResumeFile(id)
                finalize(model, staged: file)
            }

        case .failed(let id, let failure, let data):
            guard let model = model(id), choosingMirror[id] == nil else { return }
            switch state(of: model) {
            case .downloading:
                if let data { storeResumeData(data, for: id) }
                fail(model, failure)
            case .notDownloaded, .failed:
                // 用户划掉 App 时系统中止了下载，重新打开后才补发，这时还不知道有过这个任务
                // （以前有地址给过坏文件的，显示着那次失败）：进度留着，当成暂停。本次运行里取消过的不算
                guard let data, !cancelledIDs.contains(id) else { return }
                storeResumeData(data, for: id)
                states[id] = .paused(received: knownReceivedBytes(of: model), total: model.bytes)
            default:
                break
            }

        case .reconnected:
            hasReconnected = true
            updateMarkers()
            let actions = afterReconnectActions
            afterReconnectActions = []
            actions.forEach { $0() }

        case .paused(let id, let data):
            guard let model = model(id), awaitingPause.remove(id) != nil else { return }
            if let data { storeResumeData(data, for: id) }
            if resumeAfterPause.remove(id) != nil {
                launch(model)
            } else if case .paused(let received, let total) = state(of: model) {
                // 正好在这时换了下载源、接不上的，和没给续传数据一样算 0；数据读不懂时照旧显示
                let known = usableResumeData(of: model).map { ResumeInfo.bytesReceived(in: $0) ?? received }
                states[id] = .paused(received: known ?? 0, total: total)
            }
        }
    }

    /// 校验大小（目录里有 SHA-256 的再核对内容），再挪到 Models 目录：先用 .part 名字，改名成正式文件名才算数。
    /// staged 是传输层放下的 <id>.download，或启动时找到的、上次没核对完的 <id>.verify
    private func finalize(_ model: Item, staged: URL) {
        states[model.id] = .finishing
        guard let directory = modelsDirectory else {
            try? fileManager.removeItem(at: staged)
            states[model.id] = .failed(.storage("读不到 App 和键盘共用的存储位置"))
            return
        }
        let size = (try? staged.resourceValues(forKeys: [.fileSizeKey]).fileSize).map(Int64.init) ?? -1
        guard size == model.bytes else {
            try? fileManager.removeItem(at: staged)
            fail(model, .sizeMismatch(expected: model.bytes, actual: max(0, size)))
            return
        }
        let expected = verifiesChecksums ? model.sha256?.lowercased() : nil
        guard expected != nil || model.isXZCompressed else {
            // 只核对大小、不用解压：在同一拍里装好，不用等
            install(model, staged: staged, in: directory)
            return
        }
        // 先改名成核对专用的 <id>.verify（同一个目录，只是改名）。传输层迟到或重复的完成事件、
        // 下一次下载完成都只碰 <id>.download，碰不到正在核对的文件
        let file = verifyFileURL(model.id)
        if staged.standardizedFileURL.path != file.standardizedFileURL.path {
            do {
                try? fileManager.removeItem(at: file)
                try fileManager.moveItem(at: staged, to: file)
            } catch {
                try? fileManager.removeItem(at: staged)
                states[model.id] = .failed(.storage(error.localizedDescription))
                return
            }
        }
        // 四五百 MB 的哈希在主线程上要算一两秒，放到后台；期间被取消或删除就丢掉结果。
        // 核对期间向系统要一段后台时间：App 被后台下载唤醒时，系统处理完下载事件就会把它挂起，等不到核对完。
        // 时间用完了也不要紧：.verify 还在，挂起后接着算；进程被杀的话，下次启动时重新核对
        let endActivity = beginBackgroundActivity("verify-\(model.id)")
        let token = UUID()
        verifying[model.id] = token
        Task { [weak self] in
            // 不论结果（装好、对不上、被取消）都交还后台时间
            defer { endActivity() }
            if let expected {
                let actual = await FileDigest.sha256Hex(of: file)
                // 核对期间被取消或删除：文件已经由 cancel 删掉，这里不再碰这个路径——那里可能已经是重新下载、
                // 正在核对的新文件。管理器不在了（只有测试里会这样）就把文件留给下次启动时的检查
                guard let self, self.verifying[model.id] == token else { return }
                guard actual == expected else {
                    self.verifying[model.id] = nil
                    try? self.fileManager.removeItem(at: file)
                    self.fail(model, .checksumMismatch)
                    return
                }
            }
            guard let self, self.verifying[model.id] == token else { return }
            if model.isXZCompressed {
                await self.expandAndInstall(model, archive: file, in: directory, token: token)
            } else {
                self.verifying[model.id] = nil
                self.install(model, staged: file, in: directory)
            }
        }
    }

    /// 解压核对过的 xz 压缩包（词库），核对解压后的大小和 SHA-256，再改名成正式文件名
    private func expandAndInstall(_ model: Item, archive: URL, in directory: URL, token: UUID) async {
        prepareModelsDirectory()
        let part = directory.appendingPathComponent("\(model.fileName).\(token.uuidString).part")
        let result = await FileDigest.expandXZ(from: archive, to: part)
        guard verifying[model.id] == token else {
            // 解压期间被取消或删除：压缩包已经由 cancel 删掉，解出来的半成品由这里删
            try? fileManager.removeItem(at: part)
            return
        }
        verifying[model.id] = nil
        try? fileManager.removeItem(at: archive)
        let failure: DownloadFailure?
        switch result {
        case .success(let output) where output.bytes != model.installedBytes:
            failure = .sizeMismatch(expected: model.installedBytes, actual: output.bytes)
        case .success(let output):
            let expected = verifiesChecksums ? model.installedSHA256?.lowercased() : nil
            failure = expected.map { $0 == output.sha256 ? nil : .checksumMismatch } ?? nil
        case .failure(let error):
            failure = .storage("解压失败（\(error.message)）")
        }
        if let failure {
            try? fileManager.removeItem(at: part)
            fail(model, failure)
            return
        }
        let final = directory.appendingPathComponent(model.fileName)
        do {
            try? fileManager.removeItem(at: final)
            try fileManager.moveItem(at: part, to: final)
        } catch {
            try? fileManager.removeItem(at: part)
            states[model.id] = .failed(.storage(error.localizedDescription))
            return
        }
        finishInstall(model)
    }

    /// 记下失败，以及是哪个地址的问题。断网、超时、空间不够怪不到地址上
    private func fail(_ model: Item, _ failure: DownloadFailure) {
        if let address = addresses[model.id] {
            switch failure {
            case .sizeMismatch, .checksumMismatch:
                badAddresses[model.id, default: []].insert(address)
                try? JSONEncoder().encode(badAddresses[model.id]).write(to: badFileURL(model.id), options: .atomic)
            case .http(let code):
                refusals[model.id, default: [:]][address] = code
            case .network, .mirrorUnavailable, .insufficientSpace, .storage:
                break
            }
        }
        states[model.id] = .failed(failure)
    }

    private func forgetFailures(of id: String) {
        badAddresses[id] = nil
        refusals[id] = nil
        try? fileManager.removeItem(at: badFileURL(id))
    }

    private func finishInstall(_ model: Item) {
        states[model.id] = .downloaded
        forgetFailures(of: model.id)
        checkEarlierFile(model)
        onCompleted?(model)
    }

    /// 核对通过的文件挪进 Models 目录：先用 .part 名字，改名成正式文件名才算数
    private func install(_ model: Item, staged: URL, in directory: URL) {
        let part = directory.appendingPathComponent(model.fileName + ".part")
        let final = directory.appendingPathComponent(model.fileName)
        do {
            prepareModelsDirectory()
            try? fileManager.removeItem(at: part)
            try fileManager.moveItem(at: staged, to: part)
            try? fileManager.removeItem(at: final)
            try fileManager.moveItem(at: part, to: final)
        } catch {
            try? fileManager.removeItem(at: part)
            try? fileManager.removeItem(at: staged)
            states[model.id] = .failed(.storage(error.localizedDescription))
            return
        }
        finishInstall(model)
    }

    // MARK: - 磁盘

    private func model(_ id: String) -> Item? {
        catalog.first { $0.id == id }
    }

    /// 让键盘知道哪些正在下载。App 重新打开时，要等传输层查完后台任务才知道哪些还在下，
    /// 在那之前不动上次留下的标记
    private func updateMarkers() {
        guard hasReconnected, let directory = modelsDirectory else { return }
        let running = Set(catalog.filter { state(of: $0).isRunning }.map(\.id))
        guard running != markedIDs else { return }
        for model in catalog where markedIDs?.contains(model.id) != running.contains(model.id) {
            DownloadMarker.set(running.contains(model.id), for: model.fileName, in: directory)
        }
        markedIDs = running
    }

    private func knownReceivedBytes(of model: Item) -> Int64 {
        usableResumeData(of: model).flatMap(ResumeInfo.bytesReceived(in:)) ?? 0
    }

    /// 存着的续传数据里，现在的下载源还能接着用的。系统续传时会回到当初的地址：
    /// 换过下载源、或者那个镜像已经不在列表里了，就不能用，要从头下
    private func usableResumeData(of model: Item) -> Data? {
        guard let data = resumeData[model.id] ?? readResumeFile(model.id) else { return nil }
        guard let url = ResumeInfo.originalURL(in: data) else { return data }
        let mirrors = mirrors(of: model)
        return (mirrors.isEmpty ? [model.downloadURL] : mirrors).contains(url) ? data : nil
    }

    private func fileIsComplete(_ model: Item) -> Bool {
        guard let directory = modelsDirectory else { return false }
        let url = directory.appendingPathComponent(model.fileName)
        guard let size = try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize else { return false }
        return Int64(size) == model.installedBytes
    }

    /// 这一版装好了就删掉旧版的文件，没装好就记下旧版还能不能用
    private func checkEarlierFile(_ model: Item) {
        guard let directory = modelsDirectory else { return }
        if state(of: model) == .downloaded { model.removeEarlierFiles(in: directory) }
        let updatable = model.hasEarlierFile(in: directory)
        if updatable != updatableIDs.contains(model.id) {
            if updatable { updatableIDs.insert(model.id) } else { updatableIDs.remove(model.id) }
        }
    }

    /// 建 Models 目录，并排除在 iCloud / 电脑备份之外（模型能重新下载，不值得占备份空间）
    private func prepareModelsDirectory() {
        guard let directory = modelsDirectory else { return }
        createExcludedFromBackup(directory)
    }

    /// 暂存目录同样排除备份：下完、没核对完的模型文件也有四五百 MB
    private func prepareStagingDirectory() {
        createExcludedFromBackup(stagingDirectory)
    }

    private func createExcludedFromBackup(_ url: URL) {
        var directory = url
        try? fileManager.createDirectory(at: directory, withIntermediateDirectories: true)
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? directory.setResourceValues(values)
    }

    /// 上次进程中途退出可能留下 .part，键盘不会读它，但留着占空间
    private func removeStalePartialFiles() {
        guard let directory = modelsDirectory,
              let names = try? fileManager.contentsOfDirectory(atPath: directory.path) else { return }
        for name in names where name.hasSuffix(".part") {
            try? fileManager.removeItem(at: directory.appendingPathComponent(name))
        }
    }

    /// 暂存目录里不属于目录中任何一项的文件（比如 App 升级换了词库版本，旧版本留下的续传数据、下完的文件），
    /// 不会再有人认领，删掉。每个管理器有自己的暂存目录，碰不到别的管理器的文件
    private func removeUnknownStagedFiles() {
        guard let names = try? fileManager.contentsOfDirectory(atPath: stagingDirectory.path) else { return }
        let ids = Set(catalog.map(\.id))
        for name in names {
            let id = [".download", ".verify", ".resume", ".bad"].first(where: name.hasSuffix)
                .map { String(name.dropLast($0.count)) }
            if let id, ids.contains(id) { continue }
            try? fileManager.removeItem(at: stagingDirectory.appendingPathComponent(name))
        }
    }

    private func scanDisk() {
        for model in catalog {
            if let data = try? Data(contentsOf: badFileURL(model.id)),
               let urls = try? JSONDecoder().decode(Set<URL>.self, from: data) {
                badAddresses[model.id] = urls
            }
            if fileIsComplete(model) {
                states[model.id] = .downloaded
            } else if readResumeFile(model.id) != nil {
                states[model.id] = .paused(received: knownReceivedBytes(of: model), total: model.bytes)
            } else if badAddresses[model.id] != nil {
                // 上次下完没通过校验，还没换别的地址下成：照实显示，不然看起来像从没下过，又不自动下
                states[model.id] = .failed(.checksumMismatch)
            }
            checkEarlierFile(model)
        }
    }

    /// 启动时收拾暂存目录里下完、还没装进 Models 的文件：上次核对到一半进程被杀（<id>.verify），
    /// 或者完成事件还没交给管理器 App 就退出了（<id>.download）。模型已经装好的直接删掉；
    /// 否则当成刚下完的文件重新走一遍 finalize（核对大小和 SHA-256，通过就装上，不通过就删掉）。
    /// 两个都在时用 <id>.download（更新的那次下载），finalize 会把它改名、盖掉旧的 <id>.verify
    private func recoverStagedFiles() {
        for model in catalog {
            let download = stagedFileURL(model.id)
            let verify = verifyFileURL(model.id)
            let hasDownload = fileManager.fileExists(atPath: download.path)
            guard hasDownload || fileManager.fileExists(atPath: verify.path) else { continue }
            if state(of: model) == .downloaded {
                removeStagedFile(model.id)
                continue
            }
            // 和收到完成事件时一样：文件已经下完，续传数据没用了
            removeResumeFile(model.id)
            finalize(model, staged: hasDownload ? download : verify)
        }
    }

    private func resumeFileURL(_ id: String) -> URL { stagingDirectory.appendingPathComponent("\(id).resume") }
    /// 传输层放下的完整文件
    private func stagedFileURL(_ id: String) -> URL { stagingDirectory.appendingPathComponent("\(id).download") }
    /// 正在核对 SHA-256 的文件（从 <id>.download 改名而来）
    private func verifyFileURL(_ id: String) -> URL { stagingDirectory.appendingPathComponent("\(id).verify") }
    /// 给过坏文件的地址（JSON 数组）
    private func badFileURL(_ id: String) -> URL { stagingDirectory.appendingPathComponent("\(id).bad") }

    private func readResumeFile(_ id: String) -> Data? { try? Data(contentsOf: resumeFileURL(id)) }
    private func removeResumeFile(_ id: String) { try? fileManager.removeItem(at: resumeFileURL(id)) }
    /// 删掉下完、还没装进 Models 的文件（<id>.download 和 <id>.verify）
    private func removeStagedFile(_ id: String) {
        try? fileManager.removeItem(at: stagedFileURL(id))
        try? fileManager.removeItem(at: verifyFileURL(id))
    }

    private func storeResumeData(_ data: Data, for id: String) {
        resumeData[id] = data
        try? data.write(to: resumeFileURL(id), options: .atomic)
    }
}


/// 下载文件的后台处理：算 SHA-256、解压 xz。放在泛型的 DownloadManager 外面，
/// 免得从后台线程调用时带上 Item 的协议一致性
enum FileDigest {
    /// 在后台线程上流式计算文件的 SHA-256（十六进制小写）；读不了文件时返回 nil
    static func sha256Hex(of url: URL) async -> String? {
        await Task.detached(priority: .utility) {
            guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
            defer { try? handle.close() }
            var hasher = SHA256()
            while true {
                // read(upToCount:) 读到文件末尾时返回 nil；只有抛错才算读失败
                let chunk: Data?
                do {
                    chunk = try autoreleasepool { try handle.read(upToCount: 4 << 20) }
                } catch {
                    return nil
                }
                guard let chunk, !chunk.isEmpty else { break }
                hasher.update(data: chunk)
            }
            return hasher.finalize().map { String(format: "%02x", $0) }.joined()
        }.value
    }

    /// 解压的结果：解出来的字节数和 SHA-256（边解边算，不用再读一遍）
    struct ExpandedFile: Sendable {
        let bytes: Int64
        let sha256: String
    }

    struct ExpansionFailure: Error, Sendable {
        let message: String
    }

    /// 在后台线程上把 xz（LZMA）压缩包流式解压到 destination。压缩包由 scripts/package-lexicon.sh 用系统的
    /// compression_tool 生成，系统的 Compression 框架能解。坏的、被截断的压缩包会报错或解出来大小不对
    static func expandXZ(from source: URL, to destination: URL) async -> Result<ExpandedFile, ExpansionFailure> {
        await Task.detached(priority: .utility) {
            let fileManager = FileManager.default
            try? fileManager.removeItem(at: destination)
            guard fileManager.createFile(atPath: destination.path, contents: nil) else {
                return .failure(ExpansionFailure(message: "建不了文件"))
            }
            do {
                let output = try FileHandle(forWritingTo: destination)
                defer { try? output.close() }
                let input = try FileHandle(forReadingFrom: source)
                defer { try? input.close() }
                var hasher = SHA256()
                var bytes: Int64 = 0
                let filter = try OutputFilter(.decompress, using: .lzma, bufferCapacity: 1 << 20) { chunk in
                    guard let chunk, !chunk.isEmpty else { return }
                    try output.write(contentsOf: chunk)
                    hasher.update(data: chunk)
                    bytes += Int64(chunk.count)
                }
                while true {
                    let chunk = try autoreleasepool { try input.read(upToCount: 1 << 20) }
                    guard let chunk, !chunk.isEmpty else { break }
                    try filter.write(chunk)
                }
                try filter.finalize()
                let hex = hasher.finalize().map { String(format: "%02x", $0) }.joined()
                return .success(ExpandedFile(bytes: bytes, sha256: hex))
            } catch {
                return .failure(ExpansionFailure(message: error.localizedDescription))
            }
        }.value
    }
}
