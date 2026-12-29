import Foundation

/// 「添加词条」录入面板的纯逻辑：编码规范化、英文大小写转换（段控件 + 逐字切换）、保存前校验。
///
/// 放在 `Logic` 里、不依赖 UIKit：单测可以直接覆盖，界面只负责把状态画出来。
enum UserWordDraft {
    /// 英文大小写段控件的三档：`aa` 原样小写 / `Aa` 首字母大写 / `AA` 全大写
    enum CaseMode: Int, CaseIterable {
        case lower
        case capitalized
        case upper
    }

    /// 编码规范化：只留 ASCII 字母数字并转小写，与引擎 `UserDict::normalize_key` 保持一致。
    /// 拼音编码里的分隔符（`shu'ru'fa`）会被去掉。
    static func normalizedCode(_ raw: String) -> String {
        String(raw.filter { $0.isASCII && ($0.isLetter || $0.isNumber) }).lowercased()
    }

    /// 编码是否只由合法字符组成（字母、数字、拼音分隔符 `'`，以及首尾空白）
    static func isValidCode(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return false }
        return trimmed.allSatisfy { ch in
            ch.isASCII && (ch.isLetter || ch.isNumber || ch == "'")
        }
    }

    /// 词条是不是「英文/ASCII 词」：决定要不要显示大小写段控件和逐字切换。
    /// 空串也显示（让用户先选好大小写档位再打字）；只要出现非 ASCII 字符（中文词）就不显示。
    static func showsCaseControl(for word: String) -> Bool {
        !word.contains { !$0.isASCII }
    }

    /// 词条里有没有可以逐字切换大小写的英文字母
    static func hasToggleableLetter(_ word: String) -> Bool {
        word.contains { $0.isASCII && $0.isLetter }
    }

    /// 按档位转换大小写：全小写 / 首字母大写 / 全大写
    static func applying(_ mode: CaseMode, to word: String) -> String {
        switch mode {
        case .lower:
            return word.lowercased()
        case .upper:
            return word.uppercased()
        case .capitalized:
            guard let first = word.first else { return word }
            return String(first).uppercased() + word.dropFirst().lowercased()
        }
    }

    /// 把词条里第 `index` 个字符（`Character` 下标）的大小写翻过来。
    /// 只处理 ASCII 字母，其它字符（数字、符号）原样返回。
    static func togglingCase(_ word: String, at index: Int) -> String {
        var chars = Array(word)
        guard chars.indices.contains(index) else { return word }
        let ch = chars[index]
        guard ch.isASCII, ch.isLetter else { return word }
        if ch.isUppercase {
            chars[index] = Character(ch.lowercased())
        } else {
            chars[index] = Character(ch.uppercased())
        }
        return String(chars)
    }

    /// 保存前校验。返回 nil 表示可以保存，否则是给用户看的一句原因。
    /// 规则与引擎侧一致：编码只能字母数字、词条非空；纯小写英文回显（词 == 编码）
    /// 会被 `UserDict::is_polluted_entry` 挡掉，这里提前拦下并说明原因。
    static func validationError(code: String, word: String) -> String? {
        let trimmedCode = code.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedWord = word.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmedCode.isEmpty { return "请先填写编码" }
        if !isValidCode(trimmedCode) { return "编码只能包含字母和数字" }
        if trimmedWord.isEmpty { return "请先填写词条" }
        let norm = normalizedCode(trimmedCode)
        let isAllLowerAscii = trimmedWord.unicodeScalars.allSatisfy { $0.value >= 97 && $0.value <= 122 }
        if isAllLowerAscii && trimmedWord == norm {
            return "全小写英文直接输入即可，无需添加"
        }
        return nil
    }
}
