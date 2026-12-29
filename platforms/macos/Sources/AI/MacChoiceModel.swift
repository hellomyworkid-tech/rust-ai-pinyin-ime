import Foundation

/// 选词器共享提示词与回复解析逻辑（供 Apple 端侧模型与 Ollama / 云端 API 共用）。
enum MacChoicePrompt {
    static let instructions = "你是中文输入法的语境选词助手。候选已匹配读音并按词频与统计搭配从高到低排列（第1项为词频首选）。请结合上文选出语义最完整、搭配最自然的一项：避免句末悬空未完的虚词组合；保留「啥」「咋」「咱」等自然日常口语词；无明确专名语境时勿将常用词替换为低频音译人名或生僻词。若第1项在当前上文下已通顺自然，优先选第1项；若其他候选在语境搭配上明显更合适则选该项，只输出选中的候选词本身，不要输出解释。"

    static func userPrompt(for request: MacChoiceRequest, options: [String]) -> String {
        let ctx = request.context
            .components(separatedBy: .newlines)
            .joined(separator: " ")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let numbered = options.enumerated().map { "\($0.offset + 1). \($0.element)" }.joined(separator: "\n")
        if ctx.isEmpty {
            return "拼音：\(request.pinyin)\n候选（按词频排列）：\n\(numbered)\n请只输出最合适的一个候选词："
        }
        return "上文：\(ctx)\n拼音：\(request.pinyin)\n候选（按词频排列）：\n\(numbered)\n请只输出最合适的一个候选词："
    }

    static func deduplicatedOptions(from candidates: [String]) -> [String] {
        var seen = Set<String>()
        return candidates.filter { !$0.isEmpty && seen.insert($0).inserted }
    }

    /// 宽容解析模型输出：支持直接文本、带引号/标点、或序号（如 "2"、"2. 誓言"）。
    static func matchCandidate(from rawOutput: String, options: [String]) -> String? {
        let trimmed = rawOutput
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .trimmingCharacters(in: CharacterSet(charactersIn: "\"'“”‘’「」『』`。.!！"))
        guard !trimmed.isEmpty else { return nil }
        if options.contains(trimmed) {
            return trimmed
        }
        // 取第一行再匹配（防止模型附带多行解释）
        if let firstLine = trimmed.split(whereSeparator: \.isNewline).first.map(String.init) {
            let cleaned = firstLine
                .trimmingCharacters(in: .whitespacesAndNewlines)
                .trimmingCharacters(in: CharacterSet(charactersIn: "\"'“”‘’「」『』`。."))
            if options.contains(cleaned) {
                return cleaned
            }
            // 纯序号或「2. 誓言」/「2、誓言」前缀
            if let num = Int(cleaned), (1...options.count).contains(num) {
                return options[num - 1]
            }
            let stripped = cleaned.replacingOccurrences(
                of: #"^[0-9]+[\.、\)\]\s]+"#,
                with: "",
                options: .regularExpression
            )
            if options.contains(stripped) {
                return stripped
            }
        }
        // 兜底：若输出中恰好只包含某一个候选（优先最长匹配）
        let matched = options.sorted { $0.count > $1.count }.filter { trimmed.contains($0) }
        if matched.count == 1 {
            return matched[0]
        }
        return nil
    }
}

protocol MacChoiceModel: AnyObject {
    func choose(_ request: MacChoiceRequest) async throws -> String?
}
