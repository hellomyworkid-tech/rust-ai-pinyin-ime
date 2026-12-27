import Foundation
import CoreFoundation

/// 同步的一条集合记录（常用语 / 剪贴板 / 用户词共用）。
/// `key` 是条目身份：常用语与剪贴板用 UUID 字符串，用户词用 `code\ttext`。
struct SyncItem: Codable, Equatable {
    var key: String
    /// Unix 毫秒时间戳：本地新增 / 修改时取本次同步时刻，远端条目沿用远端时间
    var updatedAt: Int64
    var deleted: Bool = false
    var text: String? = nil
    var alias: String? = nil
    /// 剪贴板记录时间（Unix 毫秒）
    var date: Int64? = nil
    var pinned: Bool? = nil
    /// 用户词编码
    var code: String? = nil
    /// 来源设备（Windows / iOS）：只标记剪贴板条目的出处，不参与内容比较
    var source: String? = nil

    init(key: String, updatedAt: Int64, deleted: Bool = false, text: String? = nil,
         alias: String? = nil, date: Int64? = nil, pinned: Bool? = nil, code: String? = nil,
         source: String? = nil) {
        self.key = key
        self.updatedAt = updatedAt
        self.deleted = deleted
        self.text = text
        self.alias = alias
        self.date = date
        self.pinned = pinned
        self.code = code
        self.source = source
    }

    /// 只比较内容字段（忽略时间戳与删除标记）
    func sameContent(as other: SyncItem) -> Bool {
        text == other.text && alias == other.alias && date == other.date
            && pinned == other.pinned && code == other.code
    }

    static func phrase(_ phrase: Phrase) -> SyncItem {
        SyncItem(key: phrase.id.uuidString, updatedAt: 0, text: phrase.text, alias: phrase.trimmedAlias)
    }

    static func clipboard(_ entry: ClipboardEntry) -> SyncItem {
        let ms = Int64((entry.date.timeIntervalSince1970 * 1000).rounded())
        return SyncItem(key: entry.id.uuidString, updatedAt: 0, text: entry.text,
                        date: ms, pinned: entry.pinned,
                        source: entry.source ?? SyncEngine.deviceName)
    }

    static func userWord(_ word: IMEUserWord) -> SyncItem {
        SyncItem(key: word.code + "\t" + word.text, updatedAt: 0, text: word.text, code: word.code)
    }
}

/// 网盘上的集合文档（phrases.json / clipboard.json / userwords.json）
struct SyncCollectionDoc: Codable {
    var version: Int = 1
    var updatedAt: Int64
    var device: String
    var items: [SyncItem]
}

/// 跨平台公共设置：双拼方案与模糊音（iOS 与 Windows 都会读写 common.json）
struct CommonSettings: Codable, Equatable {
    var shuangpin: String
    var fuzzy: IMESettings.Fuzzy
}

enum SyncCommon {
    static let defaultCommon = CommonSettings(shuangpin: "none", fuzzy: IMESettings.Fuzzy())
    /// iOS 支持的双拼方案 rawValue（其余方案在 iOS 上无法表示，同步时保留远端值不覆盖）
    static let supportedSchemes: Set<String> = Set(IMESettings.ShuangpinScheme.allCases.map(\.rawValue))

    /// 把本机设置投影成公共设置；`base` 里是 iOS 不支持的双拼方案且本机仍是全拼时保留 base 的值
    static func common(from settings: IMESettings, base: CommonSettings?) -> CommonSettings {
        var value = CommonSettings(shuangpin: settings.shuangpin.rawValue, fuzzy: settings.fuzzy)
        if let base, !supportedSchemes.contains(base.shuangpin), settings.shuangpin == .none {
            value.shuangpin = base.shuangpin
        }
        return value
    }
}

/// 本机同步基线：上次成功同步后的设置与集合，用于字段级 / 条目级三方合并与删除传播。
struct SyncState: Codable {
    var version: Int = 1
    var settingsIOS: Data? = nil
    var settingsPC: Data? = nil
    var common: Data? = nil
    var phrases: [SyncItem] = []
    var clipboard: [SyncItem] = []
    var userWords: [SyncItem] = []

