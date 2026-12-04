import Foundation

/// 端侧 AI 语音整理的安全护栏：
/// 防止自由改写增加原文没有的信息、大段改写措辞或回答文本里的问题；不通过时回退到识别原文。
enum VoicePolishGuard {
    static func accept(original: String, polished: String) -> String? {
        var cleaned = polished.trimmingCharacters(in: .whitespacesAndNewlines)
        cleaned = stripLeadingPolishPrefix(cleaned)
        cleaned = stripSurroundingQuotePair(cleaned)
        cleaned = cleaned.trimmingCharacters(in: .whitespacesAndNewlines)

        guard !cleaned.isEmpty,
              !cleaned.contains("\n"),
              !cleaned.contains("\r") else {
            return nil
        }

        let o = contentScalars(original)
        let p = contentScalars(cleaned)
        guard !o.isEmpty, !p.isEmpty else {
            return nil
        }

        if p.count > o.count + 2 {
            return nil
        }

        var remainingCounts: [UnicodeScalar: Int] = [:]
        remainingCounts.reserveCapacity(o.count)
        for ch in o {
            remainingCounts[ch, default: 0] += 1
        }
        var extraCount = 0
        for ch in p {
            if let avail = remainingCounts[ch], avail > 0 {
                remainingCounts[ch] = avail - 1
            } else {
                extraCount += 1
            }
        }
        if extraCount > max(2, p.count / 6) {
            return nil
        }

        let lcs = lcsLength(o, p)
        // 若整理结果完全是原句的保序子序列（零新增字，纯去口头禅/长改口），允许保留至原长 25%（至少 2 字）；
        // 含同音改字时仍要求保留原长 50% 且保序重合度 >= 75%。
        let isPureDeletion = extraCount == 0 && lcs == p.count
        let minRatio = isPureDeletion ? 0.25 : 0.50
        let minAllowed = max(isPureDeletion ? 2 : 1, Int(Double(o.count) * minRatio))
        if p.count < minAllowed {
            return nil
        }
        if Double(lcs) / Double(p.count) < 0.75 {
            return nil
        }

        let normalized = VoiceTextNormalizer.normalize(cleaned)
        return normalized.isEmpty ? nil : normalized
    }

    static func contentCount(_ text: String) -> Int {
        contentScalars(text).count
    }

    private static func stripLeadingPolishPrefix(_ text: String) -> String {
        let colonIndices = [text.firstIndex(of: "："), text.firstIndex(of: ":")].compactMap { $0 }
        guard let colonIdx = colonIndices.min() else { return text }
        let prefix = text[..<colonIdx]
        guard prefix.count <= 8, prefix.contains("整理") else { return text }
        let after = text.index(after: colonIdx)
        return String(text[after...]).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func stripSurroundingQuotePair(_ text: String) -> String {
        let pairs: [(Character, Character)] = [("「", "」"), ("“", "”"), ("\"", "\"")]
        var current = text
        for (open, close) in pairs {
            if current.count >= 2, current.first == open, current.last == close {
                current = String(current.dropFirst().dropLast())
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                break
            }
        }
        return current
    }

    private static func contentScalars(_ text: String) -> [UnicodeScalar] {
        let excluded = CharacterSet.whitespacesAndNewlines
            .union(.punctuationCharacters)
            .union(.symbols)
        return text.unicodeScalars.filter { scalar in
            let v = scalar.value
            if (0x3000...0x303F).contains(v) || (0xFF00...0xFFEF).contains(v) {
                return false
            }
            return !excluded.contains(scalar)
        }
    }

    private static func lcsLength(_ a: [UnicodeScalar], _ b: [UnicodeScalar]) -> Int {
        let m = a.count
        let n = b.count
        guard m > 0, n > 0 else { return 0 }
        var prev = [Int](repeating: 0, count: n + 1)
        var curr = [Int](repeating: 0, count: n + 1)
        for i in 1...m {
            let ai = a[i - 1]
            curr[0] = 0
            for j in 1...n {
                if ai == b[j - 1] {
                    curr[j] = prev[j - 1] + 1
                } else {
                    curr[j] = max(prev[j], curr[j - 1])
                }
            }
            swap(&prev, &curr)
        }
        return prev[n]
    }
}
