import Foundation

/// 仅保留短词。识别时为常用语预留位置，润色时只引用转写中已经出现的原文。
enum VoiceTerms {
    @TaskLocal static var protectedWords: [String] = []

    static func vocabulary(personal: [String], phrases: [Phrase]) -> [String] {
        // 即使词条同时被学习过，也不把标记为私密的正文放入热词。
        let excluded = Set(phrases.filter { $0.hasAlias || $0.localOnly == true }.map(\.trimmedText))
        let eligible = phrases.map(\.trimmedText).filter { !excluded.contains($0) }
        var seen = Set<String>()
        var words: [String] = []
        for word in eligible.prefix(24) + personal[...] + eligible.dropFirst(24) {
            guard !excluded.contains(word), (2...8).contains(word.count), word.allSatisfy({ $0.isLetter || $0.isNumber }),
                  seen.insert(word).inserted else { continue }
            words.append(word)
            if words.count == 100 { break }
        }
        return words
    }

    static func relevant(_ terms: [String], in text: String) -> [String] {
        Array(terms.lazy.filter { text.contains($0) }.prefix(12))
    }

    static var instruction: String {
        protectedWords.isEmpty ? "" : "以下为原文中的专有词，请保留原样，不要补写：\(protectedWords.joined(separator: "、"))。\n"
    }
}
