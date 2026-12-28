import XCTest

/// 成对符号补全与选区包裹，对齐 Rust `paired_punctuation.rs` 与水杉规则
final class PairedPunctuationTests: XCTestCase {
    private var engine: RecordingEngine!
    private var output: RecordingTextOutput!
    private var controller: InputController!

    override func setUp() {
        super.setUp()
        engine = RecordingEngine()
        output = RecordingTextOutput()
        // 真机 textDocumentProxy 支持移动光标；打开它才会启用成对符号
        output.caretMovementSupported = true
        let engine = self.engine!
        controller = InputController(makeEngine: { engine })
        controller.output = output
    }

    private func applySettings(_ mutate: (inout IMESettings) -> Void) {
        var settings = IMESettings()
        mutate(&settings)
        controller.apply(settings)
    }

    // MARK: - 纯规则

    func testPairedClosingAndStepOverKeyTables() {
        for (open, close) in [
            ("“", "”"), ("‘", "’"), ("「", "」"), ("『", "』"),
            ("（", "）"), ("【", "】"), ("〖", "〗"), ("《", "》"),
            ("〈", "〉"), ("｛", "｝"), ("［", "］"), ("〔", "〕"),
        ] {
            XCTAssertEqual(PairedPunctuation.pairedClosing(open.first!), close.first!)
            XCTAssertNotNil(PairedPunctuation.closingStepOverKey(close.first!))
        }
        for plain in ["。", "，", "、", "”", "a", "1"] {
            XCTAssertNil(PairedPunctuation.pairedClosing(plain.first!))
        }
    }

    func testEveryQuotePressReopensFreshPair() {
        XCTAssertEqual(PairedPunctuation.reopenPairedQuote(key: "\"", mark: "”"), "“")
        XCTAssertEqual(PairedPunctuation.reopenPairedQuote(key: "\"", mark: "』"), "『")
        XCTAssertEqual(PairedPunctuation.reopenPairedQuote(key: "'", mark: "’"), "‘")
        XCTAssertEqual(PairedPunctuation.reopenPairedQuote(key: "'", mark: "」"), "「")
        XCTAssertEqual(PairedPunctuation.reopenPairedQuote(key: "(", mark: "）"), "）")
    }

    func testStackDepthIsCapped() {
        let stack = PairedPunctuation.Stack()
        for _ in 0..<(PairedPunctuation.maxDepth + 5) {
            stack.push("）", editor: 1)
        }
        var stepOvers = 0
        for _ in 0..<(PairedPunctuation.maxDepth + 5) {
            let action = PairedPunctuation.resolve(
                key: ")", resolved: "）", selectedText: "", after: nil,
                editor: 1, enabled: true, stack: stack)
            if action == .stepOver { stepOvers += 1 }
        }
        XCTAssertEqual(stepOvers, PairedPunctuation.maxDepth)
    }

    // MARK: - 输入控制器集成

    func testOpeningBracketAutoPairsAndCentersCaret() {
        controller.typeSymbol("(")
        XCTAssertEqual(output.inserted, ["（）"])
        XCTAssertEqual(output.operations, [.insert("（）"), .moveCursor(-1)])
        XCTAssertEqual(output.hostText, "（")
        XCTAssertEqual(output.afterText, "）")
    }

    func testClosingKeyStepsOverAutoInsertedHalf() {
        controller.typeSymbol("(")
        output.operations.removeAll()
        controller.typeSymbol(")")
        XCTAssertEqual(output.inserted, [], "按闭合键只跨过、不重复插入")
        XCTAssertEqual(output.operations, [.moveCursor(1)])
        XCTAssertEqual(output.hostText, "（）")
        // 再按一次闭合键：栈已空，正常输出
        controller.typeSymbol(")")
        XCTAssertEqual(output.inserted, ["）"])
    }

    func testOpeningQuoteAutoPairsAndEveryPressStartsNewPair() {
        controller.typeSymbol("\"")
        XCTAssertEqual(output.operations, [.insert("“”"), .moveCursor(-1)])
        // 引号共用物理键：在 “|” 之间再按一次引号，开新的一对，而不是跨过
        output.operations.removeAll()
        controller.typeSymbol("\"")
        XCTAssertEqual(output.operations, [.insert("“”"), .moveCursor(-1)])
    }

    func testSelectionWrapsInOneShot() {
        output.hostText = "说"
        output.selectedTextOverride = "你好"
        controller.typeSymbol("\"")
        XCTAssertEqual(output.inserted, ["“你好”"])
        XCTAssertEqual(output.operations, [.insert("“你好”")], "包裹选区不应再移动光标")
        XCTAssertEqual(output.selectedTextOverride, nil)
    }

    func testSelectionTakesPrecedenceOverStepOver() {
        controller.typeSymbol("(")
        output.operations.removeAll()
        output.selectedTextOverride = "内容"
        // 光标右侧虽是自动补出的右半，但有选区时按开键应包裹选区而非跨过
        controller.typeSymbol("(")
        XCTAssertEqual(output.inserted, ["（内容）"])
        XCTAssertEqual(output.operations, [.insert("（内容）")])
    }

    func testEnglishModeIsNotPaired() {
        controller.toggleLanguage()
        XCTAssertFalse(controller.isChineseMode)
        controller.typeSymbol("(")
        XCTAssertEqual(output.inserted, ["("])
        XCTAssertEqual(output.operations, [.insert("(")])
    }

    func testDisabledSettingLeavesPunctuationUntouched() {
        applySettings { $0.pairedSymbols = false }
        controller.typeSymbol("\"")
        XCTAssertEqual(output.inserted, ["“"])
        XCTAssertEqual(output.operations, [.insert("“")])
    }

    func testMultiCharPunctuationIsNeverPaired() {
        controller.typeSymbol("^")
        XCTAssertEqual(output.inserted, ["……"])
        XCTAssertEqual(output.operations, [.insert("……")])
    }

    func testHostDeletedClosingHalfDeclinesStepOver() {
        controller.typeSymbol("(")
        output.afterText = ""
        output.operations.removeAll()
        controller.typeSymbol(")")
        XCTAssertEqual(output.inserted, ["）"])
    }
}
