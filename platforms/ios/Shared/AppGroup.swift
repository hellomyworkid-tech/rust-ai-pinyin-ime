import Foundation

/// App 与键盘扩展共享的容器。
///
/// 真机实测（iOS 27.2）：键盘在未开启「允许完全访问」时对 App Group **只读**——能读、能 mmap，不能写。
/// 所以这里的文件一律由 App 写、键盘读；键盘自己要写的东西（用户词频等）放在键盘自己的容器里。
enum AppGroup {
    // 下载暂存和键盘私有数据始终使用本地目录，不要求完全访问。
    static let localSupportDirectory = FileManager.default.urls(
        for: .applicationSupportDirectory, in: .userDomainMask
    ).first ?? URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true)
        .appendingPathComponent("Library/Application Support", isDirectory: true)

    static func profileEntitlements(in bundleURL: URL) -> [String: Any] {
        let profile = bundleURL.appendingPathComponent("embedded.mobileprovision")
        let closing = Data("</plist>".utf8)
        guard let data = try? Data(contentsOf: profile),
              let start = data.range(of: Data("<plist".utf8)),
              let end = data.range(of: closing, in: start.upperBound..<data.endIndex),
              let plist = try? PropertyListSerialization.propertyList(
                from: data.subdata(in: start.lowerBound..<end.upperBound), options: [], format: nil
              ) as? [String: Any],
              let entitlements = plist["Entitlements"] as? [String: Any] else { return [:] }
        return entitlements
    }

    private static func profileGroups(in bundleURL: URL) -> [String] {
        profileEntitlements(in: bundleURL)["com.apple.security.application-groups"] as? [String] ?? []
    }

    private static func resolveContainer() -> (url: URL, groupID: String?) {
        let bundle = Bundle.main
        let fm = FileManager.default
        var candidates = profileGroups(in: bundle.bundleURL)
        var appID = bundle.bundleIdentifier
        if bundle.bundleURL.pathExtension.lowercased() == "appex" {
            let parent = bundle.bundleURL.deletingLastPathComponent().deletingLastPathComponent()
            if parent.pathExtension.lowercased() == "app" {
                candidates += profileGroups(in: parent)
                appID = Bundle(url: parent)?.bundleIdentifier
            } else {
                appID = nil
            }
            if appID == nil, let id = bundle.bundleIdentifier, let dot = id.lastIndex(of: ".") {
                appID = String(id[..<dot])
            }
        }
        if let value = bundle.object(forInfoDictionaryKey: "APP_GROUP_ID") as? String {
            candidates.append(value)
        }
        if let id = appID, !id.isEmpty { candidates.append("group." + id) }
        candidates.append("group.com.zengji.aipinyin")
        var seen = Set<String>()
        for candidate in candidates {
            let id = candidate.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !id.isEmpty, seen.insert(id).inserted else { continue }
            if let url = fm.containerURL(forSecurityApplicationGroupIdentifier: id) {
                return (url, id)
            }
        }
        // 无 App Group 权限时，App 与键盘分别保存，不跨沙盒同步。
        return (localSupportDirectory, nil)
    }

    private static let container = resolveContainer()
    static var activeGroupID: String? { container.groupID }
    static var hasSharedContainer: Bool { activeGroupID != nil }
    static let root = container.url
    static let sharedDirectory: URL? = root.appendingPathComponent(
        hasSharedContainer ? "Library/Application Support/AIPinyin" : "AIPinyin", isDirectory: true)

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
