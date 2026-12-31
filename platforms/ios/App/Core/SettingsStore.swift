import Foundation
import Combine

/// App 里改设置的唯一入口。每次改动立刻写进 App Group 的 settings.json，键盘下次出现时读到。
/// 开了「允许完全访问」时键盘的快捷面板也写这个文件，所以每次都在文件里最新的一份上改，不拿内存里的旧副本整份盖回去。
/// 写失败不吞掉，留在 saveError 里让界面提示。
@MainActor
final class SettingsStore: ObservableObject {
    @Published private(set) var settings: IMESettings
    @Published var saveError: String?

    private let read: () -> IMESettings?
    private let persist: (IMESettings) throws -> Void
    /// 上一次没存进去：内存里的比文件里的新
    private var hasUnsavedChange = false

    /// read 给出文件里现在的设置，读不出来是 nil，那时以内存里的为准
    init(initial: IMESettings, read: @escaping () -> IMESettings? = { nil },
         persist: @escaping (IMESettings) throws -> Void) {
        settings = initial
        self.read = read
        self.persist = persist
    }

    /// 读写 App Group 里的 settings.json
    static func live() -> SettingsStore {
        SettingsStore(initial: IMESettings.load(),
                      read: { AppGroup.settingsURL.flatMap(IMESettings.read(from:)) },
                      persist: { try $0.save() })
    }

    /// 改设置。没有变化就不写盘。
    /// automatic：下载完、删掉模型以后程序自己换的模型，不动用户在键盘里选的 AI 方式
    func update(automatic: Bool = false, _ change: (inout IMESettings) -> Void) {
        let latest = hasUnsavedChange ? settings : read() ?? settings
        var next = latest
        change(&next)
        next.countEdits(since: latest, automatic: automatic)
        if next != settings { settings = next }
        guard next != latest else { return }
        do {
            try persist(next)
            hasUnsavedChange = false
            saveError = nil
        } catch {
            hasUnsavedChange = true
            saveError = "设置没有保存成功：\(error.localizedDescription)"
        }
    }

    /// 重读一次设置：键盘的快捷面板可能改过，界面要跟上
    func reload() {
        guard let latest = read() else { return }
        hasUnsavedChange = false
        if latest != settings { settings = latest }
    }
}
