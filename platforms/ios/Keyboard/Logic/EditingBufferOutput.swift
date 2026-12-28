import Foundation

/// 在键盘内编辑文字（常用语、添加词条）时临时顶替 `InputController.output` 的「假输入框」。
///
/// 键盘扩展里没法给 `UITextField` 提供系统键盘（扩展自己就是输入视图，放真输入框要么弹不出来、
/// 要么把自己的键盘递归叫出来），所以编辑长文本只能复用自己这盘键：把 `output` 换成它以后，
/// 拼音解码、候选选择、退格、空格全走原来那条路，只是文字落进这里的缓冲，而不是宿主 App 的输入框。
///
/// 顺带把 `documentContextBeforeInput` 也交出去：引擎拿它做上文重排，
/// 编辑时「上文」就是这条内容已经写好的那部分。
final class EditingBufferOutput: TextOutput {
    /// 当前这一栏的内容
    private(set) var text = ""

    /// 内容变了（控制器用它重画编辑栏）
    var onChange: (() -> Void)?

    var documentContextBeforeInput: String? { text }

    func insertText(_ text: String) {
        guard !text.isEmpty else { return }
        self.text += text
        onChange?()
    }

    func deleteBackward() {
        guard !text.isEmpty else { return }
        // 按「字符」删：`removeLast()` 删的是一个 Character，中文和 emoji 都不会被劈成半个
        text.removeLast()
        onChange?()
    }

    /// 编辑缓冲里没有光标概念：长按空格的触控板移动光标在这里不生效
    func adjustTextPosition(byCharacterOffset offset: Int) {}

    /// 整段替换（切栏、进入编辑时装载草稿）
    func replace(with text: String) {
        guard self.text != text else { return }
        self.text = text
        onChange?()
    }
}
