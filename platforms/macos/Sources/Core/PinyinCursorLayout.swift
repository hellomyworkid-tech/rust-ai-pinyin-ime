import Foundation

/// 将引擎返回的 `cursorBytePos`（原始拼音输入串上的字节偏移）精确映射到：
/// 1) 候选窗顶部每个音节芯片内的字符级光标位置（如 `xia'n|u'tong` 中的 `prefix="n", suffix="u"`）；
/// 2) 宿主输入框内联 markedText（带 `'` 分隔符）的 UTF-16 `selectionRange.location`。
enum PinyinCursorLayout {
    struct SyllableRenderPiece: Equatable {
        let index: Int
        let codeKey: String
        let isActiveSyllable: Bool
        /// 若光标落在本音节内，为 `0...codeKey.count` 之间的字符偏移（0 表示音节前，1 表示第 1 个字母后）；否则为 nil
        let caretCharOffset: Int?

        var prefixBeforeCaret: String {
            guard let offset = caretCharOffset else { return codeKey }
            let clamped = min(max(offset, 0), codeKey.count)
            return String(codeKey.prefix(clamped))
        }

        var suffixAfterCaret: String {
            guard let offset = caretCharOffset else { return "" }
            let clamped = min(max(offset, 0), codeKey.count)
            return String(codeKey.dropFirst(clamped))
        }
    }

    static func buildSyllablePieces(for view: MacIMEView) -> [SyllableRenderPiece] {
        let spans = view.syllableSpans
        guard !spans.isEmpty else { return [] }

        let totalEnd = spans.last?.end ?? 0
        let pos = view.cursorBytePos
        let showCaret = pos < totalEnd || view.activeSyllableIndex != nil

        // 先定位光标归属的音节下标与字符偏移
        var caretSpanIndex: Int?
        var caretOffset: Int?

        if showCaret {
            for (idx, span) in spans.enumerated() {
                if pos >= span.start && pos < span.end {
                    caretSpanIndex = idx
                    caretOffset = min(max(pos - span.start, 0), span.codeKey.count)
                    break
                }
                if idx > 0 && pos >= spans[idx - 1].end && pos < span.start {
                    // 光标恰好落在手动分词符 `'` 位置：显示在后一个音节最前端
                    caretSpanIndex = idx
                    caretOffset = 0
                    break
                }
            }
            if caretSpanIndex == nil {
                if pos <= spans[0].start {
                    caretSpanIndex = 0
                    caretOffset = 0
                } else {
                    caretSpanIndex = spans.count - 1
                    caretOffset = spans[spans.count - 1].codeKey.count
                }
            }
        }

        return spans.enumerated().map { idx, span in
            let isActive = (view.activeSyllableIndex == idx) || (caretSpanIndex == idx)
            let offset = (caretSpanIndex == idx) ? caretOffset : nil
            return SyllableRenderPiece(
                index: idx,
                codeKey: span.codeKey,
                isActiveSyllable: isActive,
                caretCharOffset: offset
            )
        }
    }

    /// 计算 `client.setMarkedText` 的内联文本与对应 UTF-16 光标位置，使宿主输入框内的系统光标与悬浮窗完全同步。
    static func inlineMarkedTextAndCaretUTF16(for view: MacIMEView) -> (text: String, caretUTF16: Int) {
        let spans = view.syllableSpans
        guard !spans.isEmpty else {
            let text = view.preeditText.isEmpty ? view.composedFullSentence : view.preeditText
            return (text, (text as NSString).length)
        }

        let pieces = buildSyllablePieces(for: view)
        let fullText = pieces.map(\.codeKey).joined(separator: "'")
        let fullUTF16 = (fullText as NSString).length

        var offsetUTF16 = 0
        for (idx, piece) in pieces.enumerated() {
            if idx > 0 {
                offsetUTF16 += 1 // "'"
            }
            if piece.caretCharOffset != nil {
                offsetUTF16 += (piece.prefixBeforeCaret as NSString).length
                return (fullText, min(offsetUTF16, fullUTF16))
            }
            offsetUTF16 += (piece.codeKey as NSString).length
        }
        return (fullText, fullUTF16)
    }
}
