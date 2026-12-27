import Foundation

/// One index per recording. Rust first protects common words and applies learned
/// personal vocabulary. Only unambiguous, short, non-private phrases supplement it.
internal struct VoiceLexiconMatcher {
    private var phrases: [String: String] = [:]
    private var lengths: [Int] = []
    private var readings: [Character: String] = [:]

    init(phrases source: [Phrase] = []) {
        var ambiguous = Set<String>()
        var sizes = Set<Int>()
        for phrase in source where !phrase.hasAlias && phrase.localOnly != true {
            let word = phrase.trimmedText
            guard (2...8).contains(word.count), word.allSatisfy(Self.han) else { continue }
            let key = word.map { reading($0) }.joined(separator: "'")
            if let other = phrases[key], other != word { ambiguous.insert(key) }
            phrases[key] = word
            sizes.insert(word.count)
        }
        for key in ambiguous { phrases.removeValue(forKey: key) }
        lengths = sizes.sorted(by: >)
    }

    private static func han(_ char: Character) -> Bool {
        guard char.unicodeScalars.count == 1, let scalar = char.unicodeScalars.first else { return false }
        return (0x3400...0x9fff).contains(scalar.value)
    }

    private mutating func reading(_ char: Character) -> String {
        if let cached = readings[char] { return cached }
        let original = String(char)
        let latin = original.applyingTransform(.mandarinToLatin, reverse: false) ?? original
        let value = latin.applyingTransform(.stripDiacritics, reverse: false) ?? latin
        readings[char] = value
        return value
    }

    mutating func match(_ text: String, corrected: String) -> String {
        guard !phrases.isEmpty, text.count == corrected.count else { return corrected }
        let original = Array(text)
        var chars = Array(corrected)
        var keys: [String] = []
        for char in chars { keys.append(Self.han(char) ? reading(char) : "") }
        var i = 0
        while i < chars.count {
            var step = 1
            for length in lengths where i + length <= chars.count {
                let span = i..<(i + length)
                guard !keys[span].contains(""), chars[span].elementsEqual(original[span]),
                      let word = phrases[keys[span].joined(separator: "'")] else { continue }
                // Avoid changing an unrelated substring across word boundaries.
                let isolated = (i == 0 || keys[i - 1].isEmpty) && (span.upperBound == chars.count || keys[span.upperBound].isEmpty)
                guard isolated || zip(chars[span], word).filter({ $0.0 != $0.1 }).count <= 1 else { continue }
                chars.replaceSubrange(span, with: word)
                step = length
                break
            }
            i += step
        }
        return String(chars)
    }
}
