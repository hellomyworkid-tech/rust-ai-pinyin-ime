import Foundation

/// 中文模式下标点键的映射：键位按 ASCII 定义，中文模式默认输出全角中文标点，英文模式原样输出。
/// 支持语境感知智能半角：
/// - 时间/比例/主机端口/协议与命名空间（`12:00`、`localhost:8080`、`https://`、`std::`）自动输出半角 `:`；
/// - 小数/IP/版本号/域名/邮箱/路径（`3.14`、`192.168.1.1`、`www.baidu.com`、`user@gmail.com`、`src/main.rs`）自动输出半角 `.`；
/// - 活跃 URL/路径查询串（`https://...`、`localhost:8080/api?...`）内自动保持 `?`、`:`、`.`、`_`、`~` 半角，不破坏普通中文句末标点；
/// - 英文缩写与标识符（`don't`、`user_id`、`print(1, 2)`）自动保持 `'`、`_`、`(`、`,` 半角；
/// - 闭括号 `)` / `]` / `}` / `>` 与引号按最近未闭合开括号/开引号自动配对全/半角；
/// - 中文句尾英文词后先输出 `。`（如「我买了iPhone。」），若紧接着输入纯小写域名/后缀（如 `com`/`rs`）则由 InputController 后置升级为 `.`（如「打开GitHub.com」）。
enum PunctuationMap {
    private static let chinese: [String: String] = [
        ",": "，", ".": "。", "?": "？", "!": "！", ":": "：", ";": "；",
        "(": "（", ")": "）", "[": "【", "]": "】", "{": "｛", "}": "｝",
        "<": "《", ">": "》", "\\": "、", "^": "……", "...": "……", "_": "——", "~": "～",
        "$": "￥", "¥": "￥", "`": "·", "•": "·",
    ]

    private static let contextSensitiveSymbols: Set<String> = [
        ":", ".", ",", ";", "_", "~", "?", "\"", "'", "(", ")", "[", "]", "{", "}", "<", ">",
    ]

    /// 该标点在中文模式下是否需要根据光标前上文决定全/半角或配对方向
    static func usesContext(for ascii: String) -> Bool {
        contextSensitiveSymbols.contains(ascii)
    }

    /// 键面主字符或放大气泡里显示的文字
    static func label(for ascii: String, chineseMode: Bool) -> String {
        guard chineseMode else {
            switch ascii {
            case "“": return "\""
            case "”": return "'"
            default: return ascii
            }
        }
        switch ascii {
        case "\"": return "“”"
        case "'": return "‘’"
        case "“": return "“"
        case "”": return "”"
        default: return chinese[ascii] ?? ascii
        }
    }

    /// 键帽顶部上划提示小字：保持紧凑居中（如 `:` `;` `?` `!` `...`），中文特有符号显示 `。` `、` `“` `”`
    static func subLabel(for ascii: String, chineseMode: Bool) -> String {
        guard chineseMode else {
            return label(for: ascii, chineseMode: false)
        }
        switch ascii {
        case ".": return "。"
        case "\\": return "、"
        case "“": return "“"
        case "”": return "”"
        default: return ascii
        }
    }

    /// 按下或上划后实际上屏的文字。中文模式下结合光标前上文进行智能半角与配对判定；左右独立引号键直接输出对应引号
    static func output(for ascii: String, chineseMode: Bool, contextBefore: String?) -> String {
        guard chineseMode else {
            switch ascii {
            case "“": return "\""
            case "”": return "'"
            default: return ascii
            }
        }
        switch ascii {
        case "\"":
            return smartDoubleQuote(contextBefore: contextBefore)
        case "'":
            return smartSingleQuote(contextBefore: contextBefore)
        case "“":
            return "“"
        case "”":
            return "”"
        case ":":
            return shouldUseHalfWidthColon(contextBefore: contextBefore) ? ":" : "："
        case ".":
            return shouldUseHalfWidthDot(contextBefore: contextBefore) ? "." : "。"
        case ",":
            return shouldUseHalfWidthComma(contextBefore: contextBefore) ? "," : "，"
        case "?":
            return isInsideActiveURL(contextBefore: contextBefore) ? "?" : "？"
        case ";":
            return isInsideActiveURL(contextBefore: contextBefore) ? ";" : "；"
        case "_":
            return shouldUseHalfWidthUnderscore(contextBefore: contextBefore) ? "_" : "——"
        case "~":
            return (isInsideActiveURL(contextBefore: contextBefore) || isInsideFilePath(contextBefore: contextBefore)) ? "~" : "～"
        case "(":
            return shouldUseHalfWidthOpenParen(contextBefore: contextBefore) ? "(" : "（"
        case ")":
            return pairedCloser(asciiClose: ")", fullClose: "）", asciiOpen: "(", fullOpen: "（", contextBefore: contextBefore)
        case "]":
            return pairedCloser(asciiClose: "]", fullClose: "】", asciiOpen: "[", fullOpen: "【", contextBefore: contextBefore)
        case "}":
            return pairedCloser(asciiClose: "}", fullClose: "｝", asciiOpen: "{", fullOpen: "｛", contextBefore: contextBefore)
        case ">":
            return pairedCloser(asciiClose: ">", fullClose: "》", asciiOpen: "<", fullOpen: "《", contextBefore: contextBefore)
        default:
            return chinese[ascii] ?? ascii
        }
    }

