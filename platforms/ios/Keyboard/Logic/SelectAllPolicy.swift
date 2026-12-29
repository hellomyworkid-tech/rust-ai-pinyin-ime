import Foundation

/// 「全选」的降级边界。
///
/// iOS 的自定义键盘没有设置选区的公开接口。`UITextDocumentProxy` 虽然多数时候不是 `UITextInput`，
/// 但可以先试写选区、再试转发宿主的 `selectAll:`；都不行时对**短文本且光标已在末尾**的输入框做
/// 组字重绘（先把正文删掉，再用 `setMarkedText` 写回并全选组字区，宿主会把它画成选中态）。
///
/// 组字重绘的代价：正文临时变成组字，宿主的撤销记录断在这里；逐字删除对长文很慢，
/// 光标后还有内容时一次 `adjustTextPosition` 挪不到末尾、删除范围不可信。所以范围必须卡住。
/// 都做不到时只把全文记进缓存，让紧接的复制 / 剪切仍能上剪贴板（见 KeyboardViewController 的
/// `fullSelectionBuffer`）。
enum SelectAllPolicy {
    /// 组字重绘的字数上限：再多就只走缓存兜底，不删正文。
    static let remarkLimit = 500

    static func canRemark(documentLength: Int, caretAtEnd: Bool) -> Bool {
        caretAtEnd && documentLength > 0 && documentLength <= remarkLimit
    }

    /// 组字重绘成功后，正文是一段 marked text。宿主若在用户点击文本时丢弃它，正文会变空。
    /// 键盘自己写文档会先清掉 `marked`，所以走到判定时 `marked` 还在就说明这次变化来自宿主：
    /// 正文空 = 组字被丢弃，要把全文写回；正文还在（宿主 commit 成普通正文）= 内容没丢，不动。
    static func shouldRestoreDiscardedSelection(marked: String?, currentText: String) -> Bool {
        guard let marked = marked, !marked.isEmpty else { return false }
        return currentText.isEmpty
    }
}
