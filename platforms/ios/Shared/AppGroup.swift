import Foundation

/// App 与键盘扩展共享的容器。
///
/// 真机实测（iOS 27.2）：键盘在未开启「允许完全访问」时对 App Group **只读**——能读、能 mmap，不能写。
/// 所以这里的文件一律由 App 写、键盘读；键盘自己要写的东西（用户词频等）放在键盘自己的容器里。
enum AppGroup {
    private static func resolveContainer() -> (url: URL, shared: Bool) {
        let bundle = Bundle.main
        let fm = FileManager.default
        var candidates: [String] = []
        if let value = bundle.object(forInfoDictionaryKey: "APP_GROUP_ID") as? String {
            let id = value.trimmingCharacters(in: .whitespacesAndNewlines)
            if !id.isEmpty { candidates.append(id) }
        }
        if var id = bundle.bundleIdentifier {
            if (bundle.bundleURL.pathExtension.lowercased() == "appex" || id.lowercased().hasSuffix(".keyboard")),
               let dot = id.lastIndex(of: ".") {
                id = String(id[..<dot])
            }
            if !id.isEmpty { candidates.append("group." + id) }
        }
        candidates.append("group.com.zengji.aipinyin")
        var seen = Set<String>()
        for id in candidates where seen.insert(id).inserted {
            if let url = fm.containerURL(forSecurityApplicationGroupIdentifier: id) {
                return (url, true)
            }
        }
        // 无 App Group 权限时，App 与键盘分别保存，不跨沙盒同步。
        return (fm.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!, false)
    }

    private static let container = resolveContainer()
    static let root = container.url
    static let sharedDirectory: URL? = root.appendingPathComponent(
        container.shared ? "Library/Application Support/AIPinyin" : "AIPinyin", isDirectory: true)

    static var settingsURL: URL? { sharedDirectory?.appendingPathComponent("settings.json") }
    /// 键盘退场时写入的匿名纯数字性能诊断快照（仅在已开启「允许完全访问」时写入，App 侧只读展示）
    static var diagnosticsURL: URL? { sharedDirectory?.appendingPathComponent("diagnostics.json") }
    static var modelsDirectory: URL? { sharedDirectory?.appendingPathComponent("Models", isDirectory: true) }
    /// App 下载、解压好的完整词库（见 LexiconCatalog）
    static var lexiconDirectory: URL? { sharedDirectory?.appendingPathComponent("Lexicon", isDirectory: true) }

    #if DEBUG
    /// 仅调试构建：模拟器 UI 测试模拟已开启「允许完全访问」以测试原生 SwiftUI Link 跳转
    static var debugSimulateFullAccessURL: URL? {
        sharedDirectory?.appendingPathComponent(".debug-simulate-full-access")
    }
    /// 仅调试构建：模拟器 UI 测试模拟 iPhone Duo 展开内屏姿态
    static var debugSimulateUnfoldedURL: URL? {
        sharedDirectory?.appendingPathComponent(".debug-simulate-unfolded")
    }
    #endif
}
