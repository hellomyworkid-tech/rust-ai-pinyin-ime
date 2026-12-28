import Foundation

/// 与 crates/ime-core/src/user_dict.rs 的 serde 文件对应。旧版本可缺省的字段也允许缺省。
struct UserDictionary: Codable, Equatable {
    static let fileName = "user_dict.json"
    static var sharedURL: URL? { AppGroup.sharedDirectory?.appendingPathComponent(fileName) }
    var manualCount: Int { records.values.filter { $0.manual == true }.count }

    struct Record: Codable, Equatable {
        let text: String
        let code_key: String
        var dynamic_score: Float
        var last_updated_secs: UInt64
        var commit_count: UInt32
        var last_seq: UInt64?
        var explicit_count: UInt32?
        var syllable_code: String?
        var manual: Bool?

        func merged(with other: Self) -> Self {
            if self == other { return self }
            var result = last_updated_secs >= other.last_updated_secs ? self : other
            result.dynamic_score = max(dynamic_score, other.dynamic_score)
            result.commit_count = max(commit_count, other.commit_count)
            result.explicit_count = max(explicit_count ?? 0, other.explicit_count ?? 0)
            result.last_seq = max(last_seq ?? 0, other.last_seq ?? 0)
            result.manual = manual == true || other.manual == true
            result.syllable_code = result.syllable_code ?? syllable_code ?? other.syllable_code
            return result
        }
    }
    struct Choice: Codable, Equatable {
        let text: String
        let seq: UInt64
    }
    var records: [String: Record] = [:]
    var custom_words: [String: [String]] = [:]
    var user_bigrams: [String: Float] = [:]
    var decay_lambda: Float = 0.0000011
    var next_seq: UInt64? = 1
    var context_choices: [String: Choice]? = [:]

    mutating func merge(_ other: Self) {
        records.merge(other.records) { $0.merged(with: $1) }
        custom_words.merge(other.custom_words) { Array(Set($0 + $1)).sorted() }
        user_bigrams.merge(other.user_bigrams, uniquingKeysWith: max)
        next_seq = max(next_seq ?? 0, other.next_seq ?? 0)
        context_choices = (context_choices ?? [:]).merging(other.context_choices ?? [:]) {
            ($0.seq, $0.text) >= ($1.seq, $1.text) ? $0 : $1
        }
    }

    /// 无完全访问时容器可能可读不可写。先验证同目录创建/改名权限，再让 Rust 使用它。
    static func keyboardURL(privateURL: URL, sharedDirectory: URL?) -> URL {
        try? FileManager.default.createDirectory(at: privateURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        guard let directory = sharedDirectory else { return privateURL }
        let fm = FileManager.default
        let shared = directory.appendingPathComponent(fileName)
        do {
            try fm.createDirectory(at: directory, withIntermediateDirectories: true)
            let probe = directory.appendingPathComponent(".dict-\(UUID().uuidString)")
            try Data().write(to: probe, options: .atomic)
            try fm.removeItem(at: probe)
            if fm.fileExists(atPath: privateURL.path) {
                // 绑定云盘后 App 可能比键盘更早创建共享文件，不能丢掉旧设备的学习记录。
                let old = try Data(contentsOf: privateURL)
                if let current = try readIfPresent(shared) {
                    var combined = try JSONDecoder().decode(Self.self, from: current)
                    combined.merge(try JSONDecoder().decode(Self.self, from: old))
                    guard try Data(contentsOf: shared) == current else { return privateURL }
                    try JSONEncoder().encode(combined).write(to: shared, options: .atomic)
                } else {
                    _ = try JSONDecoder().decode(Self.self, from: old)
                    try old.write(to: shared, options: .withoutOverwriting)
                }
                // 保留备份，避免每次启动把已删除的记录再合回来。
                let backup = privateURL.appendingPathExtension("migrated")
                try? fm.removeItem(at: backup)
                try? fm.moveItem(at: privateURL, to: backup)
            }
            return shared
        } catch { return privateURL }
    }

    static func readIfPresent(_ url: URL) throws -> Data? {
        do { return try Data(contentsOf: url) }
        catch CocoaError.fileReadNoSuchFile { return nil }
    }
}

extension UserDictionary {
    mutating func forgetManual(_ key: String) {
        guard let record = records[key], record.manual == true else { return }
        records[key] = nil
        let code = record.code_key
        custom_words[code]?.removeAll { $0 == record.text }
        if custom_words[code]?.isEmpty == true { custom_words[code] = nil }
        context_choices = context_choices?.filter { !($0.key.hasSuffix("\t" + code) && $0.value.text == record.text) }
        user_bigrams = user_bigrams.filter { !$0.key.components(separatedBy: "\t").contains(record.text) }
    }
}
