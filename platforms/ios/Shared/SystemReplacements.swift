import Foundation

struct SystemReplacement: Codable, Hashable, Sendable {
    let shortcut: String
    let text: String

    init?(_ input: String, _ document: String) {
        let code = input.trimmingCharacters(in: .whitespacesAndNewlines)
        let body = document.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !code.isEmpty, !body.isEmpty, code.caseInsensitiveCompare(body) != .orderedSame,
              code.rangeOfCharacter(from: .controlCharacters) == nil else { return nil }
        shortcut = code
        text = document
    }

    private static var url: URL? {
        guard AppGroup.hasSharedContainer else { return nil }
        return AppGroup.sharedDirectory?.appendingPathComponent("SystemReplacements.json")
    }

    static func load() -> [Self]? {
        guard let url, let data = try? Data(contentsOf: url) else { return nil }
        return try? JSONDecoder().decode([Self].self, from: data)
    }

    static func cache(_ entries: [Self]) throws {
        guard var url else { return }
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try JSONEncoder().encode(entries).write(to: url, options: [.atomic, .completeFileProtection])
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try url.setResourceValues(values)
    }

    static func clearCache() {
        if let url { try? FileManager.default.removeItem(at: url) }
    }
}
