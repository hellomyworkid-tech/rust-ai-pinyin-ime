import Foundation
import Qwen3ASR
import CryptoKit
import Combine

private enum QwenInference {
    static func run(directory: URL, pcm: Data) async throws -> String {
        let samples = pcm.withUnsafeBytes { raw in
            raw.bindMemory(to: Int16.self).map { Float($0) / 32768 }
        }
        let model = try await Qwen3ASRModel.fromPretrained(modelId: QwenBundle.repository,
                                                          cacheDir: directory, offlineMode: true)
        try Task.checkCancellation()
        return try model.transcribeThrowing(audio: samples, sampleRate: 16000)
    }
}

private final class BundleProgress: NSObject, URLSessionDownloadDelegate {
    let update: @Sendable (Int64) -> Void
    init(_ update: @escaping @Sendable (Int64) -> Void) { self.update = update }
    func urlSession(_ session: URLSession, downloadTask: URLSessionDownloadTask, didFinishDownloadingTo location: URL) {}
    func urlSession(_ session: URLSession, downloadTask: URLSessionDownloadTask, didWriteData bytesWritten: Int64,
                    totalBytesWritten: Int64, totalBytesExpectedToWrite: Int64) { update(totalBytesWritten) }
}

@MainActor
final class QwenManager: ObservableObject {
    static let shared = QwenManager()
    @Published var progress: Double?
    @Published var message = ""
    @Published var installed = false
    @Published var pending = false
    @Published var recognizing = false
    @Published var result = ""
    private var work: Task<Void, Never>?
    private var generation = UUID()
    private let total = QwenBundle.files.reduce(Int64(0)) { $0 + $1.1 }
    var size: String { ByteCountFormatter.string(fromByteCount: total, countStyle: .file) }

    func refresh() {
        guard let dir = QwenBundle.directory, work == nil else { return }
        installed = QwenBundle.installed(dir)
        pending = QwenBundle.fresh(QwenBundle.audio(dir))
        result = QwenBundle.fresh(QwenBundle.result(dir)) ? ((try? String(contentsOf: QwenBundle.result(dir), encoding: .utf8)) ?? "") : ""
        let staging = dir.deletingLastPathComponent().appendingPathComponent("Qwen3-ASR.partial", isDirectory: true)
        try? FileManager.default.removeItem(at: staging)
    }

    func cancel() { work?.cancel() }
    func delete() {
        guard let dir = QwenBundle.directory, work == nil else { return }
        do { try FileManager.default.removeItem(at: dir); message = "" }
        catch { message = error.localizedDescription }
        refresh()
    }
    func discard() {
        guard let dir = QwenBundle.directory, work == nil else { return }
        try? FileManager.default.removeItem(at: QwenBundle.audio(dir))
        try? FileManager.default.removeItem(at: QwenBundle.result(dir))
        refresh()
    }

    private nonisolated static func verify(_ url: URL) async throws {
        let file = try FileHandle(forReadingFrom: url)
        defer { try? file.close() }
        var hash = SHA256()
        while let block = try file.read(upToCount: 1024 * 1024), !block.isEmpty {
            try Task.checkCancellation()
            hash.update(data: block)
        }
        let digest = hash.finalize().map { String(format: "%02x", $0) }.joined()
        guard digest == "70c7e67e588062adce4f10796e47ad42ead51c6671eda61a0987eae38ca95ddf" else {
            throw CocoaError(.fileReadCorruptFile)
        }
    }

    func download() {
        guard let dir = QwenBundle.directory, !installed, work == nil else { return }
        let id = UUID()
        generation = id
        progress = 0
        message = ""
        work = Task { [self] in
            let fm = FileManager.default
            var staging = dir.deletingLastPathComponent().appendingPathComponent("Qwen3-ASR.partial", isDirectory: true)
            defer {
                try? fm.removeItem(at: staging)
                progress = nil
                work = nil
                refresh()
            }
            do {
                try? fm.removeItem(at: staging)
                try fm.createDirectory(at: staging, withIntermediateDirectories: true)
                var values = URLResourceValues()
                values.isExcludedFromBackup = true
                try staging.setResourceValues(values)
                let revision = "bc441bd1e4295c1f42d9879f056049a925b6e013"
                var completed: Int64 = 0
                for (name, size) in QwenBundle.files {
                    try Task.checkCancellation()
                    let url = URL(string: "https://huggingface.co/\(QwenBundle.repository)/resolve/\(revision)/\(name)")!
                    let delegate = BundleProgress { [weak self, completed] bytes in
                        Task { @MainActor in
                            guard let self, self.generation == id, let old = self.progress else { return }
                            self.progress = max(old, Double(completed + min(size, bytes)) / Double(self.total))
                        }
                    }
                    let (temp, response) = try await URLSession.shared.download(from: url, delegate: delegate)
                    defer { try? fm.removeItem(at: temp) }
                    guard (response as? HTTPURLResponse)?.statusCode == 200,
                          (try fm.attributesOfItem(atPath: temp.path)[.size] as? NSNumber)?.int64Value == size else {
                        throw CocoaError(.fileReadCorruptFile)
                    }
                    if name == "model.safetensors" { try await Self.verify(temp) }
                    try Task.checkCancellation()
                    try fm.moveItem(at: temp, to: staging.appendingPathComponent(name))
                    completed += size
                }
                try Task.checkCancellation()
                if fm.fileExists(atPath: dir.path) { try fm.removeItem(at: dir) }
                try fm.moveItem(at: staging, to: dir)
            } catch { if !Task.isCancelled { message = error.localizedDescription } }
        }
    }

    func recognize() {
        guard let dir = QwenBundle.directory, work == nil, installed, QwenBundle.fresh(QwenBundle.audio(dir)) else { return }
        recognizing = true
        message = ""
        work = Task {
            defer { recognizing = false; work = nil; refresh() }
            do {
                let audio = QwenBundle.audio(dir)
                let pcm = try Data(contentsOf: audio)
                let text = try await QwenInference.run(directory: dir, pcm: pcm).trimmingCharacters(in: .whitespacesAndNewlines)
                try Task.checkCancellation()
                guard !text.isEmpty else { message = "没有识别到文字"; return }
                guard (try? Data(contentsOf: audio)) == pcm else { message = "录音已更换，请重试"; return }
                try Data(text.utf8).write(to: QwenBundle.result(dir), options: [.atomic, .completeFileProtection])
                try FileManager.default.removeItem(at: audio)
            } catch { if !Task.isCancelled { message = error.localizedDescription } }
        }
    }
}
