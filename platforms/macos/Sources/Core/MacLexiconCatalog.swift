import Foundation

/// macOS 版完整词库目录，与 iOS 版共用同一份 GitHub Release（AIMELX03 格式，GPL-3.0 开源合规）。
struct MacLexiconRelease: Identifiable, Equatable {
    let version: String
    let downloadURL: URL
    let bytes: Int64
    let sha256: String
    let installedBytes: Int64
    let installedSHA256: String
    let sources: String

    var id: String { "lexicon-\(version)" }
    var fileName: String { "\(MacLexiconCatalog.filePrefix)\(version).bin" }
}

enum MacLexiconCatalog {
    static let filePrefix = "merged_lexicon-"

    static let current = MacLexiconRelease(
        version: "2026.12.20",
        downloadURL: URL(string: "https://github.com/hellomyworkid-tech/rust-ai-pinyin-ime/releases/download/lexicon-2026.12.20/merged_lexicon-2026.12.20.bin.xz")!,
        bytes: 46_886_456,
        sha256: "b3c4dbab8149f8bcc244a3fbcf42356e80b5996cd326dc4fc40cb564133c04a5",
        installedBytes: 243_687_952,
        installedSHA256: "874a142d8298e9e5f8188820ade4d26f9c348a53bc7bc6d91a9c2ebdae8b3f7a",
        sources: "雾凇拼音 rime-ice 全量（188.3 万词 + 复合词双字补齐，GPL-3.0）+ Fcitx5 libime 二元语法与范式补齐（100 万 Bigram，LGPL-2.1+）"
    )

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
        let currentURL = directory.appendingPathComponent(current.fileName)
        if fileSize(currentURL, fileManager) == current.installedBytes {
            return (currentURL, current.version, true)
        }
        guard let names = try? fileManager.contentsOfDirectory(atPath: directory.path) else {
            return nil
        }
        let others: [(name: String, verStr: String, parts: [Int])] = names
            .filter { $0 != current.fileName }
            .compactMap { name in
                guard let parts = versionParts(ofFile: name) else { return nil }
                let verStr = String(name.dropFirst(filePrefix.count).dropLast(".bin".count))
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

    static func versionParts(ofFile name: String) -> [Int]? {
        guard name.hasPrefix(filePrefix), name.hasSuffix(".bin") else { return nil }
        let text = name.dropFirst(filePrefix.count).dropLast(".bin".count)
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
        for name in names where name.hasPrefix(filePrefix) && name.hasSuffix(".bin") && name != current.fileName {
            try? fileManager.removeItem(at: directory.appendingPathComponent(name))
        }
    }

    /// 候选窗顶栏轻量词库状态横幅：下载/校验中优先展示进度，未在下载且存在新版完整词库时提示可更新
    static func candidatePanelBanner(
        lexiconState: AssetTransferState,
        lexiconSource: LexiconSource?
    ) -> String? {
        switch lexiconState {
        case .downloading(let received, let total) where total > 0:
            let pct = Int(round(Double(received) * 100.0 / Double(total)))
            return "词库下载 \(pct)%"
        case .verifying(let msg):
            return msg
        default:
            if case .full(_, _, isLatest: false) = lexiconSource {
                return "有新版词库可更新"
            }
            return nil
        }
    }

    private static func fileSize(_ url: URL, _ fileManager: FileManager) -> Int64? {
        (try? fileManager.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.int64Value
    }
}