    static func load() -> SyncState {
        guard let url = EngineFactory.syncStateURL, let data = try? Data(contentsOf: url),
              let state = try? JSONDecoder().decode(SyncState.self, from: data) else {
            return SyncState()
        }
        return state
    }

    func save() {
        guard let url = EngineFactory.syncStateURL else { return }
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try JSONEncoder().encode(self).write(to: url, options: .atomic)
        } catch {
            // 基线写失败不影响本次同步结果，下次按首轮规则合并
        }
    }
}

/// 同步前在主线程拍下的本机数据快照
struct SyncLocalSnapshot {
    let settings: IMESettings
    let phrases: [Phrase]
    let clipboard: [ClipboardEntry]
    let userWords: [IMEUserWord]
}

/// 同步结果：需要写回本机的数据 + 新的同步基线
struct SyncOutcome {
    let settings: IMESettings?
    let phrases: [Phrase]?
    let clipboard: [ClipboardEntry]?
    let userWordsToAdd: [IMEUserWord]
    let userWordsToRemove: [IMEUserWord]
    let state: SyncState
    let summary: String
}

/// JSON 字典比较与三方合并（设置 / 公共设置用）
enum SyncJSON {
    static func object(from data: Data) -> [String: Any]? {
        (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
    }

    static func data(from object: [String: Any]) -> Data? {
        guard JSONSerialization.isValidJSONObject(object) else { return nil }
        return try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
    }

    private static func isBool(_ number: NSNumber) -> Bool {
        CFGetTypeID(number) == CFBooleanGetTypeID()
    }

    static func equal(_ a: Any?, _ b: Any?) -> Bool {
        if a == nil && b == nil { return true }
        guard let a, let b else { return false }
        if let x = a as? [String: Any], let y = b as? [String: Any] {
            guard x.count == y.count else { return false }
            for (key, value) in x {
                guard let other = y[key], equal(value, other) else { return false }
            }
            return true
        }
        if let x = a as? [Any], let y = b as? [Any] {
            guard x.count == y.count else { return false }
            for (value, other) in zip(x, y) where !equal(value, other) { return false }
            return true
        }
        if let x = a as? NSNumber, let y = b as? NSNumber {
            if isBool(x) != isBool(y) { return false }
            if isBool(x) { return x.boolValue == y.boolValue }
            return x == y
        }
        if let x = a as? String, let y = b as? String { return x == y }
        return false
    }

    /// 字段级三方合并：本机没改（等于 base）取远端，远端没改（等于 base）取本机，
    /// 两边都改了同一字段时本机优先（下一次同步把本机结果推上去）。
    static func merge(base: [String: Any], local: [String: Any], remote: [String: Any]) -> [String: Any] {
        var result: [String: Any] = [:]
        var keys = Set(base.keys)
        keys.formUnion(local.keys)
        keys.formUnion(remote.keys)
        for key in keys {
            let b = base[key]
            let l = local[key]
            let r = remote[key]
            if equal(l, b) {
                if let r { result[key] = r }
            } else if equal(r, b) {
                if let l { result[key] = l }
            } else if equal(l, r) {
                if let l { result[key] = l }
            } else if let ld = l as? [String: Any], let rd = r as? [String: Any], let bd = b as? [String: Any] {
                result[key] = merge(base: bd, local: ld, remote: rd)
            } else if let l {
                result[key] = l
            }
        }
        return result
    }
}

/// 集合条目三方合并结果
struct CollectionMergeResult {
    var items: [SyncItem]
    var localChanged: Bool
    var remoteChanged: Bool
}

extension SyncJSON {
    /// 集合三方合并（LWW + 墓碑）：
    /// - 本机未改、远端改了 → 取远端（删除同样生效）
    /// - 本机改了、远端未改 → 保留本机改动并标记需要上传
    /// - 两边都改了 → 本机优先（远端时间戳晚于当前时钟时取远端）
    /// - 删除以墓碑（deleted=true）保留 30 天，避免从其他设备合并回来
    static func mergeCollection(base: [SyncItem], local: [SyncItem], remote: [SyncItem],
                                now: Int64, maxItems: Int?, remoteMissing: Bool) -> CollectionMergeResult {
        let baseMap = Dictionary(base.map { ($0.key, $0) }, uniquingKeysWith: { first, _ in first })
        let localMap = Dictionary(local.map { ($0.key, $0) }, uniquingKeysWith: { first, _ in first })
        let remoteMap = Dictionary(remote.map { ($0.key, $0) }, uniquingKeysWith: { first, _ in first })
        var keys = Set(baseMap.keys)
        keys.formUnion(localMap.keys)
        keys.formUnion(remoteMap.keys)

        var merged: [String: SyncItem] = [:]
        for key in keys {
            let b = baseMap[key]
            let l = localMap[key]
            let r = remoteMap[key]
            let basePresent = b.map { !$0.deleted } ?? false
            let localChangedHere: Bool
            if let l {
                if let b, !b.deleted {
                    localChangedHere = !l.sameContent(as: b)
                } else {
                    localChangedHere = true
                }
            } else {
                localChangedHere = basePresent
            }
            let remoteChangedHere: Bool
            if let b {
                remoteChangedHere = r.map { $0 != b } ?? false
            } else {
                remoteChangedHere = r != nil
            }
            let result: SyncItem?
            if !localChangedHere && !remoteChangedHere {
                result = b
            } else if !localChangedHere {
                result = r ?? b
            } else if !remoteChangedHere {
                result = localResult(l, key: key, now: now)
            } else if let r, r.updatedAt > now {
                result = r
            } else {
                result = localResult(l, key: key, now: now)
            }
            if let result { merged[key] = result }
        }

        let cutoff = now - 30 * 24 * 3600 * 1000
        var live = merged.values.filter { !$0.deleted }
        var tombstones = merged.values.filter { $0.deleted && $0.updatedAt >= cutoff }
        tombstones.sort { $0.updatedAt > $1.updatedAt }
        if tombstones.count > 400 { tombstones = Array(tombstones.prefix(400)) }
        // 排序：置顶优先、时间新优先（超出上限时先保留置顶与最新的）
        live.sort { a, b in
            let ap = a.pinned == true ? 1 : 0
            let bp = b.pinned == true ? 1 : 0
            if ap != bp { return ap > bp }
            let ad = a.date ?? a.updatedAt
            let bd = b.date ?? b.updatedAt
            if ad != bd { return ad > bd }
            return a.key < b.key
        }
        if let maxItems, live.count > maxItems { live = Array(live.prefix(maxItems)) }
        let items = live + tombstones

        var localChanged = live.count != localMap.count
        if !localChanged {
            for item in live {
                guard let l = localMap[item.key], l.sameContent(as: item) else {
                    localChanged = true
                    break
                }
            }
        }
        var remoteChanged = remoteMissing
        if !remoteChanged {
            if items.count != remoteMap.count {
                remoteChanged = true
            } else {
                for item in items {
                    guard let r = remoteMap[item.key], r == item else {
                        remoteChanged = true
                        break
                    }
                }
            }
        }
        return CollectionMergeResult(items: items, localChanged: localChanged, remoteChanged: remoteChanged)
    }

