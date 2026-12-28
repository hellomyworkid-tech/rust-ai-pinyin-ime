import UIKit

/// 把 TextOutput 接到 UIInputViewController 的 textDocumentProxy 上
final class ProxyTextOutput: TextOutput {
    private weak var controller: UIInputViewController?

    /// 键盘经本代理主动改动宿主文档时回调。键盘自己写文档不会触发 textDidChange，
    /// 而宿主丢弃 marked text 会。全选的组字重绘靠这个区分两者，避免把用户主动输入/删除误判成丢弃。
    var onWrite: (() -> Void)?

    init(controller: UIInputViewController) {
        self.controller = controller
    }

    var documentContextBeforeInput: String? {
        MainActor.assumeIsolated { controller?.textDocumentProxy.documentContextBeforeInput }
    }

    /// 宿主当前选中的文字。键盘扩展只能读，不能自己选中
    var selectedText: String? {
        MainActor.assumeIsolated {
            let selected = controller?.textDocumentProxy.selectedText
            return (selected?.isEmpty ?? true) ? nil : selected
        }
    }

    var documentContextAfterInput: String? {
        MainActor.assumeIsolated { controller?.textDocumentProxy.documentContextAfterInput }
    }

    var supportsCaretMovement: Bool { true }

    func insertText(_ text: String) {
        MainActor.assumeIsolated {
            controller?.textDocumentProxy.insertText(text)
            onWrite?()
        }
    }

    func deleteBackward() {
        MainActor.assumeIsolated {
            controller?.textDocumentProxy.deleteBackward()
            onWrite?()
        }
    }

    func adjustTextPosition(byCharacterOffset offset: Int) {
        guard offset != 0 else { return }
        MainActor.assumeIsolated { controller?.textDocumentProxy.adjustTextPosition(byCharacterOffset: offset) }
    }
}
