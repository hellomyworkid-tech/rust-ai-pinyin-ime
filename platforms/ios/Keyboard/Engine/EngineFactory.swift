import Foundation
import os

/// 键盘用的是哪份词库
enum LexiconSource: Equatable {
    /// App 下载、解压好的完整词库（App Group 的 Lexicon 目录）
    case downloaded(URL)
    /// 调试构建打在键盘包里的完整词库
    case bundledFull(URL)
    /// 包里的基础词库：完整词库下完之前先能打中文
    case fallback(URL)

    var url: URL {
        switch self {
        case .downloaded(let url), .bundledFull(let url), .fallback(let url): return url
        }
    }

    var isComplete: Bool {
        if case .fallback = self { return false }
        return true
    }
}

/// 引擎只从这里创建。
enum EngineFactory {
    private static let log = Logger(subsystem: "com.zengji.aipinyin.keyboard", category: "engine")

    /// 下载的词库打不开（文件坏了，或格式和这一版的引擎对不上）：记下是哪个文件，换了新文件之前不再用它
    private static var unreadableLexicon: (url: URL, modified: Date?)?

    private static func isUnreadable(_ url: URL) -> Bool {
        guard let unreadable = unreadableLexicon, unreadable.url == url else { return false }
        return unreadable.modified == url.modificationDate
    }

    /// 键盘用哪份词库，按顺序：
    /// 1. App 下载、解压好的完整词库（见 LexiconCatalog），打不开的不算；
    /// 2. 调试构建打在键盘包里的完整词库 merged_lexicon.bin（scripts/build-rust.sh 生成）。
    ///    Release 构建不打它：词库来自雾凇拼音，GPL-3.0-only，不放进 App Store 的安装包；
    /// 3. 包里的基础词库 fallback_lexicon.bin（宽松协议的小词库）。
    /// 都没有时返回 nil，键盘只能打英文。键盘每次出现时都会再问一次：App 刚下完完整词库，就换新引擎
    static func lexiconSource(lexiconDirectory: URL? = AppGroup.lexiconDirectory,
                              bundle: Bundle = .main) -> LexiconSource? {
        if let url = LexiconCatalog.installedLexiconURL(in: lexiconDirectory), !isUnreadable(url) { return .downloaded(url) }
        if let url = bundle.url(forResource: "merged_lexicon", withExtension: "bin") { return .bundledFull(url) }
        if let url = bundle.url(forResource: "fallback_lexicon", withExtension: "bin") { return .fallback(url) }
        return nil
    }

    /// 键盘同目录已下载好的三元语言模型 URL（供检测更新并自动重载引擎）
    static func trigramLMURL(lexiconDirectory: URL? = AppGroup.lexiconDirectory) -> URL? {
        LexiconCatalog.installedTrigramLMURL(in: lexiconDirectory)
    }

    private static let appSupportDirectory: URL? = FileManager.default
        .urls(for: .applicationSupportDirectory, in: .userDomainMask)
        .first?
        .appendingPathComponent("AIPinyin", isDirectory: true)

    /// 个人词频存在键盘自己的容器里：没有「允许完全访问」时键盘写不了 App Group，自己的容器始终可写
    static var userDictionaryURL: URL? { appSupportDirectory?.appendingPathComponent("user_dict.json") }

    /// 未上屏组合的暂存快照（切应用、截图或收起键盘后回到同一输入框时恢复），同样存在键盘自己的容器里
    static var pendingCompositionsURL: URL? { appSupportDirectory?.appendingPathComponent("pending_compositions.json") }

    /// 未开启「允许完全访问」时，键盘快捷面板修改的设置保存在键盘自己的容器里
    static var keyboardSettingsURL: URL? { appSupportDirectory?.appendingPathComponent("settings_override.json") }

    /// 用户关掉过更新提示的词库、模型版本（见 KeyboardNotice）
    static var dismissedUpdatesURL: URL? { appSupportDirectory?.appendingPathComponent("dismissed_updates.json") }

    /// 键盘生命周期与耗时的滚动诊断记录（上限 64KB × 2，不含任何用户输入内容），可直接经 devicectl 从键盘容器拉回
    static var traceLogURL: URL? { appSupportDirectory?.appendingPathComponent("trace.log") }

    private static let disposeQueue = DispatchQueue(label: "com.zengji.aipinyin.engine-dispose", qos: .utility)

    /// 控制器销毁或切换词库时，在主线程先摘除回调，再把引擎对象的最终析构（含个人词库写盘同步等待）移交后台队列
    static func disposeAsync(_ engine: IMEEngine?) {
        guard let engine else { return }
        engine.prepareForAsyncDispose()
        disposeQueue.async {
            withExtendedLifetime(engine) {}
        }
    }

    /// `next`：下载的词库打不开时换哪份
    static func makeEngine(source: LexiconSource?, next: () -> LexiconSource? = { lexiconSource() }) -> IMEEngine {
        let start = KeyboardTrace.now
        let engine = createEngine(source: source, next: next)
        KeyboardTrace.event("engine.created", "type=\(type(of: engine)) \(KeyboardTrace.ms(since: start))ms")
        return engine
    }

    private static func createEngine(source: LexiconSource?, next: () -> LexiconSource?) -> IMEEngine {
        guard let source else {
            #if DEBUG
            // 调试构建里找不到词库（工程的构建检查本应拦住）：用假引擎，界面照样能调
            return MockEngine()
            #else
            // 还没下载完整词库，包里也没有基础词库
            log.error("没有可用的词库")
            return PassthroughEngine()
            #endif
        }
        do {
            return try RustEngine(lexiconURL: source.url, userDictionaryURL: userDictionaryURL)
        } catch {
            log.fault("引擎创建失败：\(error.localizedDescription, privacy: .public)")
            KeyboardTrace.event("engine.failed", source.url.lastPathComponent)
            guard case .downloaded(let url) = source else { return PassthroughEngine() }
            unreadableLexicon = (url, url.modificationDate)
            return createEngine(source: next(), next: { nil })
        }
    }
}

/// 引擎起不来时的替身：什么都不处理，键盘退化成只能打英文字母和符号，但不会显示假候选。
final class PassthroughEngine: IMEEngine {
    var onAsyncUpdate: (() -> Void)?
    var onChoiceRequest: ((IMEChoiceRequest) -> Void)?
    var onChoiceCancel: ((UInt64) -> Void)?
    /// 没有引擎就没有中文，始终按英文处理
    let isEnglishMode = true
    let isComposing = false
    let isLocalModelLoaded = false

    func handle(_ key: IMEKey) -> IMEResult { key == .toggleChineseEnglish ? .update(.idle) : .passThrough }
    func selectCandidate(at globalIndex: Int) -> IMEResult { .passThrough }
    func candidates(from offset: Int, count: Int) -> [IMECandidate] { [] }
    func tapSyllable(at index: Int) -> IMEResult { .passThrough }
    func commitFullSentence() -> IMEResult { .passThrough }
    func currentView() -> IMEView { .idle }
    func refreshAfterAI() -> IMEView { .idle }
    func setContext(_ textBeforeCursor: String?) {}
    func reset() {}
    func deliverChoice(id: UInt64, text: String?) {}
    func apply(_ settings: IMESettings) {}
    func reloadUserDictionaryIfChanged() -> Bool { false }
    func loadLocalModel(at url: URL) throws { throw CocoaError(.featureUnsupported) }
    func unloadLocalModel() {}
}
