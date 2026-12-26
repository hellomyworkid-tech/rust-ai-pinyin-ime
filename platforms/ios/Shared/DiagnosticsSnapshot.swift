import Foundation

/// 键盘本机匿名性能与状态诊断快照（App 侧「关于 → 本地性能诊断」只读展示）。
///
/// 隐私边界：仅记录词库类型、AI 选词路由与纯数字的耗时、命中率、内存统计，
/// **绝不记录、存储或传输任何用户输入文字、拼音、候选词或上文内容**。
struct DiagnosticsSnapshot: Codable, Equatable {
    var updatedAt: Date
    var lexiconKind: String
    var aiRoute: String
    var totalKeystrokes: Int
    var decodeP50Ms: Double?
    var decodeP95Ms: Double?
    var totalAIWaits: Int
    var aiWaitP50Ms: Double?
    var aiWaitP95Ms: Double?
    var spaceCommits: Int
    var spaceHitRefreshed: Int
    var spaceAIPending: Int? = nil
    var spaceAIHeld: Int? = nil
    var spaceAINotApplied: Int? = nil
    var spaceAINotRequested: Int? = nil
    /// 收起键盘时，键盘进程用了多少内存、离系统的上限还有多少（MB）。模拟器没有上限，后一项是 nil
    var memoryUsedMB: Int? = nil
    var memoryAvailableMB: Int? = nil

    var spaceHitRatePercent: Int? {
        let eligible = spaceCommits - (spaceAINotRequested ?? 0)
        guard eligible > 0 else { return nil }
        return Int((Double(spaceHitRefreshed) / Double(eligible) * 100.0).rounded())
    }

    static func load(from url: URL? = AppGroup.diagnosticsURL) -> DiagnosticsSnapshot? {
        guard let url, let data = try? Data(contentsOf: url) else { return nil }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .iso8601
        return try? decoder.decode(DiagnosticsSnapshot.self, from: data)
    }

    /// 键盘退场时写盘；未开启「允许完全访问」导致 App Group 只读时静默跳过，绝不抛出或阻塞。
    static func save(_ snapshot: DiagnosticsSnapshot, to url: URL? = AppGroup.diagnosticsURL) {
        guard let url else { return }
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .iso8601
        guard let data = try? encoder.encode(snapshot) else { return }
        let fm = FileManager.default
        let dir = url.deletingLastPathComponent()
        if !fm.fileExists(atPath: dir.path) {
            try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
        }
        var target = url
        guard (try? data.write(to: target, options: .atomic)) != nil else { return }
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? target.setResourceValues(values)
    }

    static func clear(at url: URL? = AppGroup.diagnosticsURL) {
        guard let url else { return }
        try? FileManager.default.removeItem(at: url)
    }
}
