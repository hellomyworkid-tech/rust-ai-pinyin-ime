import Foundation
import Combine
import UIKit

/// 把各个组件接在一起：设置、下载（模型、词库）、Apple 模型状态、键盘安装状态、网络。
@MainActor
final class AppModel: ObservableObject {
    let settings: SettingsStore
    let downloads: ModelDownloadManager
    let voiceASRDownloads: VoiceASRDownloadManager
    let lexicon: LexiconDownloadManager
    let apple: AppleModelMonitor
    let voice: VoiceModelMonitor
    let keyboard: KeyboardInstallMonitor
    let network: NetworkMonitor
    /// 不自动下载完整词库（调试构建的键盘包里自带完整词库时，见 live()）
    private let skipsLexiconAutoDownload: Bool
    private var networkCancellable: AnyCancellable?
    private var sourceCancellable: AnyCancellable?

    init(settings: SettingsStore, downloads: ModelDownloadManager, lexicon: LexiconDownloadManager,
         voiceASRDownloads: VoiceASRDownloadManager? = nil,
         apple: AppleModelMonitor, voice: VoiceModelMonitor? = nil,
         keyboard: KeyboardInstallMonitor, network: NetworkMonitor,
         skipsLexiconAutoDownload: Bool = false) {
        self.settings = settings
        self.downloads = downloads
        self.voiceASRDownloads = voiceASRDownloads ?? Self.fallbackVoiceASRDownloads(network: network)
        self.lexicon = lexicon
        self.apple = apple
        self.voice = voice ?? VoiceModelMonitor()
        self.keyboard = keyboard
        self.network = network
        self.skipsLexiconAutoDownload = skipsLexiconAutoDownload

        useDownloadSource(settings.settings.downloadSource)
        // 换了下载源：正在下的改从新的源下；还没下好的词库也马上再试，不用等下次打开 App
        sourceCancellable = settings.$settings.map(\.downloadSource).removeDuplicates().dropFirst()
            .sink { [weak self] source in
                self?.useDownloadSource(source)
                self?.ensureLexicon()
            }

        // 新版本装好之后，旧版本的词库文件就不要了
        lexicon.onCompleted = { release in LexiconCatalog.removeOtherVersions(keeping: release) }

        // 从蜂窝网络、个人热点或无网络状态切回可用 Wi‑Fi 时自动开始/续传下载完整词库（能不能下在 startLexiconIfNeeded 里看）
        networkCancellable = network.pathChanged.sink { [weak self] in self?.ensureLexicon() }

        downloads.onCompleted = { [weak self] model in
            guard let self else { return }
            self.settings.update(automatic: true) {
                $0.localModelID = ModelSelectionPolicy.afterDownload(current: $0.localModelID, completed: model.id)
            }
        }
        downloads.onRemoved = { [weak self] model in
            guard let self else { return }
            let remaining = self.downloads.downloadedIDs
            self.settings.update(automatic: true) {
                $0.localModelID = ModelSelectionPolicy.afterRemoval(
                    current: $0.localModelID, removed: model.id, downloaded: remaining)
            }
        }
    }

    private func useDownloadSource(_ source: DownloadSource) {
        lexicon.source = source
        downloads.source = source
        voiceASRDownloads.source = source
    }

    /// 完整词库没装好、也没在下，就在非按流量计费网络（Wi‑Fi）下自动开始下载。
    /// App 每次打开、回到前台以及切回 Wi‑Fi 时调用；蜂窝网络、个人热点和低数据模式下不自动下载，需由用户在首页手动确认。
    /// 要等传输层查完上次留在后台的任务：还在下的这时才报出来，提前开始会重复下载
    func ensureLexicon() {
        guard !skipsLexiconAutoDownload else { return }
        lexicon.afterReconnect { [weak self] in self?.startLexiconIfNeeded() }
    }

    private func startLexiconIfNeeded() {
        guard network.isConnected, network.metered.isEmpty else { return }
        for release in lexicon.catalog where lexicon.canStartAutomatically(release) {
            switch lexicon.state(of: release) {
            // .paused：词库与三元模型没有暂停按钮，这只会是上次下载失败或者划掉了 App，留下了续传数据，
            // 重新打开时读成了暂停。照样接着下
            case .notDownloaded, .failed, .paused:
                lexicon.start(release, automatically: true)
            default:
                break
            }
        }
    }

