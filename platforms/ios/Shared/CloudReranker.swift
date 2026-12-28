import Foundation

enum CloudReranker {
    static func rerank(pinyin: String, candidates: [String], settings: IMESettings) async -> String? {
        guard !Task.isCancelled, let chat = CloudChat(settings) else { return nil }
        let top = candidates.prefix(10).joined(separator: "|")
        let prompt = "拼音：\(pinyin)；参考候选：\(top)。只返回符合拼音、最自然通顺的一句中文结果，不加解释、引号或标点。"
        guard let answer = try? await chat.complete(prompt), !Task.isCancelled else { return nil }
        let text = answer.trimmingCharacters(in: .punctuationCharacters)
        guard !text.isEmpty, text.count <= pinyin.count,
              text.range(of: #"^\p{Han}+$"#, options: .regularExpression) != nil else { return nil }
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