    /// 刚刚在英文词或时间后先输出了 `。`（如「我买了iPhone。」或「现在12:00。」）时，
    /// 是否允许在紧接着提交纯小写英文/数字后缀（如 `com`、`rs`、`500`）时将 `。` 自动升级为半角 `.`
    static func canRetroactivelyConvertDot(contextBefore: String?) -> Bool {
        guard let last = contextBefore?.last else { return false }
        return last.isASCIILetterOrDigit
    }

    /// 判断紧接在 `。` 后提交的文本是否像域名顶级域 / 文件扩展名 / 毫秒小数：
    /// - 纯 ASCII 小写字母或数字（如 `com`、`rs`、`500`）
    /// - 或引擎自动规范化为纯大写的 2~4 字母后缀（如输入 `ai` 上屏 `AI`、输入 `io`/`md` 上屏 `IO`/`MD`）
    static func shouldRetroactivelyUpgradeDot(followedBy text: String) -> Bool {
        guard !text.isEmpty, text.count <= 16 else { return false }
        if text.allSatisfy({ $0.isASCIILowercase || $0.isASCIIDigit }) {
            return true
        }
        if (2...4).contains(text.count), text.allSatisfy(\.isASCIIUppercase) {
            return true
        }
        return false
    }

    // MARK: - 智能半角判定

    private static func trailingASCIIToken(in context: String?) -> Substring {
        guard let context, !context.isEmpty else { return "" }
        var idx = context.endIndex
        while idx > context.startIndex {
            let prev = context.index(before: idx)
            let ch = context[prev]
            guard ch.isASCII && !ch.isWhitespace else { break }
            idx = prev
        }
        return context[idx...]
    }

    private static func hasNonASCII(in context: String?) -> Bool {
        guard let context else { return false }
        return context.contains { !$0.isASCII }
    }

    /// `12:00`、`23:59:59`、`localhost:8080`、`https://`、`std::`、`C:\`、`foo:bar`
    private static func shouldUseHalfWidthColon(contextBefore: String?) -> Bool {
        guard let last = contextBefore?.last else { return false }
        if last.isASCIILetterOrDigit { return true }
        if last == ":" {
            // `std::` / `::` 命名空间连写，仅在前文末尾是 ASCII 时保持半角
            let token = trailingASCIIToken(in: contextBefore)
            return token.count >= 2 || !hasNonASCII(in: contextBefore)
        }
        return false
    }

    /// `3.14`、`192.168.1.1`、`v1.0.2`、`www.baidu.com`、`https://github.com`、`user@gmail.com`、`src/main.rs`、`github.com`（纯 ASCII 上文）
    private static func shouldUseHalfWidthDot(contextBefore: String?) -> Bool {
        guard let context = contextBefore, let last = context.last else { return false }
        let token = trailingASCIIToken(in: context)
        if last.isASCIIDigit {
            // 时钟时间（如「现在12:00」+ 句号）默认先出中文句号，避免破坏「现在12:00。」；
            // 若紧接着输入毫秒数字（如 `.500`），由后置升级自动改为半角 `.`
            if isClockTimeToken(token) { return false }
            return true
        }
        guard last.isASCIILetter else { return false }
        if isURLSchemeOrHostPrefix(token) || isInsideActiveURL(contextBefore: context) || isInsideFilePath(contextBefore: context) {
            return true
        }
        // 已包含 `.`、`@`、`_`（如 `foo.bar`、`a@gmail`、`my_file`）的连续 ASCII 词段
        if token.contains(".") || token.contains("@") || token.contains("_") {
            return true
        }
        // 整段上文不含中文（纯英文/域名/文件名输入场景，如直接输入 `github.com`、`main.rs`）
        if !hasNonASCII(in: context) {
            return true
        }
        return false
    }

