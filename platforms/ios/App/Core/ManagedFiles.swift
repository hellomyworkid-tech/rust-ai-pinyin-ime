import Foundation

/// 本机和 Wi-Fi 共用同一条路径解析规则。输入是已经解码一次的相对路径。
struct ManagedFiles {
    struct Entry: Codable, Identifiable {
        var id: String { name }
        let name: String
        let directory: Bool
        let bytes: Int
        let modified: TimeInterval
    }
    let root: URL
    private let fm = FileManager.default

    init(root: URL) throws {
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        self.root = root.standardizedFileURL.resolvingSymlinksInPath()
    }

    func resolve(_ path: String, creating: Bool = false) throws -> URL {
        if path.isEmpty && !creating { return root }
        var url = root
        let parts = path.components(separatedBy: "/")
        for (index, part) in parts.enumerated() {
            guard !part.isEmpty, !part.hasPrefix("."), !part.contains("\\"), !part.contains(":"),
                  part.rangeOfCharacter(from: .controlCharacters) == nil else { throw CocoaError(.fileReadNoPermission) }
            url.appendPathComponent(part)
            let last = index == parts.count - 1
            let attributes: [FileAttributeKey: Any]
            do { attributes = try fm.attributesOfItem(atPath: url.path) }
            catch CocoaError.fileReadNoSuchFile where creating && last { return url }
            let type = attributes[.type] as? FileAttributeType
            guard type == .typeDirectory || (last && type == .typeRegular && attributes[.referenceCount] as? Int == 1) else {
                throw CocoaError(.fileReadNoPermission)
            }
        }
        return url
    }

    func list(_ path: String) throws -> [Entry] {
        let url = try resolve(path)
        let names = try fm.contentsOfDirectory(atPath: url.path)
        return names.compactMap { name -> Entry? in
            guard let child = try? resolve(path.isEmpty ? name : path + "/" + name),
                  let values = try? child.resourceValues(forKeys: [.isDirectoryKey, .fileSizeKey, .contentModificationDateKey]) else { return nil }
            return Entry(name: name, directory: values.isDirectory == true, bytes: values.fileSize ?? 0,
                         modified: values.contentModificationDate?.timeIntervalSince1970 ?? 0)
        }.sorted { $0.directory != $1.directory ? $0.directory : $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }

    func read(_ path: String) throws -> Data {
        let url = try resolve(path)
        let values = try url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
        guard values.isRegularFile == true, let size = values.fileSize, size <= 8 * 1024 * 1024 else {
            throw CocoaError(.fileReadTooLarge)
        }
        return try Data(contentsOf: url)
    }

    func write(_ path: String, data: Data, replace: Bool) throws {
        let url = try resolve(path, creating: true)
        if !replace && fm.fileExists(atPath: url.path) { throw CocoaError(.fileWriteFileExists) }
        if url.pathExtension.lowercased() == "json" {
            _ = try JSONSerialization.jsonObject(with: data, options: .fragmentsAllowed)
            let decoder = JSONDecoder()
            switch path.lowercased() {
            case UserDictionary.fileName: _ = try decoder.decode(UserDictionary.self, from: data)
            case "phrases.json": _ = try decoder.decode([Phrase].self, from: data)
            case "settings.json":
                guard let obj = try JSONSerialization.jsonObject(with: data) as? [String: Any],
                      obj["aiMode"] != nil, obj["settings"] == nil else { throw CocoaError(.fileReadCorruptFile) }
                _ = try decoder.decode(IMESettings.self, from: data)
            default: break
            }
        }
        try data.write(to: url, options: replace ? .atomic : .withoutOverwriting)
    }

    func mkdir(_ path: String) throws {
        try fm.createDirectory(at: resolve(path, creating: true), withIntermediateDirectories: false)
    }

    func delete(_ path: String) throws {
        guard !path.isEmpty else { throw CocoaError(.fileWriteNoPermission) }
        try fm.removeItem(at: resolve(path))
    }
}
