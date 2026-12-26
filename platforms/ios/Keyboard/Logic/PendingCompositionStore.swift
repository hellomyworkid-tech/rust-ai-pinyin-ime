import Foundation

/// 暂存未完成的拼音组合快照（切应用、截图、收起键盘或临时切到别的输入框后，回到原输入框时恢复继续选字）。
///
/// 匹配策略：
/// 1. 优先按 `UITextDocumentProxy.documentIdentifier` 精确匹配；
/// 2. SwiftUI `TextField`、部分网页或跨应用恢复时，同一输入框重新聚焦会分配新的 `documentIdentifier`，
///    此时回退匹配最近一条 `FieldTraits`（键盘类型与回车键类型）一致且光标前上文后缀一致的快照；
///    同一页面从输入框 A 直接点到另一个空白中文输入框 B 时，通过 `excludingFallbackID` 排除刚离开的 A，
///    避免把 A 的未完成拼音带进 B，等点回 A 时再恢复。
final class PendingCompositionStore {
    struct Entry: Codable, Equatable {
        let documentID: String
        let snapshot: String
        let keyboardTypeRaw: Int
        let returnKeyTypeRaw: Int
        let contextTail: String
        let savedAt: Date
        /// 快照所属输入布局（true = 九宫格 T9，false = 26 键；旧版文件缺省为 nil，按快照内容推断）。
        /// 26 键上换过拼音方案的不用在这里管：方案记在快照里，对不上时引擎不收
        let isT9: Bool?

        var effectiveIsT9: Bool {
            if let isT9 { return isT9 }
            return PendingCompositionStore.inferIsT9(from: snapshot)
        }
    }

