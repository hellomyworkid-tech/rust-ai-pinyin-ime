import Foundation

/// 空闲时顶栏上的提示：词库还没装好，或者词库、本地模型有新版。
///
/// 新版本的信息写在安装包里（LexiconCatalog、ModelCatalog）。App 升级后，键盘比一比装着的文件就知道旧不旧，不用联网，
/// 也不用等用户打开 App。更新要在 App 里做，所以这条提示排在下一词联想前面；不想更新的可以关掉，同一个版本不再提示。
enum KeyboardNotice: Equatable {
    /// 一份中文词库都没有，只能打英文
    case noLexicon
    /// 完整词库还没下载，先用安装包里的基础词库
    case basicLexicon
    /// 有新版的词库（三元语言模型在 App 里和词库一起更新，也算词库）和本地模型
    case update(lexicon: [LexiconRelease], model: LocalModel?)

    /// - model: 正在用的本地模型；没用本地模型时是 nil
    /// - dismissed: 用户关掉过提示的版本
    static func current(lexicon source: LexiconSource?,
                        trigramLM: URL?,
                        model: LocalModel?,
                        dismissed: @autoclosure () -> Set<String> = [],
                        lexiconDirectory: URL? = AppGroup.lexiconDirectory,
                        modelsDirectory: URL? = AppGroup.modelsDirectory,
                        currentLexicon: LexiconRelease = LexiconCatalog.current,
                        currentTrigramLM: LexiconRelease = LexiconCatalog.currentTrigramLM) -> KeyboardNotice? {
        var releases: [LexiconRelease] = []
        switch source {
        case nil: return .noLexicon
        case .fallback: return .basicLexicon
        case .bundledFull: break
        case .downloaded(let url):
            if LexiconCatalog.isOlderThanCurrent(url, current: currentLexicon) {
                releases.append(currentLexicon)
            }
            if trigramLM.map({ LexiconCatalog.isOlderThanCurrent($0, current: currentTrigramLM) }) ?? true {
                releases.append(currentTrigramLM)
            }
        }
        var model = model.flatMap { $0.hasUpdate(in: modelsDirectory) ? $0 : nil }
        guard !releases.isEmpty || model != nil else { return nil }

        // App 正在下载的、用户关掉过的，都不用再提示
        let dismissed = dismissed()
        releases.removeAll { dismissed.contains($0.id) || isDownloading($0.fileName, in: lexiconDirectory) }
        model = model.flatMap { dismissed.contains($0.id) || isDownloading($0.fileName, in: modelsDirectory) ? nil : $0 }
        return releases.isEmpty && model == nil ? nil : .update(lexicon: releases, model: model)
    }

    private static func isDownloading(_ fileName: String, in directory: URL?) -> Bool {
        directory.map { DownloadMarker.exists(for: fileName, in: $0) } ?? false
    }

    var text: String {
        switch self {
        case .noLexicon: return "还没有中文词库，打开 AI 拼音下载"
        case .basicLexicon: return "基础词库，打开 AI 拼音下载完整词库"
        case .update(let lexicon, let model):
            let what = model == nil ? "词库" : lexicon.isEmpty ? "本地模型" : "词库和模型"
            return "\(what)有新版，打开 AI 拼音更新"
        }
    }

    /// 地方不够放 `text` 时用的（手机开了「放大显示」，或旁边有「撤销删除」这类按钮）
    var shortText: String {
        switch self {
        case .noLexicon: return "还没有中文词库"
        case .basicLexicon: return "完整词库未下载"
        case .update(let lexicon, let model):
            return model == nil ? "词库有新版" : lexicon.isEmpty ? "模型有新版" : "词库和模型有新版"
        }
    }

    /// 点提示时打开 App 的哪一页：词库在首页，本地模型在「AI 选词」。两样都有时先去首页，那里两样都看得到
    var destination: URL {
        if case .update(let lexicon, _) = self, lexicon.isEmpty { return URL(string: "aipinyin://ai")! }
        return URL(string: "aipinyin://home")!
    }

    /// 能不能关掉。没有完整词库时打字明显不准，一直提示到装好为止
    var isDismissible: Bool { !dismissalIDs.isEmpty }

    private var dismissalIDs: Set<String> {
        guard case .update(let lexicon, let model) = self else { return [] }
        return Set(lexicon.map(\.id) + [model?.id].compactMap { $0 })
    }

    // MARK: - 关掉过的版本（存在键盘自己的容器里：没开「允许完全访问」时写不了 App Group）

    static func dismissed(at file: URL?) -> Set<String> {
        guard let file, let data = try? Data(contentsOf: file) else { return [] }
        return (try? JSONDecoder().decode(Set<String>.self, from: data)) ?? []
    }

    func dismiss(at file: URL?) {
        guard let file, let data = try? JSONEncoder().encode(Self.dismissed(at: file).union(dismissalIDs)) else { return }
        try? FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? data.write(to: file, options: .atomic)
    }
}
