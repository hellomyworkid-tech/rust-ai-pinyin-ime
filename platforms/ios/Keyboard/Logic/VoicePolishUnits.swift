import Foundation

/// 把口述切成能单独整理的小段：前面说完的段可以边说边整理，不用等全部说完。
/// 各段首尾相接正好是原文；后面接着说时，已经断开的段不会变。
enum VoicePolishUnits {
    /// 短句攒到这么多字再断开，免得一个「好的。」也单独整理一次
    static let minLength = 12
    /// 一句话超过这么多字，就在逗号处断开
    static let softLimit = 40
    /// 连逗号都没有时，最长这么多字
    static let hardLimit = 120

    static func split(_ text: String) -> [String] {
        let chars = Array(text)
        var units: [String] = []
        var start = 0
        /// 当前段有多少字（不算标点和空格）
        var length = 0
        /// 当前段里最后一个可以断开的逗号后面
        var comma: Int?
        var i = 0

        func close(at end: Int) {
            units.append(String(chars[start..<end]))
            start = end
            length = chars[end..<i].count(where: isContent)
            comma = nil
        }

        while i < chars.count {
            guard !isContent(chars[i]) else {
                i += 1
                length += 1
                if length > softLimit, let comma {
                    close(at: comma)
                } else if length >= hardLimit {
                    close(at: lastWordStart(in: chars, start..<i))
                }
                continue
            }
            // 连着的标点和空格都归前一段
            let marks = chars[i...].prefix { !isContent($0) }
            i = marks.endIndex
            guard i < chars.count, length >= minLength,
                  !isRepair(before: chars[start..<marks.startIndex], after: chars[i...]),
                  // 「3.5」「1,000」
                  !(marks.count == 1 && chars[marks.startIndex - 1].isASCII && chars[i].isASCII) else { continue }
            if marks.contains(where: sentenceEnds.contains) || (marks.contains(where: commas.contains) && length >= softLimit) {
                close(at: i)
            } else if marks.contains(where: commas.contains) {
                comma = i
            }
        }
        if start < chars.count { units.append(String(chars[start...])) }
        return units
    }

    /// 还在说的时候就可以整理的段：整段的字都已经定稿，后面又说了几个字。
    /// 要等那几个字，是因为下一句可能是「不对，……」，那样它会并进这一段。
    /// 段末的标点要看后面怎么说才定，不等它：多半不会变，变了就重新整理这一段
    static func ready(in text: String, settledCount: Int) -> [String] {
        let units = split(text)
        var ready: [String] = []
        var end = 0
        for (unit, next) in zip(units, units.dropFirst()) {
            end += unit.count
            let marks = unit.suffix(while: { !isContent($0) }).count
            guard end - marks <= settledCount, next.count(where: isContent) >= 4 else { break }
            ready.append(unit)
        }
        return ready
    }

    /// 把整理好的各段接回去。断在句子中间的，标点以原文为准，免得每段都被模型收成一句
    static func join(_ parts: [(source: String, polished: String)]) -> String {
        var joined = ""
        for part in parts.dropLast() {
            let source = part.source.suffix(while: { !isContent($0) })
            let polished = part.polished.suffix(while: { !isContent($0) })
            let keepsEnding = source.contains(where: sentenceEnds.contains) && polished.contains(where: sentenceEnds.contains)
            joined += part.polished.dropLast(polished.count) + (keepsEnding ? polished : source)
        }
        return joined + (parts.last?.polished ?? "")
    }

    private static let sentenceEnds = Set("。！？；…!?;.\n")
    private static let commas = Set("，,")

    private static func isContent(_ char: Character) -> Bool {
        char.isLetter || char.isNumber
    }

    /// 「X，不对，Y」在同一段里才改得了：下一句以改口标记开头，或者这一句停在改口标记上，都不断开
    private static func isRepair(before: ArraySlice<Character>, after: ArraySlice<Character>) -> Bool {
        let next = after.drop { !isContent($0) || VoicePolishEditGuard.interjections.contains($0) }
        return VoicePolishEditGuard.repairMarkers.contains { next.starts(with: $0) || before.suffix($0.count).elementsEqual($0) }
    }

    /// 没有标点可断时，退到最后一个词的开头，不把词切开
    private static func lastWordStart(in chars: [Character], _ range: Range<Int>) -> Int {
        let text = String(chars[range])
        var last = text.startIndex
        text.enumerateSubstrings(in: last..., options: [.byWords, .substringNotRequired]) { _, word, _, _ in last = word.lowerBound }
        let cut = range.lowerBound + text.distance(from: text.startIndex, to: last)
        return cut > range.lowerBound ? cut : range.upperBound
    }
}

private extension StringProtocol {
    func suffix(while predicate: (Character) -> Bool) -> SubSequence {
        self[(lastIndex { !predicate($0) }.map(index(after:)) ?? startIndex)...]
    }
}
