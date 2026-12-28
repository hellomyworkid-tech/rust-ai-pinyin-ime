import Foundation

/// 键盘往宿主输入框写字的最小接口。
/// 键盘里由 UITextDocumentProxy 包一层实现（见 ProxyTextOutput），测试里用记录型假实现。
protocol TextOutput: AnyObject {
    /// 光标前的文本。系统只给一小段（两三百字），也可能是 nil
    var documentContextBeforeInput: String? { get }
    /// 输入框里当前选中的文字，没有选中时为 nil。键盘扩展只能读宿主已有的选区，复制/剪切靠它。
    var selectedText: String? { get }
    func insertText(_ text: String)
    func deleteBackward()
    /// 光标后的文本（成对符号跨过自动补出的右半时用来核对宿主是否删改过）
    var documentContextAfterInput: String? { get }
    /// 宿主是否支持移动光标（真机代理支持；编辑缓冲等假输入框没有光标概念，成对符号需跳过）
    var supportsCaretMovement: Bool { get }
    /// 移动宿主输入框光标位置（负值向左，正值向右），用于长按空格触控板与成对符号光标居中
    func adjustTextPosition(byCharacterOffset offset: Int)
}

extension TextOutput {
    /// 默认「没有选中」：编辑常用语的缓冲、测试假实现都不需要选区概念
    var selectedText: String? { nil }
    /// 默认不提供光标后文本，也不承诺可移动光标
    var documentContextAfterInput: String? { nil }
    var supportsCaretMovement: Bool { false }
}
