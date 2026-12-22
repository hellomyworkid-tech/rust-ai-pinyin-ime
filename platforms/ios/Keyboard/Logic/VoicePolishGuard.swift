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

        // 数值/符号/小数点/百分号/单位保真校验：严禁吞掉小数点、正负号、百分号、范围连接符、单位，或跨句界粘连数字
        guard preservesNumericExpressions(source: original, polished: cleaned) else {
            return nil
        }
        // 保护非整句外框的引号内引述内容及易被当语气词误删的实词（「呃逆」「额度」「额外」「金额」等）
        guard preservesQuotedSpans(source: original, polished: cleaned),
              preservesProtectedRealWords(source: original, polished: cleaned) else {
            return nil
        }

        let normalized = VoiceTextNormalizer.normalize(cleaned)
        return normalized.isEmpty ? nil : normalized
    }

    static func contentCount(_ text: String) -> Int {
        contentScalars(text).count
    }

    /// 校验整理结果是否保持了原文中的阿拉伯数值表达（含正负号、小数点、范围符、百分号及紧邻量纲单位）。
    /// 仅当原文包含显式改口标记时，允许保留原文数值列表的有序非空子序列。
    static func preservesNumericExpressions(source: String, polished: String) -> Bool {
        let srcTokens = extractNumericTokens(source)
        let polTokens = extractNumericTokens(polished)
        if srcTokens == polTokens {
            return true
        }
        guard !srcTokens.isEmpty, !polTokens.isEmpty else {
            return false
        }
        let repairMarkers = ["不对", "不是", "错了", "说错", "讲错"]
        guard repairMarkers.contains(where: { source.contains($0) }) else {
            return false
        }
        return isOrderedSubsequence(polTokens, of: srcTokens)
    }

    private static let numericMultiCharCJKUnits = [
        "摄氏度",
        "公分", "厘米", "毫米", "微米", "纳米", "千米", "公里",
        "千克", "公斤", "毫升", "分钟", "小时",
    ]
    private static let numericSingleCharCJKUnits: Set<Character> = [
        "米", "寸", "尺", "克", "斤", "两", "吨", "升", "度",
        "元", "块", "角", "分", "万", "亿", "秒", "点",
        "天", "周", "月", "年", "个", "只", "箱", "件", "份",
        "次", "台", "张", "本", "条", "套", "层", "楼", "号",
    ]
    private static let numericASCIIUnits = [
        "ghz", "mhz", "khz", "mm", "cm", "km", "kg", "mg", "ml", "ms", "px", "gb", "mb", "kb", "db", "hz",
    ]
    private static let numericTrailingSymbols: Set<Character> = ["%", "‰", "℃", "℉", "°"]

    static func extractNumericTokens(_ text: String) -> [String] {
        let rawChars = Array(text)
        let n = rawChars.count
        guard n > 0 else { return [] }

        func normalizedDigit(_ ch: Character) -> Character? {
            guard let scalar = ch.unicodeScalars.first, ch.unicodeScalars.count == 1 else { return nil }
            let v = scalar.value
            if (0x30...0x39).contains(v) { return ch }
            if (0xFF10...0xFF19).contains(v), let ascii = UnicodeScalar(v - 0xFF10 + 0x30) {
                return Character(ascii)
            }
            return nil
        }

        func normalizedConnector(_ ch: Character) -> Character? {
            switch ch {
            case ".", "．": return "."
            case "-", "−", "–": return "-"
            case "~", "～": return "~"
            case ":", "：": return ":"
            case "/", "／": return "/"
            default: return nil
            }
        }

        func normalizedSign(_ ch: Character) -> Character? {
            switch ch {
            case "+", "＋": return "+"
            case "-", "−", "–": return "-"
            default: return nil
            }
        }

        func normalizedTrailingSymbol(_ ch: Character) -> Character? {
            if ch == "％" { return "%" }
            return numericTrailingSymbols.contains(ch) ? ch : nil
        }

        func isASCIILetter(_ ch: Character) -> Bool {
            guard let scalar = ch.unicodeScalars.first, ch.unicodeScalars.count == 1 else { return false }
            let v = scalar.value
            return (0x41...0x5A).contains(v) || (0x61...0x7A).contains(v)
        }

        var tokens: [String] = []
        var i = 0
        while i < n {
            var token = ""
            var startIdx = i

            if let sign = normalizedSign(rawChars[i]),
               i + 1 < n,
               normalizedDigit(rawChars[i + 1]) != nil {
                let prevIsAlnum = i > 0 && (normalizedDigit(rawChars[i - 1]) != nil || isASCIILetter(rawChars[i - 1]))
                if !prevIsAlnum {
                    token.append(sign)
                    startIdx = i + 1
                }
            }

            guard startIdx < n, normalizedDigit(rawChars[startIdx]) != nil else {
                i += 1
                continue
            }

            var j = startIdx
            while j < n {
                if let d = normalizedDigit(rawChars[j]) {
                    token.append(d)
                    j += 1
                } else if let conn = normalizedConnector(rawChars[j]),
                          j + 1 < n,
                          normalizedDigit(rawChars[j + 1]) != nil {
                    token.append(conn)
                    j += 1
                } else {
                    break
                }
            }

            // 紧随数值的符号（% / ‰ / ℃ / ℉ / °）
            if j < n, let sym = normalizedTrailingSymbol(rawChars[j]) {
                token.append(sym)
                j += 1
            } else {
                // 紧随数值（允许最多一个空格）的常见量纲单位
                let unitStart = (j < n && rawChars[j] == " ") ? j + 1 : j
                if unitStart < n {
                    var matchedUnit: String?
                    for u in numericMultiCharCJKUnits {
                        let uChars = Array(u)
                        if unitStart + uChars.count <= n && Array(rawChars[unitStart..<(unitStart + uChars.count)]) == uChars {
                            matchedUnit = u
                            j = unitStart + uChars.count
                            break
                        }
                    }
                    if matchedUnit == nil && numericSingleCharCJKUnits.contains(rawChars[unitStart]) {
                        matchedUnit = String(rawChars[unitStart])
                        j = unitStart + 1
                    }
                    if matchedUnit == nil {
                        for u in numericASCIIUnits {
                            let uLen = u.count
                            if unitStart + uLen <= n {
                                let slice = String(rawChars[unitStart..<(unitStart + uLen)]).lowercased()
                                let nextIsLetter = (unitStart + uLen < n) && isASCIILetter(rawChars[unitStart + uLen])
                                if slice == u && !nextIsLetter {
                                    matchedUnit = u
                                    j = unitStart + uLen
                                    break
                                }
                            }
                        }
                    }
                    if let matchedUnit {
                        token.append(matchedUnit)
                    }
                }
            }

            tokens.append(token)
            i = j
        }
        return tokens
    }

    private static let protectedRealWords = [
        "呃逆", "额度", "额外", "金额", "余额", "额定", "额满", "额头",
    ]

    private static func preservesProtectedRealWords(source: String, polished: String) -> Bool {
        let repairMarkers = ["不对", "不是", "错了", "说错", "讲错"]
        if repairMarkers.contains(where: { source.contains($0) }) {
            return true
        }
        for word in protectedRealWords {
            if source.contains(word) && !polished.contains(word) {
                return false
            }
        }
        return true
    }

    private static func preservesQuotedSpans(source: String, polished: String) -> Bool {
        let pairs: [(open: Character, close: Character)] = [
            ("“", "”"),
            ("「", "」"),
            ("『", "』"),
            ("\"", "\""),
        ]
        var idx = source.startIndex
        while idx < source.endIndex {
            let ch = source[idx]
            if let pair = pairs.first(where: { $0.open == ch }) {
                let innerStart = source.index(after: idx)
                if innerStart < source.endIndex,
                   let closeIdx = source[innerStart...].firstIndex(of: pair.close) {
                    let afterClose = source.index(after: closeIdx)
                    let coversWholeSource = (idx == source.startIndex && afterClose == source.endIndex)
                    if !coversWholeSource {
                        let inner = String(source[innerStart..<closeIdx])
                        if !inner.isEmpty && !polished.contains(inner) {
                            return false
                        }
                    }
                    idx = afterClose
                    continue
                }
            }
            idx = source.index(after: idx)
        }
        return true
    }

    private static func isOrderedSubsequence(_ sub: [String], of full: [String]) -> Bool {
        var idx = 0
        for item in full {
            if idx < sub.count && item == sub[idx] {
                idx += 1
            }
        }
        return idx == sub.count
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
