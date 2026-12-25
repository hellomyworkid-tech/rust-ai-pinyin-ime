import Compression
import CryptoKit
import Foundation

/// 后台流式 SHA-256 与 LZMA (.xz) 解压工具（零第三方依赖，直接调用 Apple Compression 与 CryptoKit）。
enum MacFileDigest {
    struct ExpandedFile: Sendable, Equatable {
        let bytes: Int64
        let sha256: String
    }

    struct Failure: Error, Sendable, Equatable {
        let message: String
    }

    static func sha256Hex(of url: URL) async -> String? {
        await Task.detached(priority: .utility) {
            guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
            defer { try? handle.close() }
            var hasher = SHA256()
            while true {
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

    static func expandXZ(from source: URL, to destination: URL) async -> Result<ExpandedFile, Failure> {
        await Task.detached(priority: .utility) {
            let fm = FileManager.default
            try? fm.removeItem(at: destination)
            guard fm.createFile(atPath: destination.path, contents: nil) else {
                return .failure(Failure(message: "无法创建目标文件"))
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
                try? fm.removeItem(at: destination)
                return .failure(Failure(message: error.localizedDescription))
            }
        }.value
    }
}

enum AssetTransferState: Equatable {
    case notDownloaded
    case downloading(received: Int64, total: Int64)
    case verifying(String)
    case downloaded
    case failed(String)

    var fraction: Double {
        switch self {
        case .downloading(let received, let total) where total > 0:
            return min(max(Double(received) / Double(total), 0.0), 1.0)
        case .verifying, .downloaded:
            return 1.0
        default:
            return 0.0
        }
    }

    var isBusy: Bool {
        switch self {
        case .downloading, .verifying: return true
        default: return false
        }
    }
}

/// 从几个镜像地址里挑一个能用的，第二个参数是文件应有的字节数
typealias MirrorChooser = @Sendable ([URL], Int64) async -> Result<URL, DownloadMirror.Unavailable>

/// macOS 词库与本地 GGUF 模型下载管理器（自动核对大小、SHA-256，词库流式解压 .xz 后原子替换）。
@MainActor
final class AssetDownloader: NSObject, ObservableObject {
    @Published private(set) var lexiconState: AssetTransferState = .notDownloaded
    @Published private(set) var trigramState: AssetTransferState = .notDownloaded
    @Published private(set) var modelStates: [String: AssetTransferState] = [:]

    var onLexiconInstalled: ((URL) -> Void)?
    var onTrigramLMInstalled: ((URL) -> Void)?
    var onModelInstalled: ((MacLocalModel, URL) -> Void)?
    var onModelRemoved: ((MacLocalModel) -> Void)?

    /// 从哪里下载。换了以后，正在下的马上改从新的源重新下，没下好的词库和语言模型也再试一次
    var source: DownloadSource {
        didSet {
            guard source != oldValue else { return }
            let running = activeTasks.values.map(\.kind) + choosingMirror.values.map(\.kind)
            for kind in running {
                stop(kind)
                begin(kind)
            }
            ensureLatestLexiconIfNeeded()
        }
    }

    private let paths: AppPaths
    private let fileManager = FileManager.default
    private let configuration: URLSessionConfiguration
    private lazy var session: URLSession = {
        let cfg = configuration
        cfg.waitsForConnectivity = true
        cfg.timeoutIntervalForRequest = 60
        cfg.timeoutIntervalForResource = 3600
        return URLSession(configuration: cfg, delegate: self, delegateQueue: nil)
    }()

    private enum TaskKind {
        case lexicon(MacLexiconRelease)
        case trigramLM(MacLexiconRelease)
        case model(MacLocalModel)

        var id: String {
            switch self {
            case .lexicon(let r), .trigramLM(let r): return r.id
            case .model(let m): return m.id
            }
        }

        /// 原站上的地址
        var downloadURL: URL {
            switch self {
            case .lexicon(let r), .trigramLM(let r): return r.downloadURL
            case .model(let m): return m.downloadURL
            }
        }

        var bytes: Int64 {
            switch self {
            case .lexicon(let r), .trigramLM(let r): return r.bytes
            case .model(let m): return m.bytes
            }
        }
    }

    private var activeTasks: [Int: (kind: TaskKind, task: URLSessionDownloadTask)] = [:]
    /// 正在挑镜像地址、还没开始下的。取消时清掉，挑好的地址回来时据此丢弃
    private var choosingMirror: [String: (kind: TaskKind, token: UUID)] = [:]
    private var verifyingIDs: Set<String> = []
    private let chooseMirror: MirrorChooser

    /// configuration、chooseMirror 在测试里换掉，不联网
    init(
        paths: AppPaths = .shared,
        source: DownloadSource = .original,
        configuration: URLSessionConfiguration = .default,
        chooseMirror: @escaping MirrorChooser = { await DownloadMirror.firstUsable(of: $0, bytes: $1) }
    ) {
        self.paths = paths
        self.source = source
        self.configuration = configuration
        self.chooseMirror = chooseMirror
        super.init()
        paths.ensureDirectoriesExist()
        cleanStalePartFiles()
        refreshDiskStates()
    }

    func refreshDiskStates() {
        let latest = MacLexiconCatalog.installedFullLexicon(in: paths.lexiconDirectory)
        if !lexiconState.isBusy {
            lexiconState = (latest?.isLatest == true) ? .downloaded : .notDownloaded
        }
        let latestTrigram = MacLexiconCatalog.installedTrigramLM(in: paths.lexiconDirectory)
        if !trigramState.isBusy {
            trigramState = (latestTrigram?.isLatest == true) ? .downloaded : .notDownloaded
        }
        for model in MacModelCatalog.all {
            let cur = modelStates[model.id] ?? .notDownloaded
            if !cur.isBusy {
                modelStates[model.id] = model.isDownloaded(in: paths.modelsDirectory) ? .downloaded : .notDownloaded
            }
        }
    }

    func ensureLatestLexiconIfNeeded() {
        refreshDiskStates()
        if lexiconState == .notDownloaded {
            startLexiconDownload()
        }
        if trigramState == .notDownloaded {
            startTrigramLMDownload()
        }
    }

    func startLexiconDownload(_ release: MacLexiconRelease = MacLexiconCatalog.current) {
        guard !lexiconState.isBusy else { return }
        begin(.lexicon(release))
    }

    func cancelLexiconDownload() {
        stop(.lexicon(MacLexiconCatalog.current))
    }

    func startTrigramLMDownload(_ release: MacLexiconRelease = MacLexiconCatalog.currentTrigramLM) {
        guard !trigramState.isBusy else { return }
        begin(.trigramLM(release))
    }

    func cancelTrigramLMDownload() {
        stop(.trigramLM(MacLexiconCatalog.currentTrigramLM))
    }

    func startModelDownload(_ model: MacLocalModel) {
        let cur = modelStates[model.id] ?? .notDownloaded
        guard !cur.isBusy else { return }
        begin(.model(model))
    }

    func cancelModelDownload(_ model: MacLocalModel) {
        stop(.model(model))
    }

    /// 开始下一项。选了镜像站就先挑一个能用的镜像地址
    private func begin(_ kind: TaskKind) {
        paths.ensureDirectoriesExist()
        setState(.downloading(received: 0, total: kind.bytes), of: kind)
        let mirrors = source == .mirror ? DownloadMirror.urls(for: kind.downloadURL) : []
        guard !mirrors.isEmpty else {
            startTask(kind, from: kind.downloadURL)
            return
        }
        let choose = chooseMirror
        let token = UUID()
        choosingMirror[kind.id] = (kind, token)
        Task { @MainActor [weak self] in
            let choice = await choose(mirrors, kind.bytes)
            guard let self, self.choosingMirror[kind.id]?.token == token else { return }
            self.choosingMirror[kind.id] = nil
            switch choice {
            case .success(let url):
                self.startTask(kind, from: url)
            case .failure(let reason):
                self.setState(.failed("下载失败：\(reason.message)"), of: kind)
            }
        }
    }

    private func startTask(_ kind: TaskKind, from url: URL) {
        let task = session.downloadTask(with: url)
        activeTasks[task.taskIdentifier] = (kind, task)
        task.resume()
    }

    /// 停掉一项：正在下的、在挑镜像地址的、在核对的都算。状态要先退回「没下载」，
    /// refreshDiskStates 不改正忙的项目，不退回的话会一直停在「正在下载」，再也点不了下载
    private func stop(_ kind: TaskKind) {
        choosingMirror[kind.id] = nil
        verifyingIDs.remove(kind.id)
        for (tid, entry) in activeTasks where entry.kind.id == kind.id {
            entry.task.cancel()
            activeTasks.removeValue(forKey: tid)
        }
        setState(.notDownloaded, of: kind)
        refreshDiskStates()
    }

    private func setState(_ state: AssetTransferState, of kind: TaskKind) {
        switch kind {
        case .lexicon: lexiconState = state
        case .trigramLM: trigramState = state
        case .model(let model): modelStates[model.id] = state
        }
    }

    func deleteModel(_ model: MacLocalModel) {
        cancelModelDownload(model)
        try? fileManager.removeItem(at: model.localURL(in: paths.modelsDirectory))
        modelStates[model.id] = .notDownloaded
        onModelRemoved?(model)
    }

    private func cleanStalePartFiles() {
        for dir in [paths.lexiconDirectory, paths.modelsDirectory, paths.stagingDirectory] {
            guard let names = try? fileManager.contentsOfDirectory(atPath: dir.path) else { continue }
            for name in names where name.hasSuffix(".part") || name.hasSuffix(".download") {
                try? fileManager.removeItem(at: dir.appendingPathComponent(name))
            }
        }
    }

    private func handleDownloadedFile(kind: TaskKind, stagedURL: URL) {
        let id = kind.id
        verifyingIDs.insert(id)
        switch kind {
        case .lexicon(let release):
            installXZArchive(release: release, stagedURL: stagedURL, id: id) { [weak self] state in
                self?.lexiconState = state
            } onInstalled: { [weak self] url in
                self?.onLexiconInstalled?(url)
            }

        case .trigramLM(let release):
            installXZArchive(release: release, stagedURL: stagedURL, id: id) { [weak self] state in
                self?.trigramState = state
            } onInstalled: { [weak self] url in
                self?.onTrigramLMInstalled?(url)
            }

        case .model(let model):
            modelStates[model.id] = .verifying("正在校验 SHA-256…")
            Task { @MainActor [weak self] in
                guard let self else { return }
                defer {
                    try? self.fileManager.removeItem(at: stagedURL)
                    self.verifyingIDs.remove(id)
                }
                guard let actualSize = (try? self.fileManager.attributesOfItem(atPath: stagedURL.path)[.size] as? NSNumber)?.int64Value,
                      actualSize == model.bytes else {
                    self.modelStates[model.id] = .failed("模型文件大小不符，请重试")
                    return
                }
                guard let sha = await MacFileDigest.sha256Hex(of: stagedURL), sha == model.sha256 else {
                    self.modelStates[model.id] = .failed("模型 SHA-256 校验失败")
                    return
                }
                guard self.verifyingIDs.contains(id) else { return }
                let finalURL = model.localURL(in: self.paths.modelsDirectory)
                do {
                    if self.fileManager.fileExists(atPath: finalURL.path) {
                        _ = try self.fileManager.replaceItemAt(finalURL, withItemAt: stagedURL)
                    } else {
                        try self.fileManager.moveItem(at: stagedURL, to: finalURL)
                    }
                    self.modelStates[model.id] = .downloaded
                    self.onModelInstalled?(model, finalURL)
                } catch {
                    self.modelStates[model.id] = .failed("保存模型失败：\(error.localizedDescription)")
                }
            }
        }
    }

    private func installXZArchive(
        release: MacLexiconRelease,
        stagedURL: URL,
        id: String,
        setState: @escaping @MainActor (AssetTransferState) -> Void,
        onInstalled: @escaping @MainActor (URL) -> Void
    ) {
        let name = release.kind.displayName
        setState(.verifying("正在校验\(name)压缩包…"))
        Task { @MainActor [weak self] in
            guard let self else { return }
            defer {
                try? self.fileManager.removeItem(at: stagedURL)
                self.verifyingIDs.remove(id)
            }
            guard let actualSize = (try? self.fileManager.attributesOfItem(atPath: stagedURL.path)[.size] as? NSNumber)?.int64Value,
                  actualSize == release.bytes else {
                setState(.failed("下载文件大小不符，请重试"))
                return
            }
            guard let sha = await MacFileDigest.sha256Hex(of: stagedURL), sha == release.sha256 else {
                setState(.failed("压缩包 SHA-256 校验失败"))
                return
            }
            guard self.verifyingIDs.contains(id) else { return }
            setState(.verifying("正在解压\(name)…"))
            let partURL = self.paths.lexiconDirectory.appendingPathComponent("\(release.fileName).\(UUID().uuidString).part")
            let expanded = await MacFileDigest.expandXZ(from: stagedURL, to: partURL)
            guard self.verifyingIDs.contains(id) else {
                try? self.fileManager.removeItem(at: partURL)
                return
            }
            switch expanded {
            case .failure(let err):
                try? self.fileManager.removeItem(at: partURL)
                setState(.failed("解压失败：\(err.message)"))
            case .success(let info):
                guard info.bytes == release.installedBytes && info.sha256 == release.installedSHA256 else {
                    try? self.fileManager.removeItem(at: partURL)
                    setState(.failed("解压后\(name)校验失败"))
                    return
                }
                let finalURL = self.paths.lexiconDirectory.appendingPathComponent(release.fileName)
                do {
                    if self.fileManager.fileExists(atPath: finalURL.path) {
                        _ = try self.fileManager.replaceItemAt(finalURL, withItemAt: partURL)
                    } else {
                        try self.fileManager.moveItem(at: partURL, to: finalURL)
                    }
                    MacLexiconCatalog.removeOtherVersions(in: self.paths.lexiconDirectory, keeping: release)
                    setState(.downloaded)
                    onInstalled(finalURL)
                } catch {
                    try? self.fileManager.removeItem(at: partURL)
                    setState(.failed("保存\(name)失败：\(error.localizedDescription)"))
                }
            }
        }
    }
}

extension AssetDownloader: URLSessionDownloadDelegate {
    nonisolated func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didWriteData bytesWritten: Int64,
        totalBytesWritten: Int64,
        totalBytesExpectedToWrite: Int64
    ) {
        let tid = downloadTask.taskIdentifier
        Task { @MainActor [weak self] in
            guard let self, let entry = self.activeTasks[tid] else { return }
            switch entry.kind {
            case .lexicon(let release):
                let expected = totalBytesExpectedToWrite > 0 ? totalBytesExpectedToWrite : release.bytes
                self.lexiconState = .downloading(received: totalBytesWritten, total: expected)
            case .trigramLM(let release):
                let expected = totalBytesExpectedToWrite > 0 ? totalBytesExpectedToWrite : release.bytes
                self.trigramState = .downloading(received: totalBytesWritten, total: expected)
            case .model(let model):
                let expected = totalBytesExpectedToWrite > 0 ? totalBytesExpectedToWrite : model.bytes
                self.modelStates[model.id] = .downloading(received: totalBytesWritten, total: expected)
            }
        }
    }

    nonisolated func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didFinishDownloadingTo location: URL
    ) {
        // 必须在回调返回前同步挪出系统临时文件，否则回调结束后会被 URLSession 立即删除
        let fm = FileManager.default
        let stagingDir = paths.stagingDirectory
        try? fm.createDirectory(at: stagingDir, withIntermediateDirectories: true)
        let staged = stagingDir.appendingPathComponent("\(UUID().uuidString).download")
        let moved: Bool
        do {
            try fm.moveItem(at: location, to: staged)
            moved = true
        } catch {
            moved = false
        }
        let tid = downloadTask.taskIdentifier
        let httpStatus = (downloadTask.response as? HTTPURLResponse)?.statusCode ?? 200
        Task { @MainActor [weak self] in
            guard let self, let entry = self.activeTasks.removeValue(forKey: tid) else {
                try? FileManager.default.removeItem(at: staged)
                return
            }
            guard moved, (200..<300).contains(httpStatus) else {
                try? FileManager.default.removeItem(at: staged)
                let msg = moved ? "服务器返回 HTTP \(httpStatus)" : "无法保存临时下载文件"
                switch entry.kind {
                case .lexicon: self.lexiconState = .failed(msg)
                case .trigramLM: self.trigramState = .failed(msg)
                case .model(let m): self.modelStates[m.id] = .failed(msg)
                }
                return
            }
            self.handleDownloadedFile(kind: entry.kind, stagedURL: staged)
        }
    }

    nonisolated func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        didCompleteWithError error: Error?
    ) {
        guard let error else { return }
        let tid = task.taskIdentifier
        let nsErr = error as NSError
        let cancelled = nsErr.domain == NSURLErrorDomain && nsErr.code == NSURLErrorCancelled
        let desc = error.localizedDescription
        Task { @MainActor [weak self] in
            guard let self, let entry = self.activeTasks.removeValue(forKey: tid) else { return }
            if cancelled {
                self.refreshDiskStates()
                return
            }
            switch entry.kind {
            case .lexicon:
                self.lexiconState = .failed("下载失败：\(desc)")
            case .trigramLM:
                self.trigramState = .failed("下载失败：\(desc)")
            case .model(let m):
                self.modelStates[m.id] = .failed("下载失败：\(desc)")
            }
        }
    }
}