    /// 逗号在未闭合的半角 `(` / `[` / `{`（如 `foo(1, 2)`、`[1, 2, 3]`）或活跃 URL 查询串内输出半角 `,`，
    /// 普通中文夹数字/日期/路径场景（如「买了3，花了5块」「今天11/29，周末」「编辑src/main.rs，改一下」）保持中文 `，`
    private static func shouldUseHalfWidthComma(contextBefore: String?) -> Bool {
        guard let context = contextBefore, !context.isEmpty else { return false }
        if isInsideActiveURL(contextBefore: context) { return true }
        if isInsideUnmatchedHalfWidthBracket(contextBefore: context) {
            let trimmed = context.last { !$0.isWhitespace }
            if let ch = trimmed, ch.isASCII {
                return true
            }
        }
        return false
    }

    /// `user_id`、`snake_case`、`v1_0` 自动半角 `_`；中文或空白后保持破折号 `——`
    private static func shouldUseHalfWidthUnderscore(contextBefore: String?) -> Bool {
        guard let last = contextBefore?.last else { return false }
        return last.isASCIILetterOrDigit || last == "_"
            || isInsideActiveURL(contextBefore: contextBefore)
            || isInsideFilePath(contextBefore: contextBefore)
    }

    /// 代码/函数调用场景（纯 ASCII 上文的 `print(`、`f(`，或含 `.`/`_`/`::`/`/` 的标识符如 `console.log(`、`std::max(`）自动半角 `(`；
    /// 中文夹英文名词（如「我买了iPhone（国行）」）保持中文 `（`
    private static func shouldUseHalfWidthOpenParen(contextBefore: String?) -> Bool {
        guard let context = contextBefore, let last = context.last else { return false }
        if isInsideActiveURL(contextBefore: context) { return true }
        guard last.isASCIILetterOrDigit || last == "_" else { return false }
        let token = trailingASCIIToken(in: context)
        if token.contains(".") || token.contains("_") || token.contains("::") {
            return true
        }
        return !hasNonASCII(in: context)
    }

    /// 活跃 URL 串（含 `://` 如 `https://...`，或 `<host>:<port>/...` 如 `localhost:8080/api`）：
    /// 期间 `?`、`;`、`,`、`.`、`:` 保持半角；一旦键入空格或中文立即恢复中文标点
    private static func isInsideActiveURL(contextBefore: String?) -> Bool {
        let token = trailingASCIIToken(in: contextBefore)
        guard token.count >= 4 else { return false }
        if token.contains("://") { return true }
        if let colonIdx = token.firstIndex(of: ":"),
           let slashIdx = token[colonIdx...].firstIndex(of: "/") {
            let host = token[..<colonIdx]
            let port = token[token.index(after: colonIdx)..<slashIdx]
            return !host.isEmpty && !port.isEmpty && port.allSatisfy(\.isASCIIDigit)
        }
        return false
    }

    /// 活跃文件路径串（如 `/usr/bin`、`~/dir`、`./app`、`src/main`），排除纯数字日期/分数（`11/29`、`3/4`）
    private static func isInsideFilePath(contextBefore: String?) -> Bool {
        let token = trailingASCIIToken(in: contextBefore)
        guard token.count >= 2, token.contains("/") else { return false }
        if token.hasPrefix("/") || token.hasPrefix("~/") || token.hasPrefix("./") || token.hasPrefix("../") {
            return true
        }
        return token.contains(where: \.isASCIILetter)
    }

    private static func isURLSchemeOrHostPrefix(_ token: Substring) -> Bool {
        let lower = token.lowercased()
        return lower == "www" || lower == "http" || lower == "https" || lower == "ftp" || lower == "localhost"
    }

    /// 判断是否为纯时钟时间串（如 `12:00`、`9:30`、`23:59:59`），而非含小数点的 IP/版本号
    private static func isClockTimeToken(_ token: Substring) -> Bool {
        guard token.contains(":"), !token.contains("."), !token.contains("/") else { return false }
        let parts = token.split(separator: ":", omittingEmptySubsequences: false)
        guard parts.count == 2 || parts.count == 3 else { return false }
        return parts.allSatisfy { !$0.isEmpty && $0.count <= 2 && $0.allSatisfy(\.isASCIIDigit) }
    }

    /// 单引号：英文词中缩写/所有格（`don't`、`it's`、`Swift's`）输出半角 `'`；其余按中文单引号 `‘’` 配对
    private static func smartSingleQuote(contextBefore: String?) -> String {
        if let last = contextBefore?.last, last.isASCIILetter {
            return "'"
        }
        return pairedQuote(open: "‘", close: "’", contextBefore: contextBefore)
    }