    private static func localResult(_ local: SyncItem?, key: String, now: Int64) -> SyncItem {
        if var item = local {
            item.updatedAt = now
            item.deleted = false
            return item
        }
        return SyncItem(key: key, updatedAt: now, deleted: true)
    }
}

/// 键盘侧 WebDAV 同步执行器：只在后台线程调用，不持有常驻资源。
enum SyncEngine {
    static let deviceName = "iOS"
    static let settingsIOSFile = "settings-ios.json"
    static let commonFile = "common.json"
    static let phrasesFile = "phrases.json"
    static let clipboardFile = "clipboard.json"
    static let userWordsFile = "userwords.json"

    /// key 是否已是标准 UUID（iOS 的 Phrase / ClipboardEntry 只能用 UUID 作身份）
    static func isUUIDKey(_ key: String) -> Bool {
        UUID(uuidString: key) != nil
    }

    private static func fnv1a64(_ bytes: [UInt8], seed: UInt64) -> UInt64 {
        var hash = seed
        for byte in bytes {
            hash ^= UInt64(byte)
            hash = hash &* 0x100000001b3
        }
        return hash
    }

    /// 旧版 Windows 的非 UUID key（`phrase-<ms>-<seq>` / `clip-<ms>-<seq>`）→ 确定性 UUID。
    /// 必须与 Windows 端 `sync.rs::legacy_uuid` 完全一致（FNV-1a 64 双种子 + 大端拼接），
    /// 两端迁移同一个旧 key 得到同一个 UUID，才不会出现重复条目。
    static func legacyKeyUUID(_ key: String) -> UUID {
        let bytes = Array(key.utf8)
        let high = fnv1a64(bytes, seed: 0xcbf2_9ce4_8422_2325)
        let low = fnv1a64(bytes, seed: 0x8422_2325_cbf2_9ce4)
        var raw = [UInt8](repeating: 0, count: 16)
        for i in 0..<8 {
            raw[i] = UInt8((high >> UInt64(56 - i * 8)) & 0xff)
            raw[8 + i] = UInt8((low >> UInt64(56 - i * 8)) & 0xff)
        }
        raw[6] = (raw[6] & 0x0f) | 0x50
        raw[8] = (raw[8] & 0x3f) | 0x80
        let tuple: uuid_t = (raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                             raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15])
        return UUID(uuid: tuple)
    }