    static func live() -> AppModel {
        #if DEBUG
        let arguments = ProcessInfo.processInfo.arguments
        let env = ProcessInfo.processInfo.environment
        if let marker = AppGroup.debugSimulateFullAccessURL {
            if env["SIM_KEYBOARD_FULL_ACCESS"] == "1" {
                try? FileManager.default.createDirectory(at: marker.deletingLastPathComponent(), withIntermediateDirectories: true)
                try? Data("1".utf8).write(to: marker)
            } else {
                try? FileManager.default.removeItem(at: marker)
            }
        }
        let network = NetworkMonitor(forceExpensive: env["SIM_EXPENSIVE"] == "1",
                                     forceConstrained: env["SIM_CONSTRAINED"] == "1",
                                     forceWiFi: env["SIM_EXPENSIVE_AFTER"] != nil)
        if let seconds = Double(env["SIM_EXPENSIVE_AFTER"] ?? "") {
            Task {
                try? await Task.sleep(for: .seconds(seconds))
                network.simulatePathChange(isExpensive: true, isConnected: true)
            }
        }
        let freeSpace: () -> Int64 = {
            Int64(env["SIM_FREE_BYTES"] ?? "") ?? StorageCheck.availableBytes()
        }
        let downloads = arguments.contains("-simulateDownloads")
            ? simulatedDownloads(network: network, freeSpace: freeSpace)
            : realDownloads(network: network, freeSpace: freeSpace)
        let voiceASRDownloads = arguments.contains("-simulateDownloads")
            ? simulatedVoiceASRDownloads(network: network, freeSpace: freeSpace)
            : realVoiceASRDownloads(network: network, freeSpace: freeSpace)
        // 调试：-lexiconURL / -trigramLMURL <地址> 从别处（比如本机）下载同一个压缩包；
        // 键盘包里自带完整词库时不自动下载，除非加 -forceLexiconDownload，或者以前下载过（有旧版本就照样更新）
        var release = LexiconCatalog.current
        if let index = arguments.firstIndex(of: "-lexiconURL"), index + 1 < arguments.count,
           let url = URL(string: arguments[index + 1]) {
            release = release.with(downloadURL: url)
        }
        var trigramRelease = LexiconCatalog.currentTrigramLM
        if let index = arguments.firstIndex(of: "-trigramLMURL"), index + 1 < arguments.count,
           let url = URL(string: arguments[index + 1]) {
            trigramRelease = trigramRelease.with(downloadURL: url)
        }
        let skipsLexicon = keyboardBundlesFullLexicon && !arguments.contains("-forceLexiconDownload")
            && LexiconCatalog.installedLexiconURL() == nil
            && LexiconCatalog.installedTrigramLMURL() == nil
        let apple = AppleModelStatus(rawValue: env["SIM_APPLE_MODEL"] ?? "")
            .map { status in AppleModelMonitor(read: { status }) } ?? .live()
        #else
        let network = NetworkMonitor()
        let freeSpace: () -> Int64 = { StorageCheck.availableBytes() }
        let downloads = realDownloads(network: network, freeSpace: freeSpace)
        let voiceASRDownloads = realVoiceASRDownloads(network: network, freeSpace: freeSpace)
        let release = LexiconCatalog.current
        let trigramRelease = LexiconCatalog.currentTrigramLM
        let skipsLexicon = false
        let apple = AppleModelMonitor.live()
        #endif
        let model = AppModel(settings: .live(), downloads: downloads,
                             lexicon: lexiconDownloads([release, trigramRelease], network: network, freeSpace: freeSpace),
                             voiceASRDownloads: voiceASRDownloads,
                             apple: apple, voice: .live(), keyboard: KeyboardInstallMonitor(), network: network,
                             skipsLexiconAutoDownload: skipsLexicon)
        // 自动下载词库由 AIPinyinApp 的 .task 和回到前台时触发（ensureLexicon 会等传输层查完后台任务）
        return model
    }

    /// 调试构建的键盘包里有完整词库（scripts/build-rust.sh 拷进去的；Release 构建不打）
    static var keyboardBundlesFullLexicon: Bool {
        guard let plugins = Bundle.main.builtInPlugInsURL else { return false }
        let url = plugins.appendingPathComponent("AIPinyinKeyboard.appex/merged_lexicon.bin")
        return FileManager.default.fileExists(atPath: url.path)
    }

    /// 正式的下载：后台 URLSession，模型装进 App Group 里的 Models 目录，核对 SHA-256，
    /// 核对期间向系统要后台运行时间
    private static func realDownloads(network: NetworkMonitor,
                                      freeSpace: @escaping () -> Int64) -> ModelDownloadManager {
        ModelDownloadManager(catalog: ModelCatalog.all,
                             transport: BackgroundDownloadTransport.shared,
                             directory: AppGroup.modelsDirectory,
                             stagingDirectory: BackgroundDownloadTransport.stagingDirectory,
                             network: network, freeSpace: freeSpace,
                             beginBackgroundActivity: BackgroundActivity.begin)
    }

    /// 本地离线语音模型（SenseVoice-Small）：独立后台会话，下到 App Group 的 Models 目录，核对 SHA-256
    private static func realVoiceASRDownloads(network: NetworkMonitor,
                                              freeSpace: @escaping () -> Int64) -> VoiceASRDownloadManager {
        VoiceASRDownloadManager(catalog: VoiceASRModelCatalog.all,
                                transport: BackgroundDownloadTransport.voiceASR,
                                directory: AppGroup.modelsDirectory,
                                stagingDirectory: BackgroundDownloadTransport.voiceASRStagingDirectory,
                                network: network, freeSpace: freeSpace,
                                beginBackgroundActivity: BackgroundActivity.begin)
    }

