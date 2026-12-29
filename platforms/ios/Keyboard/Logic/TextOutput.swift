import Foundation

/// 键盘往宿主输入框写字的最小接口。
/// 键盘里由 UITextDocumentProxy 包一层实现（见 ProxyTextOutput），测试里用记录型假实现。
protocol TextOutput: AnyObject {
    /// 光标前的文本。系统只给一小段（两三百字），也可能是 nil
    var documentContextBeforeInput: String? { get }
    /// 光标后的文本，同样只有一小段，也可能是 nil
    var documentContextAfterInput: String? { get }
    func insertText(_ text: String)
    func deleteBackward()
    /// 移动宿主输入框光标位置（负值向左，正值向右），用于长按空格触控板。
    /// 系统按 UTF-16 单位计数，一个表情占好几个单位（换算见 HostCursorTracker）
    func adjustTextPosition(byCharacterOffset offset: Int)
}
