import Foundation

/// macOS 版词库目录下的资产类型（均因 GPL-3.0 / LGPL-2.1+ 不打进安装包，按需从 GitHub Release 下载并校验）。
enum MacLexiconArtifactKind: Equatable {
    case lexicon
    case trigramLM

    var idPrefix: String {
        switch self {
        case .lexicon: return "lexicon-"
        case .trigramLM: return "trigram-lm-"
        }
    }

    var filePrefix: String {
        switch self {
        case .lexicon: return MacLexiconCatalog.filePrefix
        case .trigramLM: return MacLexiconCatalog.trigramFilePrefix
        }
    }

    var displayName: String {
        switch self {
        case .lexicon: return "完整词库"
        case .trigramLM: return "三元语言模型"
        }
    }
}

/// macOS 版完整词库与三元语言模型目录，与 iOS 版共用同一份 GitHub Release（GPL-3.0 / LGPL-2.1+ 开源合规）。
struct MacLexiconRelease: Identifiable, Equatable {
    let version: String
    let downloadURL: URL
    let bytes: Int64
    let sha256: String
    let installedBytes: Int64
    let installedSHA256: String
    let sources: String
    let kind: MacLexiconArtifactKind

    init(
        version: String,
        downloadURL: URL,
        bytes: Int64,
        sha256: String,
        installedBytes: Int64,
        installedSHA256: String,
        sources: String,
        kind: MacLexiconArtifactKind = .lexicon
    ) {
        self.version = version
        self.downloadURL = downloadURL
        self.bytes = bytes
        self.sha256 = sha256
        self.installedBytes = installedBytes
        self.installedSHA256 = installedSHA256
        self.sources = sources
        self.kind = kind
    }

    var id: String { "\(kind.idPrefix)\(version)" }
    var fileName: String { "\(kind.filePrefix)\(version).bin" }
}

enum MacLexiconCatalog {
    static let filePrefix = "merged_lexicon-"
    static let trigramFilePrefix = "trigram_lm-"

    static let current = MacLexiconRelease(
        version: "2026.12.20",
        downloadURL: URL(string: "https://github.com/hellomyworkid-tech/rust-ai-pinyin-ime/releases/download/lexicon-2026.12.20/merged_lexicon-2026.12.20.bin.xz")!,
        bytes: 46_886_456,
        sha256: "b3c4dbab8149f8bcc244a3fbcf42356e80b5996cd326dc4fc40cb564133c04a5",
        installedBytes: 243_687_952,
        installedSHA256: "874a142d8298e9e5f8188820ade4d26f9c348a53bc7bc6d91a9c2ebdae8b3f7a",
        sources: "雾凇拼音 rime-ice 全量（188.3 万词 + 复合词双字补齐，GPL-3.0）+ Fcitx5 libime 二元语法与范式补齐（100 万 Bigram，LGPL-2.1+）",
        kind: .lexicon
    )

    static let currentTrigramLM = MacLexiconRelease(
        version: "2026.12.22",
        downloadURL: URL(string: "https://github.com/hellomyworkid-tech/rust-ai-pinyin-ime/releases/download/trigram-lm-2026.12.22/trigram_lm-2026.12.22.bin.xz")!,
        bytes: 25_844_100,
        sha256: "877a7ec98e5e8b96f30aacce6f163657da4aef44298ae8bc417ce1f69eea8f22",
        installedBytes: 52_620_030,
        installedSHA256: "60653919bfafe01ec8388cf5d79a82b098230a2acb544ede18f8e740a47ddb0d",
        sources: "Fcitx5 libime 中文三元语言模型（2026-06-29，LGPL-2.1+）+ 雾凇词库多音读音先验（GPL-3.0）",
        kind: .trigramLM
    )

    struct TrigramSource: Equatable {
        let url: URL
        let version: String
        let isLatest: Bool

        var summary: String {
            isLatest
                ? "三元语言模型 v\(version)（已就绪）"
                : "三元语言模型 v\(version)（有新版 \(MacLexiconCatalog.currentTrigramLM.version) 可更新）"
        }
    }

    enum LexiconSource: Equatable {
        case full(url: URL, version: String, isLatest: Bool)
        case fallback(url: URL)

        var url: URL {
            switch self {
            case .full(let url, _, _): return url
            case .fallback(let url): return url
            }
        }

        var summary: String {
            switch self {
            case .full(_, let version, true): return "完整词库 v\(version)（约 188 万词）"
            case .full(_, let version, false): return "完整词库 v\(version)（有新版 \(current.version) 可更新）"
            case .fallback: return "内置基础词库（6.5 万词，等待下载完整词库）"
            }
        }
    }

