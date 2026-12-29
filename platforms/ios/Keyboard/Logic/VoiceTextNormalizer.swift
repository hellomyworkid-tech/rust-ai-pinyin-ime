import Foundation

/// 规范化端侧语音模型输出的文本：
/// - 去掉首尾空白并将连续空白折叠为单个半角空格；
/// - 移除 CJK 标点/全角符号旁或汉字之间的多余空格（例如 `了 ，` → `了，`，`你 好` → `你好`）；
/// - 保留中英文之间、中文与数字之间及英文单词之间的自然空格。
enum VoiceTextNormalizer {
    static func normalize(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "" }

        let scalars = Array(trimmed.unicodeScalars)
        var result = String.UnicodeScalarView()
        result.reserveCapacity(scalars.count)

        var i = 0
        while i < scalars.count {
            if isWhitespace(scalars[i]) {
                let start = i
                while i < scalars.count && isWhitespace(scalars[i]) {
                    i += 1
                }
                let prev = start > 0 ? scalars[start - 1] : nil
                let next = i < scalars.count ? scalars[i] : nil
                guard let prev, let next else { continue }

                let dropSpace = isCJKPunctOrFullwidth(prev)
                    || isCJKPunctOrFullwidth(next)
                    || (isHan(prev) && isHan(next))
                if !dropSpace {
                    result.append(" ")
                }
            } else {
                result.append(scalars[i])
                i += 1
            }
        }
        return String(result)
    }

    private static func isWhitespace(_ scalar: UnicodeScalar) -> Bool {
        CharacterSet.whitespacesAndNewlines.contains(scalar)
    }

    private static func isCJKPunctOrFullwidth(_ scalar: UnicodeScalar) -> Bool {
        let v = scalar.value
        return (0x3000...0x303F).contains(v) || (0xFF00...0xFFEF).contains(v)
    }

    private static func isHan(_ scalar: UnicodeScalar) -> Bool {
        let v = scalar.value
        return (0x4E00...0x9FFF).contains(v) || (0x3400...0x4DBF).contains(v)
    }
}