    /// 基线里去掉 iOS 无法表示的非 UUID 旧 key：这些条目本机从来就没有落盘过，
    /// 留在基线里会被三方合并判成「本机已删除」而写成墓碑，反向把 Windows 的条目删掉。
    static func uuidOnlyBaseline(_ items: [SyncItem]) -> [SyncItem] {
        items.filter { isUUIDKey($0.key) }
    }

    /// 把远端条目里的旧版非 UUID key 规范化成确定性 UUID（与 Windows 迁移结果一致）。
    /// 规范化后若撞到同一个 key（例如旧 key 的墓碑与迁移后的新 key 同时存在），
    /// 优先保留未删除的那条，其次保留时间更新的那条，避免墓碑误删正常条目。
    static func normalizeLegacyKeys(_ items: [SyncItem]) -> (items: [SyncItem], changed: Bool) {
        var changed = false
        var byKey: [String: SyncItem] = [:]
        var order: [String] = []
        for item in items {
            var item = item
            if !isUUIDKey(item.key) {
                item.key = legacyKeyUUID(item.key).uuidString
                changed = true
            }
            if let existing = byKey[item.key] {
                let keepNew: Bool
                if existing.deleted != item.deleted {
                    keepNew = existing.deleted
                } else {
                    keepNew = item.updatedAt >= existing.updatedAt
                }
                if keepNew { byKey[item.key] = item }
            } else {
                byKey[item.key] = item
                order.append(item.key)
            }
        }
        return (order.compactMap { byKey[$0] }, changed)
    }

    /// 测试连接：保证同步目录存在并读一次公共设置文件（404 也算连接成功）
    static func testConnection(_ config: SyncConfig) -> Result<Void, SyncError> {
        guard config.isValid else { return .failure(.invalidConfig) }
        do {
            let client = try WebDAVClient(config: config)
            try client.ensureFolder().get()
            _ = try loadSettingsPayload(client: client, file: commonFile, config: config)
            return .success(())
        } catch let error as SyncError {
            return .failure(error)
        } catch {
            return .failure(.network(error.localizedDescription))
        }
    }

    static func sync(config: SyncConfig, snapshot: SyncLocalSnapshot, state: SyncState) -> Result<SyncOutcome, SyncError> {
        guard config.isValid else { return .failure(.invalidConfig) }
        do {
            return .success(try performSync(config: config, snapshot: snapshot, state: state))
        } catch let error as SyncError {
            return .failure(error)
        } catch {
            return .failure(.network(error.localizedDescription))
        }
    }

