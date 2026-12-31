import UIKit

/// 把 TextOutput 接到 UIInputViewController 的 textDocumentProxy 上
final class ProxyTextOutput: TextOutput {
    private weak var controller: UIInputViewController?
    /// 键盘往输入框里写字之前调用
    var willInsert: (() -> Void)?

    init(controller: UIInputViewController) {
        self.controller = controller
    }

    var documentContextBeforeInput: String? {
        MainActor.assumeIsolated { controller?.textDocumentProxy.documentContextBeforeInput }
    }

    var documentContextAfterInput: String? {
        MainActor.assumeIsolated { controller?.textDocumentProxy.documentContextAfterInput }
    }

    var selectedText: String? {
        MainActor.assumeIsolated { controller?.textDocumentProxy.selectedText }
    }

    func restoreText(_ text: String) {
        MainActor.assumeIsolated { controller?.textDocumentProxy.insertText(text) }
    }

    func insertText(_ text: String) {
        MainActor.assumeIsolated {
            willInsert?()
            controller?.textDocumentProxy.insertText(text)
        }
    }

    func deleteBackward() {
        MainActor.assumeIsolated { controller?.textDocumentProxy.deleteBackward() }
    }

    func adjustTextPosition(byCharacterOffset offset: Int) {
        guard offset != 0 else { return }
        MainActor.assumeIsolated { controller?.textDocumentProxy.adjustTextPosition(byCharacterOffset: offset) }
    }
}
