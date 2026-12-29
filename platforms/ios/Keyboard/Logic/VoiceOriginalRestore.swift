import Foundation

/// 「还原原文」前的核对：光标前还是不是刚才上屏的那段整理后的文字。
enum VoiceOriginalRestore {
    /// 宿主只给了一部分上文时，至少要有这么多字才算数。
    /// 截断的窗口有几百字（标准输入框实测 500）；比这还短的，更可能是文字被删得只剩一截，而不是被截断
    static let minimumPartialContext = 100

    /// 可以还原时返回要退格的次数，否则返回 nil。
    /// 退格一次删一个完整的字，所以按字数算；上文被截断时也按整段上屏的文字算，不按看得见的部分算。
    /// allowPartial：上文被截断时，看得见的末尾一段对得上就算数。看不见的前半段验不了，
    /// 所以上屏以后宿主那边动过文字或光标的，调用方要传 false
    static func deletionCount(committed: String, contextBefore: String?, allowPartial: Bool = true) -> Int? {
        guard let contextBefore, !committed.isEmpty else { return nil }
        if contextBefore.hasSuffix(committed) { return committed.count }
        guard allowPartial else { return nil }
        // 截断处可能切开一个表情，所以按编码单位核对，不按字
        var visible = Array(contextBefore.utf16)
        let expected = Array(committed.utf16)
        guard contextBefore.count >= minimumPartialContext, visible.count < expected.count else { return nil }
        // 切在一个字的两个单位之间时，剩下的半个可能已经变成替换符，不作数
        if visible.first == 0xFFFD { visible.removeFirst() }
        guard expected.suffix(visible.count).elementsEqual(visible) else { return nil }
        return committed.count
    }
}
