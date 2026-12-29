import Foundation

/// 记录型的宿主输入框：记下每次写入 / 删除，并模拟宿主里的文本
final class RecordingTextOutput: TextOutput {
    enum Operation: Equatable {
        case insert(String)
        case delete
        case moveCursor(Int)
    }

    private(set) var operations: [Operation] = []
    /// 宿主输入框里光标前的全部文本
    var hostText = ""
    /// 宿主只给这么长的上文（真机大约两三百字）
    var contextWindow = 250
    /// 模拟宿主拿不到上文的情况
    var contextUnavailable = false
    private(set) var contextReads = 0
    /// 成对符号测试用：模拟宿主支持光标移动（真机 textDocumentProxy 为 true）
    var caretMovementSupported = false
    /// 成对符号测试用：模拟宿主当前选中的文字
    var selectedTextOverride: String?
    /// 成对符号测试用：模拟光标右侧文本
    var afterText = ""

    var documentContextBeforeInput: String? {
        contextReads += 1
        return contextUnavailable ? nil : String(hostText.suffix(contextWindow))
    }

    var documentContextAfterInput: String? { afterText }
    var supportsCaretMovement: Bool { caretMovementSupported }
    var selectedText: String? {
        (selectedTextOverride?.isEmpty ?? true) ? nil : selectedTextOverride
    }

    func insertText(_ text: String) {
        operations.append(.insert(text))
        if let selected = selectedTextOverride, !selected.isEmpty {
            // 选区约定在 hostText 末尾：insertText 一次替换选区
            if hostText.hasSuffix(selected) {
                hostText.removeLast(selected.count)
            }
            selectedTextOverride = nil
        }
        hostText += text
    }

    func deleteBackward() {
        operations.append(.delete)
        if !hostText.isEmpty { hostText.removeLast() }
    }

    func adjustTextPosition(byCharacterOffset offset: Int) {
        guard offset != 0 else { return }
        operations.append(.moveCursor(offset))
        // 按字符在「光标前 / 光标后」之间搬运文本，模拟宿主光标移动
        if offset < 0 {
            for _ in 0..<(-offset) {
                guard let last = hostText.last else { break }
                hostText.removeLast()
                afterText = String(last) + afterText
            }
        } else {
            for _ in 0..<offset {
                guard let first = afterText.first else { break }
                afterText.removeFirst()
                hostText.append(first)
            }
        }
    }

    var inserted: [String] {
        operations.compactMap {
            if case .insert(let s) = $0 { return s }
            return nil
        }
    }
}
