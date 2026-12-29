import Combine
import Foundation

@MainActor
final class FolderSyncManager: ObservableObject {
    @Published private(set) var name: String?
    @Published private(set) var lastSync: Date?
    @Published private(set) var message = ""
    @Published private(set) var running = false
    private weak var store: SettingsStore?
    private var pending: Task<Void, Never>?
    private var repeatSync = false
    private var bookmark: Data?
    private let defaults = UserDefaults.standard

    init() {
        bookmark = defaults.data(forKey: "folder.bookmark")
        name = defaults.string(forKey: "folder.name")
        lastSync = defaults.object(forKey: "folder.lastSync") as? Date
    }

    func start(_ store: SettingsStore) {
        self.store = store
        schedule()
    }

    func pickerFailed() { message = "无法打开文件夹，请返回同步页重试" }

    func bind(_ url: URL) {
        guard !running, url.startAccessingSecurityScopedResource() else {
            message = "无法访问，请重新选择文件夹"; return
        }
        defer { url.stopAccessingSecurityScopedResource() }
        do {
            let data = try Self.makeBookmark(url)
            defaults.set(data, forKey: "folder.bookmark")
            defaults.set(url.lastPathComponent, forKey: "folder.name")
            defaults.removeObject(forKey: "folder.lastSync")
            bookmark = data
            name = url.lastPathComponent
            lastSync = nil
            sync()
        } catch { message = "无法保存文件夹授权：\(error.localizedDescription)" }
    }

    func unbind() {
        guard !running else { return }
        pending?.cancel()
        for key in ["folder.bookmark", "folder.name", "folder.lastSync"] { defaults.removeObject(forKey: key) }
        bookmark = nil
        name = nil
        lastSync = nil
        message = "已取消绑定，文件未删除"
    }

    func schedule() {
        guard bookmark != nil else { return }
        pending?.cancel()
        pending = Task { [weak self] in
            do { try await Task.sleep(for: .milliseconds(600)) } catch { return }
            self?.sync()
        }
    }

    func sync() {
        pending?.cancel()
        guard let bookmark, let local = AppGroup.sharedDirectory, let store else { return }
        guard !running else { repeatSync = true; return }
        guard store.saveError == nil else { message = "请先解决设置保存错误"; return }
        running = true
        message = "同步中…"
        Task {
            defer {
                running = false
                if repeatSync { repeatSync = false; schedule() }
            }
            do {
                let result = try await Task.detached(priority: .utility) {
                    var stale = false
                    // iOS 的文档选择器授权随书签恢复，不使用仅 macOS 支持的 .withSecurityScope。
                    let folder = try URL(resolvingBookmarkData: bookmark, options: .withoutUI,
                                         relativeTo: nil, bookmarkDataIsStale: &stale)
                    guard folder.startAccessingSecurityScopedResource() else { throw CocoaError(.fileReadNoPermission) }
                    defer { folder.stopAccessingSecurityScopedResource() }
                    let renewed = stale ? try Self.makeBookmark(folder) : nil
                    let result = try FolderMerge.run(local: local, folder: folder)
                    return (result, renewed)
                }.value
                if let renewed = result.1 {
                    self.bookmark = renewed
                    defaults.set(renewed, forKey: "folder.bookmark")
                }
                lastSync = Date()
                defaults.set(lastSync, forKey: "folder.lastSync")
                message = result.0 + (AppGroup.hasSharedContainer ? "" : "；无 App Group，无法访问键盘私有词库")
            } catch { message = "同步失败：\(error.localizedDescription)；请检查文件或重新授权" }
            // 部分文件完成后另一个文件也可能失败，按实际落盘内容刷新。
            if store.saveError == nil, let url = AppGroup.settingsURL,
               let data = try? Data(contentsOf: url), let value = try? JSONDecoder().decode(IMESettings.self, from: data),
               value != store.settings {
                store.reload { value }
                store.iCloud.localSaved()
            }
        }
    }

    private nonisolated static func makeBookmark(_ url: URL) throws -> Data {
        try url.bookmarkData(options: .minimalBookmark, includingResourceValuesForKeys: nil, relativeTo: nil)
    }
}