    /// 供单元测试缺省构造时使用的空下载管理器，避免触碰后台 URLSession 与真实 App Group
    private static func fallbackVoiceASRDownloads(network: NetworkMonitor) -> VoiceASRDownloadManager {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("VoiceASRFallback-\(UUID().uuidString)", isDirectory: true)
        return VoiceASRDownloadManager(catalog: VoiceASRModelCatalog.all,
                                       transport: NoopDownloadTransport(),
                                       directory: root.appendingPathComponent("Models", isDirectory: true),
                                       stagingDirectory: root.appendingPathComponent("Staging", isDirectory: true),
                                       network: network,
                                       verifiesChecksums: false)
    }

    /// 完整词库与三元语言模型：共用后台词库会话，下到 App Group 的 Lexicon 目录，分别核对压缩包和解压后的 SHA-256
    private static func lexiconDownloads(_ releases: [LexiconRelease], network: NetworkMonitor,
                                         freeSpace: @escaping () -> Int64) -> LexiconDownloadManager {
        LexiconDownloadManager(catalog: releases,
                               transport: BackgroundDownloadTransport.lexicon,
                               directory: AppGroup.lexiconDirectory,
                               stagingDirectory: BackgroundDownloadTransport.lexiconStagingDirectory,
                               network: network, freeSpace: freeSpace,
                               beginBackgroundActivity: BackgroundActivity.begin)
    }

    #if DEBUG
    /// 调试用的假下载（启动参数 -simulateDownloads）。假通道写的是全零的稀疏文件，哈希对不上，只核对大小。
    /// Models 和暂存目录都换成 App 自己临时目录里的一份：假文件进了 App Group，键盘、DeviceEval、
    /// 以后的正常启动都只看大小，会把它当成真模型；进了真正的暂存目录，正常启动时的检查会把它当成没核对完的下载
    private static func simulatedDownloads(network: NetworkMonitor,
                                           freeSpace: @escaping () -> Int64) -> ModelDownloadManager {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("SimulatedDownloads", isDirectory: true)
        let staging = root.appendingPathComponent("Staging", isDirectory: true)
        let models = root.appendingPathComponent("Models", isDirectory: true)
        // SIM_EARLIER_MODEL=1：先放好旧版文件，用来走一遍更新
        if ProcessInfo.processInfo.environment["SIM_EARLIER_MODEL"] == "1" {
            try? FileManager.default.createDirectory(at: models, withIntermediateDirectories: true)
            for file in ModelCatalog.all.flatMap(\.earlierFiles) {
                let url = models.appendingPathComponent(file.fileName)
                FileManager.default.createFile(atPath: url.path, contents: nil)
                try? FileHandle(forWritingTo: url).truncate(atOffset: UInt64(file.bytes))
            }
        }
        return ModelDownloadManager(catalog: ModelCatalog.all,
                                    transport: SimulatedTransport(stagingDirectory: staging, network: network),
                                    directory: models,
                                    stagingDirectory: staging,
                                    network: network, freeSpace: freeSpace,
                                    verifiesChecksums: false,
                                    chooseMirror: { urls, _ in .success(urls[0]) })
    }
    private static func simulatedVoiceASRDownloads(network: NetworkMonitor,
                                                   freeSpace: @escaping () -> Int64) -> VoiceASRDownloadManager {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("SimulatedVoiceASRDownloads", isDirectory: true)
        let staging = root.appendingPathComponent("Staging", isDirectory: true)
        return VoiceASRDownloadManager(catalog: VoiceASRModelCatalog.all,
                                       transport: SimulatedTransport(stagingDirectory: staging, network: network),
                                       directory: root.appendingPathComponent("Models", isDirectory: true),
                                       stagingDirectory: staging,
                                       network: network, freeSpace: freeSpace,
                                       verifiesChecksums: false,
                                       chooseMirror: { urls, _ in .success(urls[0]) })
    }
    #endif
}

private final class NoopDownloadTransport: DownloadTransport {
    var onEvent: ((DownloadEvent) -> Void)?
    func reconnect() { onEvent?(.reconnected) }
    func start(id: String, url: URL, resumeData: Data?, allowing: MeteredNetwork) {}
    func pause(id: String) {}
    func cancel(id: String) {}
}

/// 一段后台运行时间（UIApplication.beginBackgroundTask）。下完的模型核对 SHA-256 时用：
/// App 被后台下载唤醒后，系统处理完下载事件就会把它挂起，核对要四五百 MB 的读盘，等不到做完。
@MainActor
private final class BackgroundActivity {
    private var identifier = UIBackgroundTaskIdentifier.invalid

    /// 开始一段后台时间，返回结束它的闭包。闭包调多次也只结束一次；时间用完时系统也会调它
    static func begin(_ name: String) -> @MainActor () -> Void {
        let activity = BackgroundActivity()
        activity.identifier = UIApplication.shared.beginBackgroundTask(withName: name) { activity.end() }
        return { activity.end() }
    }

    private func end() {
        guard identifier != .invalid else { return }
        UIApplication.shared.endBackgroundTask(identifier)
        identifier = .invalid
    }
}