    private static func performSync(config: SyncConfig, snapshot: SyncLocalSnapshot, state: SyncState) throws -> SyncOutcome {
        let client = try WebDAVClient(config: config)
        try client.ensureFolder().get()
        let now = Int64(Date().timeIntervalSince1970 * 1000)
        var newState = state
        var parts: [String] = []
        var mergedSettings: IMESettings?
        var mergedPhrases: [Phrase]?
        var mergedClipboard: [ClipboardEntry]?
        var addWords: [IMEUserWord] = []
        var removeWords: [IMEUserWord] = []

        let localSettingsObject = try encodeObject(snapshot.settings)

        if config.syncSettings {
            let defaultSettingsObject = try encodeObject(IMESettings())
            let baseCommon: CommonSettings = state.common.flatMap { try? JSONDecoder().decode(CommonSettings.self, from: $0) }
                ?? SyncCommon.defaultCommon
            let localCommon = SyncCommon.common(from: snapshot.settings, base: baseCommon)
            let baseCommonObject = try encodeObject(baseCommon)
            let localCommonObject = try encodeObject(localCommon)
            let (remoteCommonPayload, remoteCommonLegacy) = try loadSettingsPayload(client: client, file: commonFile, config: config)
            let mergedCommonObject = SyncJSON.merge(base: baseCommonObject, local: localCommonObject,
                                                    remote: remoteCommonPayload ?? baseCommonObject)
            let mergedCommon: CommonSettings = try decodeObject(CommonSettings.self, from: mergedCommonObject)
            let commonUpToDate = remoteCommonPayload.map { SyncJSON.equal(mergedCommonObject, $0) } ?? false
            if !commonUpToDate || remoteCommonLegacy {
                try putSettingsPayload(client: client, file: commonFile, payload: mergedCommonObject, now: now, config: config)
            }
            newState.common = try JSONEncoder().encode(mergedCommon)

            var localSettings = localSettingsObject
            if let scheme = IMESettings.ShuangpinScheme(rawValue: mergedCommon.shuangpin) {
                localSettings["shuangpin"] = scheme.rawValue
            }
            localSettings["fuzzy"] = try encodeObject(mergedCommon.fuzzy)

            let baseSettingsObject = state.settingsIOS.flatMap { SyncJSON.object(from: $0) } ?? defaultSettingsObject
            let (remoteSettingsPayload, remoteSettingsLegacy) = try loadSettingsPayload(client: client, file: settingsIOSFile, config: config)
            let mergedSettingsObject: [String: Any]
            if let remoteSettingsPayload {
                mergedSettingsObject = SyncJSON.merge(base: baseSettingsObject, local: localSettings, remote: remoteSettingsPayload)
            } else {
                mergedSettingsObject = localSettings
            }
            let settingsUpToDate = remoteSettingsPayload.map { SyncJSON.equal(mergedSettingsObject, $0) } ?? false
            if !settingsUpToDate || remoteSettingsLegacy {
                try putSettingsPayload(client: client, file: settingsIOSFile, payload: mergedSettingsObject, now: now, config: config)
            }
            newState.settingsIOS = SyncJSON.data(from: mergedSettingsObject)
            if !SyncJSON.equal(mergedSettingsObject, localSettingsObject) {
                mergedSettings = try decodeObject(IMESettings.self, from: mergedSettingsObject)
            }
            parts.append("设置")
        }

        if config.syncPhrases {
            let localItems = snapshot.phrases.filter { $0.localOnly != true }.map { SyncItem.phrase($0) }
            let (remoteDoc, remoteDocLegacy) = try loadCollection(client: client, file: phrasesFile, config: config)
            let normalized = normalizeLegacyKeys(remoteDoc?.items ?? [])
            let merge = SyncJSON.mergeCollection(base: uuidOnlyBaseline(state.phrases), local: localItems,
                                                 remote: normalized.items,
                                                 now: now, maxItems: PhraseStore.maxCount, remoteMissing: remoteDoc == nil)
            if merge.remoteChanged || remoteDocLegacy || normalized.changed {
                try putCollection(client: client, file: phrasesFile, items: merge.items, now: now, config: config)
            }
            newState.phrases = merge.items
            if merge.localChanged {
                mergedPhrases = buildPhrases(items: merge.items, existing: snapshot.phrases)
            }
            parts.append("常用语")
        }

        if config.syncClipboard {
            let localItems = snapshot.clipboard.map { SyncItem.clipboard($0) }
            let (remoteDoc, remoteDocLegacy) = try loadCollection(client: client, file: clipboardFile, config: config)
            // 旧版远端条目没有逐条来源时，用文档级 device 补上（PC 上传的就是 Windows）
            let remoteItems = remoteDoc?.items.map { item -> SyncItem in
                var item = item
                if item.source == nil, let device = remoteDoc?.device, !device.isEmpty {
                    item.source = device
                }
                return item
            } ?? []
            let normalized = normalizeLegacyKeys(remoteItems)
            let merge = SyncJSON.mergeCollection(base: uuidOnlyBaseline(state.clipboard), local: localItems,
                                                 remote: normalized.items,
                                                 now: now, maxItems: ClipboardStore.maxEntries, remoteMissing: remoteDoc == nil)
            if merge.remoteChanged || remoteDocLegacy || normalized.changed {
                try putCollection(client: client, file: clipboardFile, items: merge.items, now: now, config: config)
            }
            newState.clipboard = merge.items
            if merge.localChanged {
                mergedClipboard = buildClipboard(items: merge.items)
            }
            parts.append("剪贴板")
        }

        if config.syncUserWords {
            let localItems = snapshot.userWords.map { SyncItem.userWord($0) }
            let (remoteDoc, remoteDocLegacy) = try loadCollection(client: client, file: userWordsFile, config: config)
            let merge = SyncJSON.mergeCollection(base: state.userWords, local: localItems, remote: remoteDoc?.items ?? [],
                                                 now: now, maxItems: nil, remoteMissing: remoteDoc == nil)
            if merge.remoteChanged || remoteDocLegacy {
                try putCollection(client: client, file: userWordsFile, items: merge.items, now: now, config: config)
            }
            newState.userWords = merge.items
            let live = merge.items.filter { !$0.deleted }
            let mergedKeys = Set(live.map(\.key))
            let localKeys = Set(localItems.map(\.key))
            for item in live where !localKeys.contains(item.key) {
                guard let code = item.code, let text = item.text, !code.isEmpty, !text.isEmpty else { continue }
                addWords.append(IMEUserWord(code: code, text: text, count: 0))
            }
            for item in localItems where !mergedKeys.contains(item.key) {
                removeWords.append(IMEUserWord(code: item.code ?? "", text: item.text ?? "", count: 0))
            }
            parts.append("用户词")
        }

        let summary = parts.isEmpty ? "未勾选要同步的数据" : "已同步：" + parts.joined(separator: "、")
        return SyncOutcome(settings: mergedSettings, phrases: mergedPhrases, clipboard: mergedClipboard,
                           userWordsToAdd: addWords, userWordsToRemove: removeWords, state: newState, summary: summary)
    }

