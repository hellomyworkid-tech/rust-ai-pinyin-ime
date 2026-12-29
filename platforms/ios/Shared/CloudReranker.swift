import Foundation

enum CloudReranker {
    static func rerank(pinyin: String, candidates: [String], settings: IMESettings) async -> String? {
        guard !Task.isCancelled, let chat = CloudChat(settings) else { return nil }
        let top = candidates.prefix(10).joined(separator: "|")
        let prompt = "拼音：\(pinyin)；参考候选：\(top)。只返回符合拼音、最自然通顺的一句中文结果，保留必要的英文、数字和标点，不加解释或外层引号。"
        guard let answer = try? await chat.complete(prompt), !Task.isCancelled else { return nil }
        return clean(answer, pinyin: pinyin)
    }

    static func clean(_ answer: String, pinyin: String) -> String? {
        var text = answer.trimmingCharacters(in: .whitespacesAndNewlines)
        for (open, close) in [("“", "”"), ("\"", "\""), ("「", "」")] where text.hasPrefix(open) && text.hasSuffix(close) {
            text = String(text.dropFirst().dropLast()).trimmingCharacters(in: .whitespaces)
        }
        let allowed = #"\A[\p{Han}A-Za-z0-9 ，。！？、：；（）《》“”‘’…—·,.!?:;()'/%+&@#_-]+\z"#
        guard text.count <= max(8, pinyin.count * 2),
              text.range(of: allowed, options: .regularExpression) != nil,
              text.range(of: #"[\p{Han}A-Za-z0-9]"#, options: .regularExpression) != nil else { return nil }
        return text
    }

    static func testConnection(settings: IMESettings) async throws -> Int {
        guard let chat = CloudChat(settings) else {
            throw CloudChat.Failure(errorDescription: "请检查 HTTPS 地址、密钥和模型名称")
        }
        let start = ProcessInfo.processInfo.systemUptime
        _ = try await chat.complete("只回复 OK")
        return Int((ProcessInfo.processInfo.systemUptime - start) * 1000)
    }
}