    /// 双引号：代码赋值/键值（`id="1"`、`key:"v"`）或闭合同一行纯 ASCII 串内的半角 `"` 时输出半角 `"`；
    /// 若上文早先出现过孤立英寸符号（如 `27" 显示器，他说`）且其后已有中文或换行，则恢复正常中文双引号 `“”` 配对
    private static func smartDoubleQuote(contextBefore: String?) -> String {
        if let context = contextBefore {
            if let last = context.last, (last == "=" || last == ":"),
               trailingASCIIToken(in: context).count >= 2 {
                return "\""
            }
            let asciiQuotes = context.filter { $0 == "\"" }.count
            if asciiQuotes % 2 == 1, let lastAsciiQuoteIdx = context.lastIndex(of: "\"") {
                let tailAfterQuote = context[context.index(after: lastAsciiQuoteIdx)...]
                let staysInCodeSpan = !tailAfterQuote.contains(where: { !$0.isASCII || $0 == "\n" || $0 == "\r" })
                if staysInCodeSpan {
                    let lastChinese = context.last(where: { $0 == "“" || $0 == "”" })
                    if lastChinese != "“" {
                        return "\""
                    }
                }
            }
        }
        return pairedQuote(open: "“", close: "”", contextBefore: contextBefore)
    }

    /// 闭括号智能配对：向前查找最近一个未闭合的同类开括号，按其全/半角决定闭括号形态（如 `(中文)` → `)`、`（abc）` → `）`）
    private static func pairedCloser(
        asciiClose: Character,
        fullClose: Character,
        asciiOpen: Character,
        fullOpen: Character,
        contextBefore: String?
    ) -> String {
        if let context = contextBefore {
            var depth = 0
            for ch in context.reversed() {
                if ch == asciiClose || ch == fullClose {
                    depth += 1
                } else if ch == asciiOpen {
                    if depth == 0 { return String(asciiClose) }
                    depth -= 1
                } else if ch == fullOpen {
                    if depth == 0 { return String(fullClose) }
                    depth -= 1
                }
            }
        }
        if isInsideActiveURL(contextBefore: contextBefore) {
            return String(asciiClose)
        }
        return String(fullClose)
    }

    /// 检查是否位于纯 ASCII 代码/列表的未闭合半角开括号内（如 `print(1`、`[1, 2`）；
    /// 若括号内已包含中文注释（如 `(注：买了3`），返回 false 以保持中文逗号 `，`
    private static func isInsideUnmatchedHalfWidthBracket(contextBefore: String) -> Bool {
        var paren = 0
        var square = 0
        var curly = 0
        var idx = contextBefore.endIndex
        while idx > contextBefore.startIndex {
            idx = contextBefore.index(before: idx)
            let ch = contextBefore[idx]
            switch ch {
            case ")": paren += 1
            case "(":
                if paren == 0 {
                    let inside = contextBefore[contextBefore.index(after: idx)...]
                    return inside.allSatisfy(\.isASCII)
                }
                paren -= 1
            case "）": paren += 1
            case "（":
                if paren == 0 { return false }
                paren -= 1
            case "]": square += 1
            case "[":
                if square == 0 {
                    let inside = contextBefore[contextBefore.index(after: idx)...]
                    return inside.allSatisfy(\.isASCII)
                }
                square -= 1
            case "】": square += 1
            case "【":
                if square == 0 { return false }
                square -= 1
            case "}": curly += 1
            case "{":
                if curly == 0 {
                    let inside = contextBefore[contextBefore.index(after: idx)...]
                    return inside.allSatisfy(\.isASCII)
                }
                curly -= 1
            case "｝": curly += 1
            case "｛":
                if curly == 0 { return false }
                curly -= 1
            default: break
            }
        }
        return false
    }

    /// 上文里最近的一个同类引号是左引号，就补右引号；否则开一个新的左引号
    private static func pairedQuote(open: Character, close: Character, contextBefore: String?) -> String {
        guard let context = contextBefore,
              let last = context.last(where: { $0 == open || $0 == close }) else {
            return String(open)
        }
        return String(last == open ? close : open)
    }
}

private extension Character {
    var isASCIIDigit: Bool {
        guard let v = asciiValue else { return false }
        return v >= 48 && v <= 57
    }

    var isASCIILowercase: Bool {
        guard let v = asciiValue else { return false }
        return v >= 97 && v <= 122
    }

    var isASCIIUppercase: Bool {
        guard let v = asciiValue else { return false }
        return v >= 65 && v <= 90
    }

    var isASCIILetter: Bool {
        guard let v = asciiValue else { return false }
        return (v >= 65 && v <= 90) || (v >= 97 && v <= 122)
    }

    var isASCIILetterOrDigit: Bool {
        isASCIILetter || isASCIIDigit
    }
}