    // MARK: - 编解码

    private static func encodeObject<T: Encodable>(_ value: T) throws -> [String: Any] {
        let data = try JSONEncoder().encode(value)
        guard let object = SyncJSON.object(from: data) else { throw SyncError.message("同步数据编码失败") }
        return object
    }

    private static func decodeObject<T: Decodable>(_ type: T.Type, from object: [String: Any]) throws -> T {
        guard let data = SyncJSON.data(from: object) else { throw SyncError.message("同步数据编码失败") }
        do {
            return try JSONDecoder().decode(type, from: data)
        } catch {
            throw SyncError.message("同步数据格式不兼容")
        }
    }

    /// 返回 (内容, 是否为旧版明文)。旧明文仍可读，但调用方会强制重写为密文。
    private static func loadSettingsPayload(client: WebDAVClient, file: String, config: SyncConfig) throws -> ([String: Any]?, Bool) {
        guard let data = try client.get(file).get(), !data.isEmpty else { return (nil, false) }
        let legacy = !SyncEnvelope.isEnvelope(data)
        let plain = legacy ? data : try SyncEnvelope.open(data, file: file, passphrase: config.encryptionPassphrase)
        guard let doc = SyncJSON.object(from: plain) else {
            throw SyncError.message("网盘上的 \(file) 格式无法识别")
        }
        return (doc["payload"] as? [String: Any], legacy)
    }

