import Combine
import Foundation

protocol SettingsKVS: AnyObject {
    func data(forKey key: String) -> Data?
    func set(_ value: Any?, forKey key: String)
    func synchronize() -> Bool
}
extension NSUbiquitousKeyValueStore: SettingsKVS {}

/// 仅主 App 访问 KVS。授权开关和已处理的版本保存在本机，不随设置跨设备开启。
@MainActor
final class ICloudSyncManager: ObservableObject {
    struct Snapshot: Codable {
        let updatedAt: TimeInterval
        let settings: IMESettings // 包含选词和语音 API Key，不再另存一份
    }
    private static let key = "ime.settings.v1"
    private let defaults: UserDefaults
    private let provider: () -> SettingsKVS?
    private var kvs: SettingsKVS?
    private weak var store: SettingsStore?
    private var observer: NSObjectProtocol?
    private var bootstrap: Task<Void, Never>?
    private var initialSyncReceived = false
    @Published private(set) var iCloudSyncEnabled: Bool
    @Published private(set) var lastSync: Date?
    @Published private(set) var available = false
    @Published private(set) var message = ""

    init(defaults: UserDefaults = .standard, provider: @escaping () -> SettingsKVS? = {
        let entitlement = "com.apple.developer.ubiquity-kvstore-identifier"
        let profile = AppGroup.profileEntitlements(in: Bundle.main.bundleURL)
        guard let id = profile[entitlement] as? String, !id.isEmpty else { return nil }
        return NSUbiquitousKeyValueStore.default
    }) {
        self.defaults = defaults
        self.provider = provider
        iCloudSyncEnabled = defaults.bool(forKey: "iCloudSyncEnabled")
        lastSync = defaults.object(forKey: "ime.lastSync") as? Date
    }

    deinit {
        bootstrap?.cancel()
        if let observer { NotificationCenter.default.removeObserver(observer) }
    }

    func start(_ store: SettingsStore) {
        guard self.store == nil else { return }
        self.store = store
        guard let kvs = provider() else { return }
        self.kvs = kvs
        available = true
        observer = NotificationCenter.default.addObserver(
            forName: NSUbiquitousKeyValueStore.didChangeExternallyNotification, object: kvs, queue: .main
        ) { [weak self] note in
            let reason = note.userInfo?[NSUbiquitousKeyValueStoreChangeReasonKey] as? Int
            Task { @MainActor in self?.externalChange(reason) }
        }
        refresh()
    }

    func setEnabled(_ enabled: Bool) {
        guard available || !enabled else { return }
        iCloudSyncEnabled = enabled
        defaults.set(enabled, forKey: "iCloudSyncEnabled")
        bootstrap?.cancel()
        bootstrap = nil
        message = enabled ? "" : "已关闭自动同步"
        if enabled { refresh() }
    }

    func refresh() {
        guard iCloudSyncEnabled, let kvs else { return }
        guard kvs.synchronize() else { message = "iCloud 暂不可用，请检查登录状态"; return }
        reconcile()
    }

    func localSaved() {
        if iCloudSyncEnabled { reconcile(localEdit: true) }
    }

    func externalChange(_ reason: Int?) {
        if reason == NSUbiquitousKeyValueStoreAccountChange {
            setEnabled(false)
            lastSync = nil
            defaults.removeObject(forKey: "ime.lastSync")
            initialSyncReceived = false
            message = "iCloud 账户已变更，请重新确认是否开启同步"
            return
        }
        if reason == NSUbiquitousKeyValueStoreQuotaViolationChange {
            message = "iCloud 同步空间不足"
            return
        }
        if reason == NSUbiquitousKeyValueStoreInitialSyncChange { initialSyncReceived = true }
        if iCloudSyncEnabled { reconcile(external: true) }
    }

    func upload() { reconcile(manualUpload: true) }
    func download() { reconcile(manualDownload: true) }

    private func reconcile(localEdit: Bool = false, manualUpload: Bool = false, manualDownload: Bool = false, external: Bool = false) {
        guard let kvs, let store else { return }
        if manualUpload || manualDownload {
            guard kvs.synchronize() else { message = "iCloud 暂不可用"; return }
        }
        do {
            let remote = try kvs.data(forKey: Self.key).map { try JSONDecoder().decode(Snapshot.self, from: $0) }
            let previous = lastSync?.timeIntervalSince1970 ?? 0
            if !manualUpload, let remote, manualDownload || lastSync == nil || remote.updatedAt > previous {
                try store.applyRemote(remote.settings)
                record(remote.updatedAt, "已从 iCloud 拉取")
                return
            }
            if manualDownload { message = "未找到 iCloud 设置"; return }
            if !manualUpload {
                if let remote, (!localEdit && remote.updatedAt < previous) || remote.settings == store.settings { return }
                if external && remote != nil { return }
                // synchronize 只启动异步下载。冷缓存先等首次通知，期间的编辑也不能抢写。
                if remote == nil && !initialSyncReceived {
                    guard bootstrap == nil else { return }
                    message = "正在检查 iCloud 已有设置…"
                    bootstrap = Task { @MainActor [weak self] in
                        do { try await Task.sleep(for: .seconds(10)) } catch { return }
                        guard let self, self.iCloudSyncEnabled else { return }
                        self.bootstrap = nil
                        // 超时不等于云端为空，未收到首次同步通知时不能用空配置覆盖云端。
                        if self.kvs?.data(forKey: Self.key) != nil {
                            self.refresh()
                        } else {
                            self.message = "等待 iCloud 首次同步。确认云端为空时可手动上传。"
                        }
                    }
                    return
                }
            }
            guard store.saveError == nil else { message = "本地保存失败，未上传"; return }
            let stamp = max(Date().timeIntervalSince1970, max(previous, remote?.updatedAt ?? 0) + 0.001)
            let data = try JSONEncoder().encode(Snapshot(updatedAt: stamp, settings: store.settings))
            guard data.count < 1_048_576 else { message = "设置超过 iCloud 容量限制"; return }
            kvs.set(data, forKey: Self.key)
            record(stamp, "已提交至 iCloud，同步由系统完成")
        } catch {
            message = "设置解析或写入失败，未覆盖原数据"
        }
    }

    private func record(_ stamp: TimeInterval, _ result: String) {
        bootstrap?.cancel()
        bootstrap = nil
        lastSync = Date(timeIntervalSince1970: stamp)
        defaults.set(lastSync, forKey: "ime.lastSync")
        message = result
    }
}
