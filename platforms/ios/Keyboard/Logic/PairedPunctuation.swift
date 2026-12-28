import Foundation

/// 成对标点自动补全与选区包裹（对齐水杉 `SelectionWrapPolicy` / `PairedPunctuationPolicy`，
/// 与 Rust 侧 `crates/ime-session/src/paired_punctuation.rs` 保持同一套规则镜像）。
///
/// 只在中文标点模式生效（英文/代码模式原样输出单个符号，不破坏代码输入）：
/// - 输入一个左半符号 → 输出「左半 + 右半」，光标回退到两半之间；
/// - 选中文本后输入成对符号 → 一次输出「左半 + 选区 + 右半」，光标落在右半之后；
/// - 光标右侧正好是自动补出的右半时，按对应的闭合键只跨过它，不写出第二个右半；
/// - 引号共用物理键，成对模式下每次按键都开新的一对。
enum PairedPunctuation {
    static let maxDepth = 16

    /// 左半标点 → 对应右半标点
    static func pairedClosing(_ opening: Character) -> Character? {
        switch opening {
        case "“": return "”"
        case "‘": return "’"
        case "「": return "」"
        case "『": return "』"
        case "（": return "）"
        case "【": return "】"
        case "〖": return "〗"
        case "《": return "》"
        case "〈": return "〉"
        case "｛": return "｝"
        case "［": return "］"
        case "〔": return "〕"
        default: return nil
        }
    }

    /// 闭合标点 → 触发它的物理键（用于判断按下的闭合键能否跨过自动补出的右半）
    static func closingStepOverKey(_ closing: Character) -> Character? {
        switch closing {
        case "”", "』": return "\""
        case "’", "」": return "'"
        case "）": return ")"
        case "】", "〗", "］", "〕": return "]"
        case "｝": return "}"
        case "》", "〉": return ">"
        default: return nil
        }
    }

    /// 成对模式下每按一次引号键都开一对新引号：把交替出的右引号改回同一组的左引号
    static func reopenPairedQuote(key: Character, mark: Character) -> Character {
        switch (key, mark) {
        case ("\"", "”"): return "“"
        case ("\"", "』"): return "『"
        case ("'", "’"): return "‘"
        case ("'", "」"): return "「"
        default: return mark
        }
    }

    /// 自动补出右半后，键盘应执行的动作
    enum Action: Equatable {
        /// 不做成对处理，原样上屏
        case plain(String)
        /// 用「左半 + 选区 + 右半」一次替换选区（光标落在右半之后）
        case wrapSelection(String)
        /// 上屏成对符号，光标回退 1 字符居中
        case autoPair(String)
        /// 只把光标右移 1 字符、跨过已自动补出的右半，不上屏任何文本
        case stepOver
    }

    /// 记录「键盘自动补出的右半」的栈，带编辑器/焦点标识，防止跨输入框或宿主删改后误跨过
    final class Stack {
        private var entries: [(Character, UInt64)] = []

        var isEmpty: Bool { entries.isEmpty }

        func clear() { entries.removeAll() }

        func push(_ closing: Character, editor: UInt64) {
            guard editor != 0 else { return }
            entries.append((closing, editor))
            if entries.count > maxDepth { entries.removeFirst() }
        }

        /// 按 `key` 上屏 `resolved` 时，判断是否跨过栈顶右半。
        /// `after` 为光标右侧文本：`Some` 时必须以栈顶右半开头（宿主已删改/鼠标移走则清栈）；
        /// `nil` 表示宿主不提供右侧文本，仅凭栈判断。
        /// 返回 `true` 表示调用方应右移光标 1 字符、不写文本。
        func stepOver(key: Character, resolved: Character, editor: UInt64, after: String?) -> Bool {
            guard let expectedKey = closingStepOverKey(resolved) else { return false }
            guard let (top, topEditor) = entries.last else { return false }
            // 键必须能触发这一类闭合符：物理闭合键或字面前标点本身
            guard key == expectedKey || key == top else {
                clear()
                return false
            }
            guard top == resolved, topEditor == editor, editor != 0 else {
                clear()
                return false
            }
            if let after, !after.hasPrefix(String(resolved)) {
                clear()
                return false
            }
            entries.removeLast()
            return true
        }
    }

    /// 一次标点按键的统一决策，与 Rust `resolve_paired_action` 一一对应
    static func resolve(
        key: Character,
        resolved: String,
        selectedText: String,
        after: String?,
        editor: UInt64,
        enabled: Bool,
        stack: Stack
    ) -> Action {
        guard enabled else {
            stack.clear()
            return .plain(resolved)
        }
        // 多字符标点（`……`、`——` 等）不成对
        guard resolved.count == 1, let mark = resolved.first else {
            return .plain(resolved)
        }

        // 1) 无选区时跨过光标右侧已自动补出的右半；有选区时不能跨过，应包裹选区
        if selectedText.isEmpty,
           closingStepOverKey(mark) != nil,
           stack.stepOver(key: key, resolved: mark, editor: editor, after: after) {
            return .stepOver
        }

        let opening = reopenPairedQuote(key: key, mark: mark)
        guard let closing = pairedClosing(opening) else {
            return .plain(resolved)
        }

        // 2) 选中文本后输入成对标点：一次写出「左半 + 选区 + 右半」，不动跨过栈
        if !selectedText.isEmpty {
            return .wrapSelection(String(opening) + selectedText + String(closing))
        }

        // 3) 单符号输入：补出右半并记入栈，光标回退到两半之间
        stack.push(closing, editor: editor)
        return .autoPair(String(opening) + String(closing))
    }
}