    private static func putSettingsPayload(client: WebDAVClient, file: String, payload: [String: Any], now: Int64, config: SyncConfig) throws {
        let doc: [String: Any] = ["version": 1, "updatedAt": now, "device": deviceName, "payload": payload]
        guard let data = SyncJSON.data(from: doc) else { throw SyncError.message("同步数据编码失败") }
        let sealed = try SyncEnvelope.seal(data, file: file, passphrase: config.encryptionPassphrase)
        try client.put(file, data: sealed).get()
    }

    private static func loadCollection(client: WebDAVClient, file: String, config: SyncConfig) throws -> (SyncCollectionDoc?, Bool) {
        guard let data = try client.get(file).get(), !data.isEmpty else { return (nil, false) }
        let legacy = !SyncEnvelope.isEnvelope(data)
        let plain = legacy ? data : try SyncEnvelope.open(data, file: file, passphrase: config.encryptionPassphrase)
        guard let doc = try? JSONDecoder().decode(SyncCollectionDoc.self, from: plain) else {
            throw SyncError.message("网盘上的 \(file) 格式无法识别")
        }
        return (doc, legacy)
    }

    private static func putCollection(client: WebDAVClient, file: String, items: [SyncItem], now: Int64, config: SyncConfig) throws {
        let doc = SyncCollectionDoc(version: 1, updatedAt: now, device: deviceName, items: items)
        let data = try JSONEncoder().encode(doc)
        let sealed = try SyncEnvelope.seal(data, file: file, passphrase: config.encryptionPassphrase)
        try client.put(file, data: sealed).get()
    }

    // MARK: - 本机数据重建

    private static func buildPhrases(items: [SyncItem], existing: [Phrase]) -> [Phrase] {
        let live = items.filter { !$0.deleted }
        var byKey: [String: SyncItem] = [:]
        for item in live { byKey[item.key] = item }
        var result: [Phrase] = []
        var used = Set<String>()
        for phrase in existing {
            if phrase.localOnly == true {
                result.append(phrase)
                used.insert(phrase.id.uuidString)
                continue
            }
            let key = phrase.id.uuidString
            guard let item = byKey[key], !used.contains(key) else { continue }
            let text = (item.text ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty else { continue }
            result.append(Phrase(id: phrase.id, text: text, alias: item.alias))
            used.insert(key)
        }
        for item in live where !used.contains(item.key) {
            let id: UUID
            if let parsed = UUID(uuidString: item.key) {
                id = parsed
            } else {
                // 旧版 Windows 非 UUID key：按确定性映射接住，不再丢弃
                id = legacyKeyUUID(item.key)
                guard !used.contains(id.uuidString) else { continue }
            }
            let text = (item.text ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty else { continue }
            result.append(Phrase(id: id, text: text, alias: item.alias))
            used.insert(item.key)
            used.insert(id.uuidString)
        }
        return Array(result.prefix(PhraseStore.maxCount))
    }

    private static func buildClipboard(items: [SyncItem]) -> [ClipboardEntry] {
        let live = items.filter { !$0.deleted }
            .sorted { ($0.date ?? $0.updatedAt) > ($1.date ?? $1.updatedAt) }
        var result: [ClipboardEntry] = []
        var seenText = Set<String>()
        for item in live {
            let text = (item.text ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty, !seenText.contains(text) else { continue }
            seenText.insert(text)
            let id = UUID(uuidString: item.key) ?? legacyKeyUUID(item.key)
            let dateMs = item.date ?? item.updatedAt
            let date = Date(timeIntervalSince1970: Double(dateMs) / 1000)
            result.append(ClipboardEntry(
                id: id,
                text: String(text.prefix(ClipboardStore.maxTextLength)),
                date: date,
                pinned: item.pinned ?? false,
                source: item.source
            ))
            if result.count >= ClipboardStore.maxEntries { break }
        }
        return result
    }
}
