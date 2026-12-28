import Foundation

/// 文件协调与 JSON 合并在后台串行执行，不在主线程等待 iCloud Drive 下载。
enum FolderMerge {
    struct SettingsFile: Codable {
        var settings: IMESettings // 包含 cloudAPIKey 和 cloudASRAPIKey
        var updatedAt: TimeInterval
    }

    static func phrases(_ local: [Phrase], _ remote: [Phrase]) -> [Phrase] {
        var result: [Phrase] = []
        var byText: [String: Int] = [:]
        var ids = Set<UUID>()
        for var item in local + remote.filter({ $0.localOnly != true }) where item.isValid {
            let text = item.trimmedText
            if let i = byText[text] {
                if !result[i].hasAlias { result[i].alias = item.trimmedAlias }
                if item.localOnly == true { result[i].localOnly = true }
                continue
            }
            // 同一 UUID 在两端分别编辑：保留两个不同正文，避免下一轮产生重复项。
            if !ids.insert(item.id).inserted { item.id = UUID(); ids.insert(item.id) }
            byText[text] = result.count
            result.append(item)
        }
        return result
    }

    static func run(local: URL, folder: URL) throws -> String {
        try FileManager.default.createDirectory(at: local, withIntermediateDirectories: true)
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let decoder = JSONDecoder()
        let status = try coordinate("settings.json", local, folder) { url, a, b in
            let settings = try a.map { try decoder.decode(IMESettings.self, from: $0) }
            let date = try a.map { _ in
                try url.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate?.timeIntervalSince1970 ?? 0
            } ?? 0
            let remote = try b.map { try decoder.decode(SettingsFile.self, from: $0) }
            if let remote, settings == nil || remote.updatedAt > date {
                guard settings != remote.settings || abs(date - remote.updatedAt) >= 0.00001 else { return (nil, nil, "设置一致", nil) }
                return (try encoder.encode(remote.settings), nil, "已拉取设置", remote.updatedAt)
            }
            if let remote, settings == remote.settings, abs(date - remote.updatedAt) < 0.00001 { return (nil, nil, "设置一致", nil) }
            let file = SettingsFile(settings: settings ?? IMESettings(), updatedAt: date)
            return (nil, try encoder.encode(file), "已上传设置", nil)
        }
        let count = try coordinate(UserDictionary.fileName, local, folder) { _, a, b in
            let left = try a.map { try decoder.decode(UserDictionary.self, from: $0) }
            let right = try b.map { try decoder.decode(UserDictionary.self, from: $0) }
            var merged = left ?? right ?? UserDictionary()
            if left != nil, let right { merged.merge(right) }
            let data = try encoder.encode(merged)
            return (left == merged || (left == nil && right == nil) ? nil : data,
                    right == merged ? nil : data, "\(merged.records.count)（自造词 \(merged.manualCount)）", nil)
        }
        let total = try coordinate("phrases.json", local, folder) { _, a, b in
            let left = try a.map { try decoder.decode([Phrase].self, from: $0) } ?? []
            let right = try b.map { try decoder.decode([Phrase].self, from: $0) } ?? []
            let merged = phrases(left, right)
            let shared = merged.filter { $0.localOnly != true }
            return (left == merged ? nil : try encoder.encode(merged),
                    b != nil && right == shared ? nil : try encoder.encode(shared), shared.count, nil)
        }
        return "\(status) · 词条 \(count) · 常用语 \(total)\n\(local.appendingPathComponent(UserDictionary.fileName).path)"
    }

    /// 同一协调窗口内读、合并、写回。Rust 通过 rename 写文件，不参与文件协调，提交前额外检查本地快照。
    private static func coordinate<T>(_ name: String, _ local: URL, _ folder: URL,
        merge: (URL, Data?, Data?) throws -> (Data?, Data?, T, TimeInterval?)) throws -> T {
        let localURL = local.appendingPathComponent(name)
        let remoteURL = folder.appendingPathComponent(name)
        var error: NSError?
        var result: Result<T, Error>?
        NSFileCoordinator().coordinate(writingItemAt: remoteURL, options: [], error: &error) { remote in
            result = Result {
                if (try? remote.resourceValues(forKeys: [.isSymbolicLinkKey]).isSymbolicLink) == true {
                    throw CocoaError(.fileReadNoPermission)
                }
                let b = try UserDictionary.readIfPresent(remote)
                let a = try UserDictionary.readIfPresent(localURL)
                let (newLocal, newRemote, summary, timestamp) = try merge(localURL, a, b)
                guard try UserDictionary.readIfPresent(localURL) == a else { throw CocoaError(.fileWriteFileExists) }
                try newLocal?.write(to: localURL, options: .atomic)
                // 保留来源版本，不能把下载时刻误判为一次本地编辑。
                if let timestamp {
                    try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSince1970: timestamp)],
                                                          ofItemAtPath: localURL.path)
                }
                try newRemote?.write(to: remote, options: .atomic)
                return summary
            }
        }
        if let error { throw error }
        guard let result else { throw CocoaError(.fileWriteUnknown) }
        return try result.get()
    }
}