    static func installedFullLexicon(
        in directory: URL = AppPaths.shared.lexiconDirectory,
        current: MacLexiconRelease = current,
        fileManager: FileManager = .default
    ) -> (url: URL, version: String, isLatest: Bool)? {
        installedArtifact(in: directory, current: current, fileManager: fileManager)
    }

    static func installedTrigramLM(
        in directory: URL = AppPaths.shared.lexiconDirectory,
        current: MacLexiconRelease = currentTrigramLM,
        fileManager: FileManager = .default
    ) -> TrigramSource? {
        guard let found = installedArtifact(in: directory, current: current, fileManager: fileManager) else {
            return nil
        }
        return TrigramSource(url: found.url, version: found.version, isLatest: found.isLatest)
    }

    private static func installedArtifact(
        in directory: URL,
        current: MacLexiconRelease,
        fileManager: FileManager
    ) -> (url: URL, version: String, isLatest: Bool)? {
        let currentURL = directory.appendingPathComponent(current.fileName)
        if fileSize(currentURL, fileManager) == current.installedBytes {
            return (currentURL, current.version, true)
        }
        guard let names = try? fileManager.contentsOfDirectory(atPath: directory.path) else {
            return nil
        }
        let prefix = current.kind.filePrefix
        let others: [(name: String, verStr: String, parts: [Int])] = names
            .filter { $0 != current.fileName }
            .compactMap { name in
                guard let parts = versionParts(ofFile: name, prefix: prefix) else { return nil }
                let verStr = String(name.dropFirst(prefix.count).dropLast(".bin".count))
                return (name, verStr, parts)
            }
            .sorted { $0.parts.lexicographicallyPrecedes($1.parts) }
        guard let latestOther = others.last else { return nil }
        return (directory.appendingPathComponent(latestOther.name), latestOther.verStr, false)
    }

    static func resolveBestLexicon(
        in directory: URL = AppPaths.shared.lexiconDirectory,
        bundle: Bundle = .main,
        fileManager: FileManager = .default
    ) -> LexiconSource? {
        if let full = installedFullLexicon(in: directory, fileManager: fileManager) {
            return .full(url: full.url, version: full.version, isLatest: full.isLatest)
        }
        if let fallbackURL = bundle.url(forResource: "fallback_lexicon", withExtension: "bin") {
            return .fallback(url: fallbackURL)
        }
        return nil
    }

    static func versionParts(ofFile name: String, prefix: String = filePrefix) -> [Int]? {
        guard name.hasPrefix(prefix), name.hasSuffix(".bin") else { return nil }
        let text = name.dropFirst(prefix.count).dropLast(".bin".count)
        let parts = text.split(separator: ".", omittingEmptySubsequences: false).map { Int($0) }
        guard !parts.isEmpty, parts.allSatisfy({ $0 != nil }) else { return nil }
        return parts.compactMap { $0 }
    }

    static func removeOtherVersions(
        in directory: URL = AppPaths.shared.lexiconDirectory,
        keeping current: MacLexiconRelease = current,
        fileManager: FileManager = .default
    ) {
        guard let names = try? fileManager.contentsOfDirectory(atPath: directory.path) else { return }
        let prefix = current.kind.filePrefix
        for name in names where name.hasPrefix(prefix) && name.hasSuffix(".bin") && name != current.fileName {
            try? fileManager.removeItem(at: directory.appendingPathComponent(name))
        }
    }

    /// 候选窗顶栏轻量词库状态横幅：下载/校验中优先展示进度，未在下载且存在新版完整词库/语言模型时提示可更新
    static func candidatePanelBanner(
        lexiconState: AssetTransferState,
        lexiconSource: LexiconSource?,
        trigramState: AssetTransferState = .downloaded,
        trigramSource: TrigramSource? = nil
    ) -> String? {
        switch lexiconState {
        case .downloading(let received, let total) where total > 0:
            let pct = Int(round(Double(received) * 100.0 / Double(total)))
            return "词库下载 \(pct)%"
        case .verifying(let msg):
            return msg
        default:
            break
        }
        switch trigramState {
        case .downloading(let received, let total) where total > 0:
            let pct = Int(round(Double(received) * 100.0 / Double(total)))
            return "语言模型下载 \(pct)%"
        case .verifying(let msg):
            return msg
        default:
            break
        }
        if case .full(_, _, isLatest: false) = lexiconSource {
            return "有新版词库可更新"
        }
        if let trigramSource, !trigramSource.isLatest {
            return "有新版语言模型可更新"
        }
        return nil
    }

    private static func fileSize(_ url: URL, _ fileManager: FileManager) -> Int64? {
        (try? fileManager.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.int64Value
    }
}
