import XCTest

/// 双拼：设置怎么存、方案列表从哪来，真引擎里打字，以及光标在拼音里的位置
final class ShuangpinTests: XCTestCase {
    private static let repoRoot = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()

    private func makeEngine(scheme: String) throws -> MacRustEngine {
        let candidates = ["data/compiled/merged_lexicon.bin", "platforms/macos/Resources/fallback_lexicon.bin"]
        let lexicon = candidates.map { Self.repoRoot.appendingPathComponent($0) }
            .first { FileManager.default.fileExists(atPath: $0.path) }
        let engine = try MacRustEngine(lexiconURL: XCTUnwrap(lexicon), userDictionaryURL: nil)
        engine.apply(settings: settings(scheme: scheme), scene: .general)
        return engine
    }

    private func settings(scheme: String) -> MacSettings {
        var settings = MacSettings()
        settings.input.pinyinScheme = scheme
        return settings
    }

    @discardableResult
    private func type(_ keys: String, into engine: MacRustEngine) -> MacIMEView {
        var view = MacIMEView.idle
        for key in keys {
            guard case .update(let next) = engine.handle(.character(key)) else {
                XCTFail("敲 \(key) 应当得到 update")
                return view
            }
            view = next
        }
        return view
    }

    func testDefaultsToFullPinyinAndRoundTrips() throws {
        XCTAssertEqual(MacSettings().input.pinyinScheme, "")
        XCTAssertEqual(MacRustEngine.shuangpinSchemes.first, .init(id: "xiaohe", name: "小鹤双拼"))

        let url = FileManager.default.temporaryDirectory.appendingPathComponent("shuangpin-\(UUID().uuidString)/settings.json")
        defer { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }
        let custom = settings(scheme: "xiaohe")
        try custom.save(to: url)
        XCTAssertEqual(MacSettings.load(from: url), custom)
    }

    func testTypingShowsFullPinyinAndTheCaretMovesByKeys() throws {
        let engine = try makeEngine(scheme: "xiaohe")
        let typed = type("womfquvsgo", into: engine)
        XCTAssertEqual(typed.visibleCandidates.first?.text, "我们去中国")
        XCTAssertEqual(typed.syllableSpans.map(\.codeKey), ["wo", "men", "qu", "zhong", "guo"])
        let marked = PinyinCursorLayout.inlineMarkedTextAndCaretUTF16(for: typed)
        XCTAssertEqual(marked.text, "wo'men'qu'zhong'guo")
        XCTAssertEqual(marked.caretUTF16, marked.text.utf16.count)

        // 往左两个音节到「zhong」前面，再按键往右一格：在 zh 和 ong 中间，不会停在 z 和 h 之间
        _ = engine.handle(.cursorLeft)
        guard case .update(let atSyllable) = engine.handle(.cursorLeft) else { return XCTFail("左移应当得到 update") }
        XCTAssertEqual(PinyinCursorLayout.buildSyllablePieces(for: atSyllable)[3].caretCharOffset, 0)
        guard case .update(let inside) = engine.handle(.cursorRightChar) else { return XCTFail("右移应当得到 update") }
        let piece = PinyinCursorLayout.buildSyllablePieces(for: inside)[3]
        XCTAssertEqual([piece.prefixBeforeCaret, piece.suffixAfterCaret], ["zh", "ong"])

        // 退格删一个键（zh），剩下的韵母键自己成了一个声母
        guard case .update(let deleted) = engine.handle(.backspace) else { return XCTFail("退格应当得到 update") }
        XCTAssertEqual(deleted.syllableSpans.map(\.codeKey), ["wo", "men", "qu", "s", "guo"])
    }

    /// 换方案时正在打的字作废；不认识的方案是全拼
    func testSwitchingSchemes() throws {
        let engine = try makeEngine(scheme: "xiaohe")
        XCTAssertEqual(type("nihc", into: engine).visibleCandidates.first?.text, "你好")
        engine.apply(settings: settings(scheme: ""), scene: .general)
        XCTAssertFalse(engine.isComposing)
        XCTAssertEqual(type("nihao", into: engine).visibleCandidates.first?.text, "你好")
        engine.reset()
        engine.apply(settings: settings(scheme: "unknown"), scene: .general)
        XCTAssertEqual(type("nihao", into: engine).visibleCandidates.first?.text, "你好")
    }

    /// 小鹤没有用符号键当韵母，标点照常放行
    func testPunctuationIsNotTakenAsAFinal() throws {
        let engine = try makeEngine(scheme: "xiaohe")
        type("nih", into: engine)
        guard case .passThrough = engine.handle(.character(";")) else { return XCTFail("; 应当放行") }
        XCTAssertEqual(engine.currentView().syllableSpans.map(\.codeKey), ["ni", "h"])
    }
}