    /// 从快照字符串推断其是否为九宫格（T9）快照（优先读 JSON 中的 `t9_mode`，否则按 `input_buffer` 或纯串判断）
    static func inferIsT9(from snapshot: String) -> Bool {
        if let data = snapshot.data(using: .utf8),
           let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
            if let flag = obj["t9_mode"] as? Bool {
                return flag
            }
            if let buf = obj["input_buffer"] as? String {
                return isT9Buffer(buf)
            }
        }
        return isT9Buffer(snapshot)
    }

    private static func isT9Buffer(_ s: String) -> Bool {
        guard !s.isEmpty else { return false }
        var hasDigit = false
        for b in s.utf8 {
            if b >= UInt8(ascii: "2") && b <= UInt8(ascii: "9") {
                hasDigit = true
            } else if b != UInt8(ascii: "'") {
                return false
            }
        }
        return hasDigit
    }

    /// 超过有效期的未完成组合自动丢弃，避免很久以前留下的半截拼音突然冒出来
    static let defaultTTL: TimeInterval = 15 * 60
    /// 光标前没有上文（空白输入框）时，回退匹配只认这么近的快照：空白输入框之间无法区分，
    /// 放宽了会把一个 App 里没打完的拼音带进另一个 App 的空白输入框
    static let emptyContextFallbackWindow: TimeInterval = 2 * 60
    /// 最多保留最近几个输入框的快照，文件始终很小
    static let defaultMaxEntries = 8
    private static let contextTailLimit = 16

    private let fileURLProvider: () -> URL?
    private lazy var resolvedFileURL: URL? = fileURLProvider()
    private var fileURL: URL? { resolvedFileURL }
    private let ttl: TimeInterval
    private let maxEntries: Int
    private var entries: [String: Entry] = [:]
    private var loadedFromDisk = false

    init(fileURL: @autoclosure @escaping () -> URL? = nil, ttl: TimeInterval = PendingCompositionStore.defaultTTL,
         maxEntries: Int = PendingCompositionStore.defaultMaxEntries) {
        self.fileURLProvider = fileURL
        self.ttl = ttl
        self.maxEntries = max(1, maxEntries)
    }

    /// 快速判断是否可能存在未完成快照：无文件时直接返回 false，冷启动无需触发宿主进程 `documentContextBeforeInput` XPC
    var mayHaveEntries: Bool {
        if loadedFromDisk && entries.isEmpty {
            guard let fileURL else { return false }
            return FileManager.default.fileExists(atPath: fileURL.path)
        }
        if !entries.isEmpty { return true }
        guard let fileURL else { return false }
        return FileManager.default.fileExists(atPath: fileURL.path)
    }

    private static func storageKey(for documentID: UUID, isT9: Bool) -> String {
        "\(documentID.uuidString)#\(isT9 ? "t9" : "qw")"
    }

    private func matchingKey(for documentID: UUID, isT9: Bool?) -> String? {
        let bareKey = documentID.uuidString
        if let isT9 {
            let scoped = Self.storageKey(for: documentID, isT9: isT9)
            if entries[scoped] != nil {
                return scoped
            }
            if let legacy = entries[bareKey], legacy.effectiveIsT9 == isT9 {
                return bareKey
            }
            return nil
        }
        let candidates = [
            Self.storageKey(for: documentID, isT9: true),
            Self.storageKey(for: documentID, isT9: false),
            bareKey,
        ]
        return candidates
            .compactMap { k in entries[k].map { (k, $0.savedAt) } }
            .max { $0.1 < $1.1 }?
            .0
    }

    /// 当前 `documentID` 是否在暂存表里有未过期且布局匹配的精确记录（只读磁盘小文件，绝不触发宿主 `documentContextBeforeInput` XPC）
    func hasExactEntry(for documentID: UUID, isT9: Bool? = nil, now: Date = Date()) -> Bool {
        guard mayHaveEntries else { return false }
        reloadFromDiskIfAvailable()
        guard let key = matchingKey(for: documentID, isT9: isT9),
              let entry = entries[key] else {
            return false
        }
        return now.timeIntervalSince(entry.savedAt) <= ttl
    }

    /// 保存某个输入框当前的未完成组合快照（按 `(documentID, isT9)` 分槽，避免另一布局的新草稿覆盖原布局保留的未完成组合）
    func save(_ snapshot: String, for documentID: UUID, traits: FieldTraits = FieldTraits(),
              isT9: Bool? = nil, contextBefore: String? = nil, now: Date = Date()) {
        guard !snapshot.isEmpty else {
            remove(for: documentID, matchingIsT9: isT9)
            return
        }
        reloadFromDiskIfAvailable()
        pruneExpired(now: now)
        let bareID = documentID.uuidString
        let tail = String((contextBefore ?? "").suffix(Self.contextTailLimit))
        let resolvedIsT9 = isT9 ?? Self.inferIsT9(from: snapshot)
        let scopedKey = Self.storageKey(for: documentID, isT9: resolvedIsT9)
        // 若旧版裸 key 存的是同布局条目，迁移到带布局后缀的槽位；若属于另一布局则原样保留
        if let legacy = entries[bareID], legacy.effectiveIsT9 == resolvedIsT9 {
            entries.removeValue(forKey: bareID)
        }
        entries[scopedKey] = Entry(
            documentID: bareID,
            snapshot: snapshot,
            keyboardTypeRaw: traits.keyboardType.rawValue,
            returnKeyTypeRaw: traits.returnKeyType.rawValue,
            contextTail: tail,
            savedAt: now,
            isT9: resolvedIsT9
        )
        trimToMaxEntries()
        persistToDisk()
    }

    /// 取出并移除与当前输入框及当前输入布局（全键盘/九宫格）匹配的暂存快照；不存在、已过期或布局不匹配时返回 nil。
    /// 当同一输入框存在另一种布局的暂存快照时，保留原记录不移除，待用户切回原布局后仍可恢复。
    /// `contextBefore` 按需惰性求值：精确命中同一 `documentIdentifier` 或全部过期时，不触发宿主 `documentContextBeforeInput` XPC
    func take(for documentID: UUID, traits: FieldTraits = FieldTraits(), isT9: Bool? = nil,
              contextBefore: @autoclosure () -> String? = nil, excludingFallbackID: UUID? = nil,
              now: Date = Date()) -> String? {
        reloadFromDiskIfAvailable()
        let pruned = pruneExpired(now: now)

        if let exactKey = matchingKey(for: documentID, isT9: isT9),
           let exact = entries.removeValue(forKey: exactKey) {
            persistToDisk()
            return exact.snapshot
        }

        // 若同一输入框仅存在另一种布局的精确快照，保留它且不落入跨框回退匹配
        if let isT9, matchingKey(for: documentID, isT9: !isT9) != nil {
            if pruned { persistToDisk() }
            return nil
        }

        guard !entries.isEmpty else {
            if pruned {
                persistToDisk()
            }
            return nil
        }

        let excludedDocID = excludingFallbackID?.uuidString
        let currentContext = contextBefore() ?? ""
        let fallbackKey = entries
            .filter { _, entry in
                guard entry.documentID != excludedDocID else { return false }
                if let isT9, entry.effectiveIsT9 != isT9 { return false }
                guard entry.keyboardTypeRaw == traits.keyboardType.rawValue,
                      entry.returnKeyTypeRaw == traits.returnKeyType.rawValue else {
                    return false
                }
                if entry.contextTail.isEmpty {
                    return currentContext.isEmpty
                        && now.timeIntervalSince(entry.savedAt) <= Self.emptyContextFallbackWindow
                }
                return currentContext.hasSuffix(entry.contextTail)
            }
            .max { $0.value.savedAt < $1.value.savedAt }?
            .key

        if let fallbackKey, let matched = entries.removeValue(forKey: fallbackKey) {
            persistToDisk()
            return matched.snapshot
        }

        if pruned {
            persistToDisk()
        }
        return nil
    }

    /// 清掉某个输入框暂存的快照（组合已上屏或删空时调用；没有记录时不产生磁盘写入）。
    /// 当传入 `matchingIsT9` 时仅清理匹配该布局的快照，避免切布局后离开空闲输入框时误删另一种布局保留的快照。
    /// 每次都重读文件：别的宿主进程里的键盘可能已经取走或改过记录，不能用内存里的旧副本写回去
    func remove(for documentID: UUID, matchingIsT9: Bool? = nil) {
        let bareKey = documentID.uuidString
        let hasDiskFile = fileURL.map { FileManager.default.fileExists(atPath: $0.path) } ?? false
        if hasDiskFile {
            reloadFromDiskIfAvailable()
        } else {
            loadedFromDisk = true
        }
        var removed = false
        if let matchingIsT9 {
            let scoped = Self.storageKey(for: documentID, isT9: matchingIsT9)
            if entries.removeValue(forKey: scoped) != nil {
                removed = true
            }
            if let legacy = entries[bareKey], legacy.effectiveIsT9 == matchingIsT9 {
                entries.removeValue(forKey: bareKey)
                removed = true
            }
        } else {
            for k in [
                Self.storageKey(for: documentID, isT9: true),
                Self.storageKey(for: documentID, isT9: false),
                bareKey,
            ] {
                if entries.removeValue(forKey: k) != nil {
                    removed = true
                }
            }
        }
        if removed && hasDiskFile {
            persistToDisk()
        }
    }

    /// 丢掉过期的快照（键盘启动时调用）：键盘很久不再打开时，残留的未完成输入也不会一直留在磁盘上
    func purgeExpired(now: Date = Date()) {
        guard let fileURL, FileManager.default.fileExists(atPath: fileURL.path) else { return }
        reloadFromDiskIfAvailable()
        if pruneExpired(now: now) {
            persistToDisk()
        }
    }

    // MARK: - 内部

    @discardableResult
    private func pruneExpired(now: Date) -> Bool {
        let before = entries.count
        entries = entries.filter { now.timeIntervalSince($0.value.savedAt) <= ttl }
        return entries.count != before
    }

    private func trimToMaxEntries() {
        guard entries.count > maxEntries else { return }
        let sortedKeys = entries
            .sorted { $0.value.savedAt > $1.value.savedAt }
            .prefix(maxEntries)
            .map(\.key)
        let keep = Set(sortedKeys)
        entries = entries.filter { keep.contains($0.key) }
    }

    private func reloadFromDiskIfAvailable() {
        loadedFromDisk = true
        guard let fileURL,
              let data = try? Data(contentsOf: fileURL),
              let decoded = try? JSONDecoder().decode([String: Entry].self, from: data) else {
            if let fileURL, !FileManager.default.fileExists(atPath: fileURL.path) {
                entries = [:]
            }
            return
        }
        entries = decoded
    }

    private func persistToDisk() {
        guard var fileURL else { return }
        let fm = FileManager.default
        if entries.isEmpty {
            try? fm.removeItem(at: fileURL)
            return
        }
        let dir = fileURL.deletingLastPathComponent()
        try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
        guard let data = try? JSONEncoder().encode(entries) else { return }
        // 未上屏的输入属于隐私：设备锁定后不可读，也不进 iCloud / 电脑备份
        guard (try? data.write(to: fileURL, options: [.atomic, .completeFileProtectionUnlessOpen])) != nil else {
            return
        }
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? fileURL.setResourceValues(values)
    }
}
