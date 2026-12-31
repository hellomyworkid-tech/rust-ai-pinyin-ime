import Foundation

/// 键盘快捷面板改过、又写不进 settings.json 的几项设置，存在键盘自己的容器里。
///
/// 没开「允许完全访问」时键盘对 App Group 只读，App 也看不到键盘改了什么。所以这里只存改过的几项，读的时候盖在
/// App 那份上面：App 里改别的项，键盘改过的照旧；两边改了同一项，听后改的那边。
struct KeyboardSettingsOverride {
    /// 改成了什么。键见 IMESettings.items，改成没有值的是 NSNull
    private let changes: [String: NSObject]
    /// 改的时候，App 里这一项改过几次（IMESettings.edits）。和现在的次数不一样，就是 App 后来又改过它
    private let seen: [String: Int]

    private init(changes: [String: NSObject], seen: [String: Int]) {
        self.changes = changes
        self.seen = seen
    }

    /// 键盘这边的设置里，和 App 那份不一样的几项
    init(_ settings: IMESettings, over shared: IMESettings) {
        let changes = settings.changes(since: shared)
        self.init(changes: changes, seen: shared.edits.filter { changes[$0.key] != nil })
    }

    /// 盖在 App 那份上面
    func applied(to shared: IMESettings) -> IMESettings {
        shared.applying(changes.filter { shared.edits[$0.key] == seen[$0.key] })
    }

    /// 读键盘自己容器里的文件；没有改过、或者已经作废是 nil。sharedURL 和 shared 是 App 那份
    static func read(from url: URL, sharedURL: URL?, shared: IMESettings) -> KeyboardSettingsOverride? {
        guard let data = try? Data(contentsOf: url),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        if let changes = object["changes"] as? [String: NSObject] {
            return KeyboardSettingsOverride(changes: changes, seen: object["seen"] as? [String: Int] ?? [:])
        }

        // 1.6.0 和更早的版本存的是整份设置，和 App 那份比修改时间，用较新的一份。
        // App 那份旧版本最后一次存（没记次数的时候）比这份还晚：照原来的规矩，这份作废
        if let savedByOldApp = shared.edits.isEmpty ? sharedURL?.modificationDate : shared.savedBeforeEdits,
           savedByOldApp >= url.modificationDate ?? .distantPast {
            try? FileManager.default.removeItem(at: url)
            return nil
        }
        // 和 App 那份不一样的几项就是键盘改的。那时还不记次数，所以 App 更新以后改过的项（有次数了）都以 App 为准
        let whole = shared.applying(IMESettings.items(in: object))
        return KeyboardSettingsOverride(changes: whole.changes(since: shared), seen: [:])
    }

    /// 一项都没改就删掉文件
    func save(to url: URL) {
        guard !changes.isEmpty else {
            try? FileManager.default.removeItem(at: url)
            return
        }
        let object: [String: Any] = ["changes": changes, "seen": seen]
        guard let data = try? JSONSerialization.data(withJSONObject: object) else { return }
        try? FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? data.write(to: url, options: .atomic)
    }
}

extension IMESettings {
    /// 合起来才是一个选择的几项：怎么打拼音，AI 选词用什么
    private static let choices: [Set<String>] = [["keyboardLayout", "shuangpin", "shuangpinScheme"], ["aiMode", "localModelID"]]

    /// App 改完设置、存盘之前调用：改了的每一项记一次。
    /// 用户改了一个选择里的一项，整个选择都记：App 里显示全键盘，用户再选双拼，要的就是全键盘上的双拼，键盘那边切过九宫格也不算数了。
    /// 程序自己换的（automatic）只记换了的那一项
    mutating func countEdits(since old: IMESettings, automatic: Bool = false) {
        var names = Set(changes(since: old).keys)
        if !automatic {
            for choice in Self.choices where !choice.isDisjoint(with: names) { names.formUnion(choice) }
        }
        for name in names { edits[name, default: 0] += 1 }
    }

    /// 和 old 比，改了哪几项、改成了什么；改成没有值的（不再选任何模型）是 NSNull
    fileprivate func changes(since old: IMESettings) -> [String: NSObject] {
        let before = Self.items(in: old.jsonObject), now = Self.items(in: jsonObject)
        var changes = now.filter { before[$0.key] != $0.value }
        for name in before.keys where now[name] == nil { changes[name] = NSNull() }
        return changes
    }

    /// 只改给出的几项，别的不动
    fileprivate func applying(_ changes: [String: NSObject]) -> IMESettings {
        guard !changes.isEmpty else { return self }
        var object = jsonObject
        for (name, value) in changes {
            let path = name.split(separator: ".", maxSplits: 1).map(String.init)
            if path.count == 2 {
                var group = object[path[0]] as? [String: Any] ?? [:]
                group[path[1]] = value
                object[path[0]] = group
            } else {
                object[name] = value
            }
        }
        guard let data = try? JSONSerialization.data(withJSONObject: object),
              let settings = try? JSONDecoder().decode(IMESettings.self, from: data) else { return self }
        return settings
    }

    /// 按项拆开一份 settings.json：键是字段名，模糊音的各项写成 fuzzy.zZh。从 JSON 里拆，加了新字段这里不用改
    fileprivate static func items(in object: [String: Any]) -> [String: NSObject] {
        var items: [String: NSObject] = [:]
        for (name, value) in object where name != "edits" && name != "savedBeforeEdits" {
            if let group = value as? [String: Any] {
                for (item, value) in group { items["\(name).\(item)"] = value as? NSObject }
            } else {
                items[name] = value as? NSObject
            }
        }
        return items
    }

    private var jsonObject: [String: Any] {
        guard let data = try? JSONEncoder().encode(self) else { return [:] }
        return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]
    }
}
