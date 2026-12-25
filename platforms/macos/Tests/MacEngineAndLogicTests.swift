import AppKit
import Compression
import XCTest

final class MacEngineAndLogicTests: XCTestCase {
    private static var repoRoot: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // macos
            .deletingLastPathComponent() // platforms
            .deletingLastPathComponent() // repo root
    }

    private static var fullLexiconURL: URL {
        repoRoot.appendingPathComponent("data/compiled/merged_lexicon.bin")
    }

    private static var fallbackLexiconURL: URL {
        repoRoot.appendingPathComponent("platforms/macos/Resources/fallback_lexicon.bin")
    }

    private func typeLetters(_ letters: String, into engine: MacRustEngine) -> MacIMEView {
        var view = MacIMEView.idle
        for ch in letters {
            guard case .update(let v) = engine.handle(.character(ch)) else {
                XCTFail("Typing \(ch) should return .update")
                return view
            }
            view = v
        }
        return view
    }

    func testMacRustEngineDesktopWorkflowAndParadigmCompletion() throws {
        let lexURL = FileManager.default.fileExists(atPath: Self.fullLexiconURL.path)
            ? Self.fullLexiconURL
            : Self.fallbackLexiconURL
        try XCTSkipUnless(FileManager.default.fileExists(atPath: lexURL.path), "Lexicon not built")

        XCTAssertTrue(MacRustEngine.supportsLocalLLM, "macOS build should include in-process llama.cpp")

        let engine = try MacRustEngine(lexiconURL: lexURL, userDictionaryURL: nil)
        var settings = MacSettings()
        settings.appearance.pageSize = 6
        engine.apply(settings: settings, scene: .general)

        if lexURL == Self.fullLexiconURL {
            // 1) zhedan 首选「这单」，下移选中「这单生意 [联想补全]」并用桌面空格提交，且不污染 zhedan 首选
            let v0 = typeLetters("zhedan", into: engine)
            XCTAssertEqual(v0.visibleCandidates.first?.text, "这单")
            XCTAssertEqual(v0.selectedCandidateIndex, 0)
            XCTAssertFalse(v0.fullSentenceSelected)

            guard case .update(let vDown) = engine.handle(.down) else {
                return XCTFail("Down arrow should return update")
            }
            XCTAssertEqual(vDown.selectedCandidateIndex, 1)
            XCTAssertEqual(vDown.visibleCandidates[1].text, "这单生意")
            XCTAssertTrue(vDown.visibleCandidates[1].isCompletion)

            guard case .commit(let committed, _, _) = engine.handle(.spaceSelected) else {
                return XCTFail("SpaceSelected should commit 这单生意")
            }
            XCTAssertEqual(committed, "这单生意")
            XCTAssertGreaterThanOrEqual(engine.userDictCount, 1)

            // 再次打 zhedan 首选依然是「这单」
            engine.setContext("")
            let vAgain = typeLetters("zhedan", into: engine)
            XCTAssertEqual(vAgain.visibleCandidates.first?.text, "这单")
            engine.reset()
        }

        // 2) 上键进入整句行、下键返回、数字键 1 选词
        _ = typeLetters("nihao", into: engine)
        guard case .update(let vUp) = engine.handle(.up) else { return XCTFail() }
        XCTAssertTrue(vUp.fullSentenceSelected)
        guard case .update(let vBack) = engine.handle(.down) else { return XCTFail() }
        XCTAssertFalse(vBack.fullSentenceSelected)
        guard case .commit(let nihao, _, _) = engine.handle(.digit(1)) else { return XCTFail() }
        XCTAssertEqual(nihao, "你好")

        // 3) 翻页后桌面 AI 刷新不打断当前页
        _ = typeLetters("shi", into: engine)
        guard case .update(let p1) = engine.handle(.pageDown) else { return XCTFail() }
        XCTAssertEqual(p1.pageIndex, 1)
        let refreshed = engine.refreshAfterAIDesktop()
        XCTAssertEqual(refreshed.pageIndex, 1)
        engine.reset()

        // 4) 幂等英文模式切换与输入中途切英文上屏原样字母
        XCTAssertFalse(engine.isEnglish)
        _ = typeLetters("swift", into: engine)
        guard case .commit(let raw, _, _) = engine.setEnglish(true) else { return XCTFail() }
        XCTAssertEqual(raw, "swift")
        XCTAssertTrue(engine.isEnglish)
        _ = engine.setEnglish(false)
        XCTAssertFalse(engine.isEnglish)
    }

    func testShiftTapDetector() {
        var det = ShiftTapDetector(maxTapDuration: 0.45)

        // 干净单击左 Shift
        XCTAssertFalse(det.handleFlagsChanged(modifierFlags: [.shift], keyCode: 56, timestamp: 10.0))
        XCTAssertTrue(det.handleFlagsChanged(modifierFlags: [], keyCode: 56, timestamp: 10.12))

        // Shift + 普通按键（例如输入大写字母 A）不得误触发
        XCTAssertFalse(det.handleFlagsChanged(modifierFlags: [.shift], keyCode: 56, timestamp: 20.0))
        det.noteKeyDown()
        XCTAssertFalse(det.handleFlagsChanged(modifierFlags: [], keyCode: 56, timestamp: 20.1))

        // 长按超过 0.45s 不触发
        XCTAssertFalse(det.handleFlagsChanged(modifierFlags: [.shift], keyCode: 60, timestamp: 30.0))
        XCTAssertFalse(det.handleFlagsChanged(modifierFlags: [], keyCode: 60, timestamp: 30.8))

        // Shift + Command 不触发
        XCTAssertFalse(det.handleFlagsChanged(modifierFlags: [.shift], keyCode: 56, timestamp: 40.0))
        XCTAssertFalse(det.handleFlagsChanged(modifierFlags: [.shift, .command], keyCode: 55, timestamp: 40.05))
        XCTAssertFalse(det.handleFlagsChanged(modifierFlags: [], keyCode: 56, timestamp: 40.1))
    }

    func testSceneDetectorAndAutoEnglish() {
        XCTAssertEqual(SceneDetector.scene(for: "com.apple.dt.Xcode"), .codeEditor)
        XCTAssertEqual(SceneDetector.scene(for: "com.microsoft.VSCode"), .codeEditor)
        XCTAssertEqual(SceneDetector.scene(for: "com.jetbrains.rustrover"), .codeEditor)
        XCTAssertEqual(SceneDetector.scene(for: "com.tencent.xinWeChat"), .chat)
        XCTAssertEqual(SceneDetector.scene(for: "md.obsidian"), .document)
        XCTAssertEqual(SceneDetector.scene(for: "com.apple.Safari"), .general)

        let defaults = MacSettings.InputBehavior.defaultAutoEnglishBundleIDs
        XCTAssertTrue(SceneDetector.shouldAutoEnglish(bundleIdentifier: "com.apple.Terminal", configuredIDs: defaults))
        XCTAssertTrue(SceneDetector.shouldAutoEnglish(bundleIdentifier: "com.apple.Spotlight", configuredIDs: defaults))
        XCTAssertFalse(SceneDetector.shouldAutoEnglish(bundleIdentifier: "com.tencent.xinWeChat", configuredIDs: defaults))
    }

    func testSettingsPersistenceAndPermissions() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("aipinyin-mac-test-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let url = dir.appendingPathComponent("settings.json")

        var s = MacSettings()
        s.aiMode = .remote
        s.appearance.orientation = .vertical
        s.appearance.pageSize = 8
        s.downloadSource = .mirror
        s.remoteAI.provider = .deepseek
        s.remoteAI.activeProfile = MacSettings.RemoteProviderProfile(
            baseURL: "https://api.deepseek.com/v1",
            apiKey: "sk-test-secret",
            model: "deepseek-chat"
        )
        try s.save(to: url)

        let loaded = MacSettings.load(from: url)
        XCTAssertEqual(loaded, s)

        let attrs = try FileManager.default.attributesOfItem(atPath: url.path)
        let perms = (attrs[.posixPermissions] as? NSNumber)?.intValue
        XCTAssertEqual(perms, 0o600, "Settings with API keys must be 0600")
    }

    func testDownloadSourceSettingAndMirrorCoverage() throws {
        XCTAssertEqual(MacSettings().downloadSource, .original)
        func decode(_ json: String) throws -> MacSettings { try JSONDecoder().decode(MacSettings.self, from: Data(json.utf8)) }
        XCTAssertEqual(try decode("{}").downloadSource, .original, "旧版本的设置里没有这一项")
        let unknown = try decode(#"{"downloadSource":"以后才有的源","aiMode":"remote"}"#)
        XCTAssertEqual(unknown.downloadSource, .original)
        XCTAssertEqual(unknown.aiMode, .remote, "别的设置不受影响")

        // 目录里每个要下载的文件都得有镜像，换文件时忘了配就会在这里发现
        let originals = MacModelCatalog.all.map(\.downloadURL)
            + [MacLexiconCatalog.current.downloadURL, MacLexiconCatalog.currentTrigramLM.downloadURL]
        for original in originals {
            let mirrors = DownloadMirror.urls(for: original)
            XCTAssertFalse(mirrors.isEmpty, "没有镜像：\(original)")
            for mirror in mirrors {
                XCTAssertEqual(mirror.scheme, "https")
                XCTAssertEqual(mirror.lastPathComponent, original.lastPathComponent)
            }
        }
    }

    @MainActor
    func testDownloaderFollowsTheDownloadSource() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("aipinyin-mac-source-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let paths = AppPaths(rootDirectory: dir)
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [OfflineServer.self]
        OfflineServer.body = nil
        OfflineServer.requested = []
        let chooser = HeldMirrorChooser()
        let downloader = AssetDownloader(paths: paths, source: .mirror, configuration: configuration, chooseMirror: chooser.choose)
        let model = MacModelCatalog.all[0]
        let mirror = DownloadMirror.urls(for: model.downloadURL)[0]

        func wait(_ what: String, _ condition: () -> Bool) async {
            let deadline = Date().addingTimeInterval(5)
            while !condition() {
                guard Date() < deadline else { return XCTFail("没有等到：\(what)") }
                try? await Task.sleep(nanoseconds: 5_000_000)
            }
        }

        // 挑镜像时取消：退回「没下载」，之后才挑好的地址不算数
        downloader.startModelDownload(model)
        XCTAssertEqual(downloader.modelStates[model.id], .downloading(received: 0, total: model.bytes))
        await wait("挑镜像") { chooser.asked.count == 1 }
        XCTAssertEqual(chooser.asked[0], DownloadMirror.urls(for: model.downloadURL))
        downloader.cancelModelDownload(model)
        XCTAssertEqual(downloader.modelStates[model.id], .notDownloaded)
        chooser.answerAll(.success(mirror))
        try await Task.sleep(nanoseconds: 50_000_000)
        XCTAssertEqual(downloader.modelStates[model.id], .notDownloaded)
        XCTAssertEqual(OfflineServer.requested, [])

        // 一个镜像都用不了：说明原因，可以重试
        downloader.startModelDownload(model)
        await wait("第二次挑镜像") { chooser.asked.count == 2 }
        chooser.answerAll(.failure(.noMirror))
        await wait("报告失败") {
            downloader.modelStates[model.id] == .failed("下载失败：\(DownloadMirror.Unavailable.noMirror.message)")
        }

        // 挑好了：从镜像站下。镜像给的文件不对就丢掉，不会装上
        OfflineServer.body = Data("不是模型".utf8)
        downloader.startModelDownload(model)
        await wait("第三次挑镜像") { chooser.asked.count == 3 }
        chooser.answerAll(.success(mirror))
        await wait("发现文件不对") { downloader.modelStates[model.id] == .failed("模型文件大小不符，请重试") }
        XCTAssertEqual(OfflineServer.requested, [mirror])
        XCTAssertFalse(FileManager.default.fileExists(atPath: model.localURL(in: paths.modelsDirectory).path))

        // 正在下的时候换回原站：改从原站重新下，没下好的词库和语言模型也自动再试
        OfflineServer.body = nil
        downloader.startModelDownload(model)
        await wait("第四次挑镜像") { chooser.asked.count == 4 }
        chooser.answerAll(.success(mirror))
        await wait("从镜像站下") { OfflineServer.requested.count == 2 }
        downloader.source = .original
        let originals = [model.downloadURL, MacLexiconCatalog.current.downloadURL, MacLexiconCatalog.currentTrigramLM.downloadURL]
        await wait("从原站下") { OfflineServer.requested.count == 5 }
        XCTAssertEqual(Set(OfflineServer.requested.suffix(3)), Set(originals))
        XCTAssertEqual(chooser.asked.count, 4, "原站不用挑镜像")

        // 正在下的时候取消：退回「没下载」，能再点下载
        downloader.cancelModelDownload(model)
        downloader.cancelLexiconDownload()
        downloader.cancelTrigramLMDownload()
        XCTAssertEqual(downloader.modelStates[model.id], .notDownloaded)
        XCTAssertEqual(downloader.lexiconState, .notDownloaded)
        XCTAssertEqual(downloader.trigramState, .notDownloaded)
    }

    func testChoicePromptParsingAndRemoteExtractors() throws {
        let opts = ["实验", "誓言", "食盐"]
        XCTAssertEqual(MacChoicePrompt.matchCandidate(from: "誓言", options: opts), "誓言")
        XCTAssertEqual(MacChoicePrompt.matchCandidate(from: "「誓言」。", options: opts), "誓言")
        XCTAssertEqual(MacChoicePrompt.matchCandidate(from: "2", options: opts), "誓言")
        XCTAssertEqual(MacChoicePrompt.matchCandidate(from: "2. 誓言\n解释：符合上文", options: opts), "誓言")
        XCTAssertNil(MacChoicePrompt.matchCandidate(from: "无关词", options: opts))

        let openaiJSON = Data(#"{"choices":[{"message":{"content":"誓言"}}]}"#.utf8)
        XCTAssertEqual(try RemoteChoiceModel.extractText(provider: .openai, from: openaiJSON), "誓言")

        let claudeJSON = Data(#"{"content":[{"type":"text","text":"誓言"}]}"#.utf8)
        XCTAssertEqual(try RemoteChoiceModel.extractText(provider: .anthropic, from: claudeJSON), "誓言")

        let geminiJSON = Data(#"{"candidates":[{"content":{"parts":[{"text":"誓言"}]}}]}"#.utf8)
        XCTAssertEqual(try RemoteChoiceModel.extractText(provider: .gemini, from: geminiJSON), "誓言")
    }

    func testSmartPunctuationSharedOnMacOS() {
        XCTAssertEqual(PunctuationMap.output(for: ",", chineseMode: true, contextBefore: "你好"), "，")
        XCTAssertEqual(PunctuationMap.output(for: ":", chineseMode: true, contextBefore: "http"), ":")
        XCTAssertEqual(PunctuationMap.output(for: ":", chineseMode: true, contextBefore: "12"), ":")
        XCTAssertEqual(PunctuationMap.output(for: ".", chineseMode: true, contextBefore: "3"), ".")
        XCTAssertEqual(PunctuationMap.output(for: ".", chineseMode: true, contextBefore: "你好"), "。")
    }

    func testLexiconCatalogAndFileDigestXZRoundTrip() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("aipinyin-xz-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        XCTAssertEqual(MacLexiconCatalog.versionParts(ofFile: "merged_lexicon-2026.12.05.bin"), [2026, 12, 5])
        XCTAssertNil(MacLexiconCatalog.versionParts(ofFile: "merged_lexicon-2026.12.05.bin.part"))

        // 构造一段样本数据 -> 用 Apple Compression LZMA 压缩 -> 再用 MacFileDigest.expandXZ 解压并核对 SHA-256
        let plain = Data(String(repeating: "这单生意真不错！AI Pinyin macOS 2026.\n", count: 500).utf8)
        let plainURL = dir.appendingPathComponent("plain.bin")
        let xzURL = dir.appendingPathComponent("plain.bin.xz")
        let outURL = dir.appendingPathComponent("out.bin")
        try plain.write(to: plainURL)

        var compressed = Data()
        let compFilter = try OutputFilter(.compress, using: .lzma) { chunk in
            if let chunk { compressed.append(chunk) }
        }
        try compFilter.write(plain)
        try compFilter.finalize()
        try compressed.write(to: xzURL)

        let expectedSHA = await MacFileDigest.sha256Hex(of: plainURL)
        let expanded = await MacFileDigest.expandXZ(from: xzURL, to: outURL)
        switch expanded {
        case .failure(let err):
            XCTFail("expandXZ failed: \(err.message)")
        case .success(let info):
            XCTAssertEqual(info.bytes, Int64(plain.count))
            XCTAssertEqual(info.sha256, expectedSHA)
            XCTAssertEqual(try Data(contentsOf: outURL), plain)
        }
    }

    func testIntraSyllableCursorMovementAndInlineCaretSync() throws {
        let lexURL = FileManager.default.fileExists(atPath: Self.fullLexiconURL.path)
            ? Self.fullLexiconURL
            : Self.fallbackLexiconURL
        try XCTSkipUnless(FileManager.default.fileExists(atPath: lexURL.path), "Lexicon not built")

        let engine = try MacRustEngine(lexiconURL: lexURL, userDictionaryURL: nil)
        var settings = MacSettings()
        settings.appearance.pageSize = 6
        engine.apply(settings: settings, scene: .general)

        // 输入 xianutong (xia'nu'tong)
        let vEnd = typeLetters("xianutong", into: engine)
        XCTAssertEqual(vEnd.syllableSpans.map(\.codeKey), ["xia", "nu", "tong"])
        let endMarked = PinyinCursorLayout.inlineMarkedTextAndCaretUTF16(for: vEnd)
        XCTAssertEqual(endMarked.text, "xia'nu'tong")
        XCTAssertEqual(endMarked.caretUTF16, 11)
        XCTAssertTrue(PinyinCursorLayout.buildSyllablePieces(for: vEnd).allSatisfy { $0.caretCharOffset == nil })

        // 按 ← 两次，落到 |nu (cursorBytePos = 3)
        _ = engine.handle(.cursorLeft)
        guard case .update(let vAtNuStart) = engine.handle(.cursorLeft) else { return XCTFail() }
        XCTAssertEqual(vAtNuStart.cursorBytePos, 3)
        let piecesAtStart = PinyinCursorLayout.buildSyllablePieces(for: vAtNuStart)
        XCTAssertEqual(piecesAtStart[1].caretCharOffset, 0)
        XCTAssertEqual(piecesAtStart[1].prefixBeforeCaret, "")
        XCTAssertEqual(piecesAtStart[1].suffixAfterCaret, "nu")
        XCTAssertEqual(PinyinCursorLayout.inlineMarkedTextAndCaretUTF16(for: vAtNuStart).caretUTF16, 4) // "xia'|nu'tong"

        // 按 → 一次：光标必须精确落在 n 和 u 中间 (cursorBytePos = 4 -> n|u)
        guard case .update(let vBetweenNU) = engine.handle(.cursorRightChar) else { return XCTFail() }
        XCTAssertEqual(vBetweenNU.cursorBytePos, 4)
        let piecesBetween = PinyinCursorLayout.buildSyllablePieces(for: vBetweenNU)
        XCTAssertEqual(piecesBetween[1].caretCharOffset, 1)
        XCTAssertEqual(piecesBetween[1].prefixBeforeCaret, "n")
        XCTAssertEqual(piecesBetween[1].suffixAfterCaret, "u")
        XCTAssertEqual(PinyinCursorLayout.inlineMarkedTextAndCaretUTF16(for: vBetweenNU).caretUTF16, 5) // "xia'n|u'tong"

        // 再按 → 一次：落到 |tong (cursorBytePos = 5)
        guard case .update(let vAtTong) = engine.handle(.cursorRightChar) else { return XCTFail() }
        XCTAssertEqual(vAtTong.cursorBytePos, 5)
        let piecesAtTong = PinyinCursorLayout.buildSyllablePieces(for: vAtTong)
        XCTAssertNil(piecesAtTong[1].caretCharOffset)
        XCTAssertEqual(piecesAtTong[2].caretCharOffset, 0)
        XCTAssertEqual(PinyinCursorLayout.inlineMarkedTextAndCaretUTF16(for: vAtTong).caretUTF16, 7) // "xia'nu'|tong"
    }

    @MainActor
    func testCandidatePanelGrowsSynchronouslyForAIHighlightWithoutTruncation() {
        let controller = CandidatePanelController()
        let appearance = MacSettings.Appearance()
        let anchor = NSRect(x: 300, y: 500, width: 2, height: 18)

        let makeCand: (String, Bool) -> MacIMECandidate = { text, boosted in
            MacIMECandidate(text: text, preedit: "", consumedLen: 6, tag: boosted ? "[AI 优选]" : "[词库]", aiBoosted: boosted, pronunciationHint: nil)
        }

        // 先渲染无星标短候选
        let shortView = MacIMEView(
            visible: true,
            preeditText: "gai'yin",
            pageIndex: 0,
            pageSize: 6,
            totalCandidates: 6,
            visibleCandidates: [
                makeCand("该隐", false),
                makeCand("改音", false),
                makeCand("该", false),
                makeCand("改", false),
                makeCand("盖", false),
                makeCand("概", false),
            ],
            selectedCandidateIndex: 0,
            fullSentenceSelected: false,
            composedFullSentence: "该隐",
            fullSentenceParts: [MacSentencePart(text: "该隐", isPinned: false)],
            syllableSpans: [
                MacSyllableSpan(start: 0, end: 3, text: "gai", codeKey: "gai"),
                MacSyllableSpan(start: 3, end: 6, text: "yin", codeKey: "yin"),
            ],
            cursorBytePos: 6,
            activeSyllableIndex: nil,
            editedByteRange: nil,
            aiSemanticHint: "",
            ghostTextPreview: nil
        )
        controller.update(view: shortView, appearance: appearance, downloadBanner: nil, caretRect: anchor)
        let widthWithoutSparkle = controller.currentPanelFrame.width

        // 模拟异步 AI 返回：第 1 项加上 ✦ 星标，窗口宽度必须立即同步增宽，不得保留旧宽度把候选缩成 "..."
        let sparkleView = MacIMEView(
            visible: true,
            preeditText: "gai'yin",
            pageIndex: 0,
            pageSize: 6,
            totalCandidates: 6,
            visibleCandidates: [
                makeCand("改音", true),
                makeCand("该隐", false),
                makeCand("该", false),
                makeCand("改", false),
                makeCand("盖", false),
                makeCand("概", false),
            ],
            selectedCandidateIndex: 0,
            fullSentenceSelected: false,
            composedFullSentence: "改音",
            fullSentenceParts: [MacSentencePart(text: "改音", isPinned: false)],
            syllableSpans: shortView.syllableSpans,
            cursorBytePos: 6,
            activeSyllableIndex: nil,
            editedByteRange: nil,
            aiSemanticHint: "",
            ghostTextPreview: nil
        )
        controller.update(view: sparkleView, appearance: appearance, downloadBanner: nil, caretRect: anchor)
        let widthWithSparkle = controller.currentPanelFrame.width
        XCTAssertGreaterThan(widthWithSparkle, widthWithoutSparkle, "加上 AI 星标后悬浮窗宽度应立即同步增宽")

        // 再切换到 5 字整句 + AI 星标，宽度必须再次同步扩张到完整容纳所有候选
        let longView = MacIMEView(
            visible: true,
            preeditText: "bu'tong'bu'xian'shi",
            pageIndex: 0,
            pageSize: 6,
            totalCandidates: 6,
            visibleCandidates: [
                makeCand("不同步显示", true),
                makeCand("不同步", false),
                makeCand("不同", false),
                makeCand("不通", false),
                makeCand("不痛", false),
                makeCand("不同不显示", false),
            ],
            selectedCandidateIndex: 0,
            fullSentenceSelected: false,
            composedFullSentence: "不同步显示",
            fullSentenceParts: [MacSentencePart(text: "不同步显示", isPinned: false)],
            syllableSpans: [
                MacSyllableSpan(start: 0, end: 2, text: "bu", codeKey: "bu"),
                MacSyllableSpan(start: 2, end: 6, text: "tong", codeKey: "tong"),
                MacSyllableSpan(start: 6, end: 8, text: "bu", codeKey: "bu"),
                MacSyllableSpan(start: 8, end: 12, text: "xian", codeKey: "xian"),
                MacSyllableSpan(start: 12, end: 15, text: "shi", codeKey: "shi"),
            ],
            cursorBytePos: 15,
            activeSyllableIndex: nil,
            editedByteRange: nil,
            aiSemanticHint: "",
            ghostTextPreview: nil
        )
        controller.update(view: longView, appearance: appearance, downloadBanner: nil, caretRect: anchor)
        let widthLong = controller.currentPanelFrame.width
        XCTAssertGreaterThan(widthLong, widthWithSparkle + 120, "长句整词候选窗宽度应完整展开，避免截断成 ...")
        XCTAssertGreaterThanOrEqual(widthLong, controller.currentHostingFittingSize.width - 1)
        controller.hide()
    }

    @MainActor
    func testMacAIControllerProbesAppleAvailabilityOffMainThreadAndCancelsStaleProbe() async throws {
        final class ProbeState: @unchecked Sendable {
            private let lock = NSLock()
            private var ranOnMainThread = false
            private var probeCount = 0
            private var nextResult: MacAppleChoiceModel.Availability = .unavailable("当前设备或地区暂不支持 Apple 智能")
            private var blockNextProbe: DispatchSemaphore?

            func set(nextResult: MacAppleChoiceModel.Availability, gate: DispatchSemaphore? = nil) {
                lock.lock()
                self.nextResult = nextResult
                self.blockNextProbe = gate
                lock.unlock()
            }

            func run() -> MacAppleChoiceModel.Availability {
                let onMain = Thread.isMainThread
                lock.lock()
                if onMain { ranOnMainThread = true }
                probeCount += 1
                let gate = blockNextProbe
                blockNextProbe = nil
                let result = nextResult
                lock.unlock()
                gate?.wait()
                return result
            }

            func snapshot() -> (ranOnMainThread: Bool, probeCount: Int) {
                lock.lock()
                defer { lock.unlock() }
                return (ranOnMainThread, probeCount)
            }
        }

        let lexURL = FileManager.default.fileExists(atPath: Self.fullLexiconURL.path)
            ? Self.fullLexiconURL
            : Self.fallbackLexiconURL
        try XCTSkipUnless(FileManager.default.fileExists(atPath: lexURL.path), "Lexicon not built")

        let engine = try MacRustEngine(lexiconURL: lexURL, userDictionaryURL: nil)
        let state = ProbeState()
        let controller = MacAIController(probeAppleAvailability: { state.run() })

        // 1) 切到 .apple：立即进入检测态（不阻塞主线程），后台返回不可用后退回规则引擎
        var appleSettings = MacSettings()
        appleSettings.aiMode = .apple
        controller.attach(engine: engine, settings: appleSettings)
        XCTAssertEqual(controller.statusText, "正在检测 Apple 智能…")

        for _ in 0..<50 where controller.statusText == "正在检测 Apple 智能…" {
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertEqual(controller.statusText, "Apple 智能不可用，已自动退回规则引擎")
        XCTAssertNil(engine.onChoiceRequest)

        // 2) 探测阻塞期间用户切回 .off：过期的可用结果不得覆盖 .off 状态
        let gate = DispatchSemaphore(value: 0)
        state.set(nextResult: .available, gate: gate)

        controller.apply(settings: appleSettings)
        XCTAssertEqual(controller.statusText, "正在检测 Apple 智能…")

        var offSettings = MacSettings()
        offSettings.aiMode = .off
        controller.apply(settings: offSettings)
        XCTAssertEqual(controller.statusText, "仅规则引擎（< 0.5 ms）")

        gate.signal()
        try await Task.sleep(for: .milliseconds(80))
        XCTAssertEqual(controller.statusText, "仅规则引擎（< 0.5 ms）")
        XCTAssertNil(engine.onChoiceRequest)

        // 3) 再次切到 .apple 且返回 .available：安装选词回调并进入就绪态
        controller.apply(settings: appleSettings)
        for _ in 0..<50 where controller.statusText == "正在检测 Apple 智能…" {
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertEqual(controller.statusText, "已就绪：Apple 端侧智能")
        XCTAssertEqual(controller.appleAvailability, .available)
        XCTAssertNotNil(engine.onChoiceRequest)

        let snap = state.snapshot()
        XCTAssertFalse(snap.ranOnMainThread, "Apple 智能可用性探测绝不能在主线程同步执行")
        XCTAssertGreaterThanOrEqual(snap.probeCount, 3)
    }

    func testWakeInputSourceGuardSuppressesWakeShiftAndRestoresAfterDisplaySleepOrLock() {
        let modeID = "com.zengji.inputmethod.AIPinyin.Pinyin"
        let abcID = "com.apple.keylayout.ABC"
        let t0 = Date(timeIntervalSince1970: 1_800_000_000)

        // 场景 1：仅显示器节能黑屏 → 敲 Shift 唤醒黑屏期间禁止误切英文；系统回退 ABC 时自动恢复 AI 拼音
        var guard1 = WakeInputSourceGuard(targetModeID: modeID, shiftToggleSuppressionWindow: 1.0)
        guard1.noteInitialInputSource(modeID)
        XCTAssertFalse(guard1.shouldSuppressShiftTap(now: t0))

        guard1.noteDisplayOrSystemSleep(currentSourceID: modeID, now: t0.addingTimeInterval(600))
        XCTAssertTrue(guard1.shouldSuppressShiftTap(now: t0.addingTimeInterval(605)), "黑屏期间单击 Shift 必须被抑制")

        let shouldSchedule1 = guard1.noteDisplayOrSystemWake(now: t0.addingTimeInterval(610))
        XCTAssertTrue(shouldSchedule1)
        XCTAssertTrue(guard1.shouldSuppressShiftTap(now: t0.addingTimeInterval(610.3)), "唤醒后 1s 内必须抑制唤醒键尾音")
        XCTAssertFalse(guard1.shouldSuppressShiftTap(now: t0.addingTimeInterval(611.2)), "超过 1s 后正常恢复单击 Shift 切中英")
        XCTAssertEqual(
            guard1.evaluateRestoreDecision(currentSourceID: abcID, isSecureInputEnabled: false, now: t0.addingTimeInterval(610.4)),
            .selectAIPinyin
        )
        guard1.noteRestoreSucceeded()
        XCTAssertEqual(
            guard1.evaluateRestoreDecision(currentSourceID: abcID, isSecureInputEnabled: false, now: t0.addingTimeInterval(611.2)),
            .none,
            "恢复完成后若用户手动切去 ABC 不应再抢回"
        )

        // 场景 2：锁屏瞬间系统提前 0.3s 切至 ABC，再发 screenIsLocked；唤醒停在密码框（SecureInput=true）时延迟，解锁后恢复 AI 拼音
        var guard2 = WakeInputSourceGuard(targetModeID: modeID, shiftToggleSuppressionWindow: 1.0, preLockSystemSwitchGraceWindow: 2.5)
        guard2.noteInitialInputSource(modeID)
        guard2.noteInputSourceChanged(currentSourceID: abcID, now: t0.addingTimeInterval(100.0))
        guard2.noteScreenLockedOrSessionResigned(currentSourceID: abcID, now: t0.addingTimeInterval(100.3))
        XCTAssertTrue(guard2.shouldRestoreAIPinyinOnWake, "锁屏前 0.3s 被系统切去 ABC 仍应记住唤醒后恢复 AI 拼音")
        XCTAssertFalse(guard2.noteDisplayOrSystemWake(now: t0.addingTimeInterval(200.0)), "屏幕尚在锁屏状态，暂不抢占输入法")
        XCTAssertEqual(
            guard2.evaluateRestoreDecision(currentSourceID: abcID, isSecureInputEnabled: true, now: t0.addingTimeInterval(200.3)),
            .deferRetry
        )
        XCTAssertTrue(guard2.noteScreenUnlockedOrSessionActive(now: t0.addingTimeInterval(205.0)))
        XCTAssertTrue(guard2.shouldSuppressShiftTap(now: t0.addingTimeInterval(205.4)), "刚输完密码解锁后 1s 内抑制残留 Shift")
        XCTAssertEqual(
            guard2.evaluateRestoreDecision(currentSourceID: abcID, isSecureInputEnabled: true, now: t0.addingTimeInterval(205.35)),
            .deferRetry,
            "安全输入未退出时绝不强制切回"
        )
        XCTAssertEqual(
            guard2.evaluateRestoreDecision(currentSourceID: abcID, isSecureInputEnabled: false, now: t0.addingTimeInterval(206.2)),
            .selectAIPinyin
        )
        guard2.noteRestoreSucceeded()

        // 场景 3：用户在息屏前 30 秒主动切到 ABC，唤醒后绝不强行抢回 AI 拼音
        var guard3 = WakeInputSourceGuard(targetModeID: modeID)
        guard3.noteInitialInputSource(modeID)
        guard3.noteInputSourceChanged(currentSourceID: abcID, now: t0.addingTimeInterval(10.0))
        guard3.noteDisplayOrSystemSleep(currentSourceID: abcID, now: t0.addingTimeInterval(40.0))
        XCTAssertFalse(guard3.shouldRestoreAIPinyinOnWake)
        XCTAssertFalse(guard3.noteDisplayOrSystemWake(now: t0.addingTimeInterval(100.0)))
        XCTAssertEqual(
            guard3.evaluateRestoreDecision(currentSourceID: abcID, isSecureInputEnabled: false, now: t0.addingTimeInterval(100.4)),
            .none
        )

        // 场景 4：唤醒后用户刚恢复又主动切回 ABC，立刻停止后续重试
        var guard4 = WakeInputSourceGuard(targetModeID: modeID)
        guard4.noteInitialInputSource(modeID)
        guard4.noteDisplayOrSystemSleep(currentSourceID: modeID, now: t0.addingTimeInterval(10.0))
        XCTAssertTrue(guard4.noteDisplayOrSystemWake(now: t0.addingTimeInterval(20.0)))
        guard4.noteInputSourceChanged(currentSourceID: modeID, now: t0.addingTimeInterval(20.2))
        guard4.noteInputSourceChanged(currentSourceID: abcID, now: t0.addingTimeInterval(20.8))
        XCTAssertFalse(guard4.shouldRestoreAIPinyinOnWake)
        XCTAssertEqual(
            guard4.evaluateRestoreDecision(currentSourceID: abcID, isSecureInputEnabled: false, now: t0.addingTimeInterval(21.2)),
            .none
        )

        // 场景 5（实机日志 12:49:43 / 21:31:15 精确复现）：解锁后 7ms 内 TSM 发出幽灵 activateServer→deactivateServer，
        // 此时真实 TIS 仍为 ABC；绝不能提前清零 shouldRestoreAIPinyinOnWake，+0.45s 复核必须切回 AI 拼音
        var guard5 = WakeInputSourceGuard(targetModeID: modeID)
        guard5.noteInitialInputSource(modeID)
        guard5.noteScreenLockedOrSessionResigned(currentSourceID: modeID, now: t0.addingTimeInterval(10.0))
        guard5.noteInputSourceChanged(currentSourceID: abcID, now: t0.addingTimeInterval(10.02))
        XCTAssertTrue(guard5.noteScreenUnlockedOrSessionActive(now: t0.addingTimeInterval(600.0)))
        guard5.noteAIPinyinActivated(currentSourceID: abcID, now: t0.addingTimeInterval(600.007))
        XCTAssertTrue(guard5.shouldRestoreAIPinyinOnWake, "幽灵 activateServer 绝不能取消唤醒恢复")
        // 即便幽灵激活瞬间 TIS 读到 modeID，也不应由 activateServer 提前确认，仍交由定时复核与真实 TIS 决定
        guard5.noteAIPinyinActivated(currentSourceID: modeID, now: t0.addingTimeInterval(600.015))
        XCTAssertTrue(guard5.shouldRestoreAIPinyinOnWake)
        XCTAssertEqual(
            guard5.evaluateRestoreDecision(currentSourceID: abcID, isSecureInputEnabled: false, now: t0.addingTimeInterval(600.45)),
            .selectAIPinyin
        )
        // 恢复触发后收到真实 TIS 切到 AI 拼音的通知即确认，后续用户若手动切去 ABC 则立即尊重
        guard5.noteInputSourceChanged(currentSourceID: modeID, now: t0.addingTimeInterval(600.47))
        XCTAssertFalse(guard5.shouldRestoreAIPinyinOnWake)
        guard5.noteInputSourceChanged(currentSourceID: abcID, now: t0.addingTimeInterval(601.0))
        XCTAssertFalse(guard5.wasAIPinyinSelected)

        // 场景 6：用户主动切去 ABC 后，后台若出现幽灵 activateServer（此时 TIS 为 ABC），不得误把 wasAIPinyinSelected 改回 true
        var guard6 = WakeInputSourceGuard(targetModeID: modeID)
        guard6.noteInitialInputSource(modeID)
        guard6.noteInputSourceChanged(currentSourceID: abcID, now: t0.addingTimeInterval(10.0))
        guard6.noteAIPinyinActivated(currentSourceID: abcID, now: t0.addingTimeInterval(20.0))
        XCTAssertFalse(guard6.wasAIPinyinSelected)
        guard6.noteDisplayOrSystemSleep(currentSourceID: abcID, now: t0.addingTimeInterval(30.0))
        XCTAssertFalse(guard6.shouldRestoreAIPinyinOnWake)

        // 场景 7：休眠前未收到 screenIsLocked，唤醒直接落入锁屏且用户 15s 后才解锁；
        // 锁屏期间即便重试轮次收尾，也不得清掉 shouldRestoreAIPinyinOnWake，解锁后仍能正常恢复 AI 拼音
        var guard7 = WakeInputSourceGuard(targetModeID: modeID)
        guard7.noteInitialInputSource(modeID)
        guard7.noteDisplayOrSystemSleep(currentSourceID: modeID, now: t0.addingTimeInterval(10.0))
        XCTAssertFalse(
            guard7.noteDisplayOrSystemWake(isSessionScreenLocked: true, now: t0.addingTimeInterval(500.0)),
            "CGSession 仍处于锁屏态时暂不调度恢复"
        )
        XCTAssertEqual(
            guard7.evaluateRestoreDecision(currentSourceID: abcID, isSecureInputEnabled: false, isSessionScreenLocked: true, now: t0.addingTimeInterval(505.0)),
            .deferRetry
        )
        guard7.finishRestoreCycle(isSessionScreenLocked: true)
        XCTAssertTrue(guard7.shouldRestoreAIPinyinOnWake, "锁屏期间收尾不得清零待恢复意图")
        XCTAssertTrue(guard7.noteScreenUnlockedOrSessionActive(now: t0.addingTimeInterval(515.0)))
        XCTAssertEqual(
            guard7.evaluateRestoreDecision(currentSourceID: abcID, isSecureInputEnabled: false, isSessionScreenLocked: false, now: t0.addingTimeInterval(515.45)),
            .selectAIPinyin
        )

        // 场景 8（2026-12-20 独立复审回放）：收到解锁通知后，450ms 首拍 CGSession 滞后报告一次锁屏，
        // 随后 1.2s / 2.5s / 4.5s 均报告已解锁且不再有第二次解锁通知 → 绝不能永久锁死 isScreenLocked，
        // 必须在 1.2s 立即恢复 AI 拼音，且 Shift 切英文在保护窗口结束后恢复正常。
        var guard8 = WakeInputSourceGuard(targetModeID: modeID, shiftToggleSuppressionWindow: 1.0)
        guard8.noteInitialInputSource(modeID)
        guard8.noteScreenLockedOrSessionResigned(currentSourceID: modeID, now: t0.addingTimeInterval(10.0))
        guard8.noteInputSourceChanged(currentSourceID: abcID, isSessionScreenLocked: true, now: t0.addingTimeInterval(10.05))
        XCTAssertTrue(guard8.noteScreenUnlockedOrSessionActive(now: t0.addingTimeInterval(100.0)))
        XCTAssertEqual(
            guard8.evaluateRestoreDecision(
                currentSourceID: abcID,
                isSecureInputEnabled: false,
                isSessionScreenLocked: true,
                now: t0.addingTimeInterval(100.45)
            ),
            .deferRetry,
            "450ms 读到锁屏滞后时当拍应延后"
        )
        XCTAssertFalse(guard8.isScreenLocked, "已收到解锁通知后，单次滞后读数不得永久锁死内部锁屏标记")
        XCTAssertEqual(
            guard8.evaluateRestoreDecision(
                currentSourceID: abcID,
                isSecureInputEnabled: false,
                isSessionScreenLocked: false,
                now: t0.addingTimeInterval(101.2)
            ),
            .selectAIPinyin,
            "1.2s 读到已解锁后必须立即恢复 AI 拼音，不能卡死在 deferRetry"
        )
        XCTAssertFalse(
            guard8.shouldSuppressShiftTap(now: t0.addingTimeInterval(101.2)),
            "超过 1s 保护窗口后单击 Shift 切英文必须恢复正常"
        )

        // 场景 9（早期手动切换其他输入法）：解锁后 230ms 用户主动切去其他中文/第三方输入法（非系统 ABC 键盘布局），
        // 绝不能在 450ms 被强行拉回 AI 拼音。
        let otherIME = "com.apple.inputmethod.SCIM.ITABC"
        var guard9 = WakeInputSourceGuard(targetModeID: modeID)
        guard9.noteInitialInputSource(modeID)
        guard9.noteScreenLockedOrSessionResigned(currentSourceID: modeID, now: t0.addingTimeInterval(10.0))
        XCTAssertTrue(guard9.noteScreenUnlockedOrSessionActive(now: t0.addingTimeInterval(100.0)))
        guard9.noteInputSourceChanged(currentSourceID: otherIME, isSessionScreenLocked: false, now: t0.addingTimeInterval(100.23))
        XCTAssertFalse(guard9.shouldRestoreAIPinyinOnWake, "解锁后主动切往其他非 ASCII 输入法应立即取消恢复")
        XCTAssertEqual(
            guard9.evaluateRestoreDecision(
                currentSourceID: otherIME,
                isSecureInputEnabled: false,
                isSessionScreenLocked: false,
                now: t0.addingTimeInterval(100.45)
            ),
            .none
        )
    }

    func testCandidatePanelBannerShowsUpdatePromptForOlderFullLexicon() {
        let olderURL = URL(fileURLWithPath: "/tmp/merged_lexicon-2026.12.05.bin")
        let latestURL = URL(fileURLWithPath: "/tmp/merged_lexicon-\(MacLexiconCatalog.current.version).bin")
        let olderSource = MacLexiconCatalog.LexiconSource.full(url: olderURL, version: "2026.12.05", isLatest: false)
        let latestSource = MacLexiconCatalog.LexiconSource.full(url: latestURL, version: MacLexiconCatalog.current.version, isLatest: true)

        XCTAssertEqual(
            MacLexiconCatalog.candidatePanelBanner(lexiconState: .downloading(received: 50, total: 100), lexiconSource: olderSource),
            "词库下载 50%"
        )
        XCTAssertEqual(
            MacLexiconCatalog.candidatePanelBanner(lexiconState: .verifying("正在校验词库…"), lexiconSource: olderSource),
            "正在校验词库…"
        )
        XCTAssertEqual(
            MacLexiconCatalog.candidatePanelBanner(lexiconState: .notDownloaded, lexiconSource: olderSource),
            "有新版词库可更新"
        )
        XCTAssertEqual(
            MacLexiconCatalog.candidatePanelBanner(lexiconState: .failed("网络超时"), lexiconSource: olderSource),
            "有新版词库可更新"
        )
        XCTAssertNil(
            MacLexiconCatalog.candidatePanelBanner(lexiconState: .downloaded, lexiconSource: latestSource)
        )
        XCTAssertEqual(
            MacLexiconCatalog.candidatePanelBanner(
                lexiconState: .downloaded,
                lexiconSource: latestSource,
                trigramState: .downloading(received: 25, total: 100)
            ),
            "语言模型下载 25%"
        )
    }

    func testTrigramLMCatalogDiscoveryAndScopedCleanup() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("mac-trigram-test-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let lexFile = dir.appendingPathComponent("merged_lexicon-2026.12.20.bin")
        let oldTri = dir.appendingPathComponent("trigram_lm-2026.12.01.bin")
        let curTri = dir.appendingPathComponent(MacLexiconCatalog.currentTrigramLM.fileName)
        let partTri = dir.appendingPathComponent("trigram_lm-2099.1.1.bin.part")
        try Data("lex".utf8).write(to: lexFile)
        try Data("old".utf8).write(to: oldTri)
        try Data("part".utf8).write(to: partTri)

        let beforeLatest = MacLexiconCatalog.installedTrigramLM(in: dir)
        XCTAssertEqual(beforeLatest?.version, "2026.12.01")
        XCTAssertEqual(beforeLatest?.isLatest, false)

        // 按期望字节数建最新版本号测试发布，验证版本匹配且清理只删旧三元模型、不误删完整词库
        let fakeLatest = MacLexiconRelease(
            version: MacLexiconCatalog.currentTrigramLM.version,
            downloadURL: MacLexiconCatalog.currentTrigramLM.downloadURL,
            bytes: 10,
            sha256: "0",
            installedBytes: 4,
            installedSHA256: "0",
            sources: "test",
            kind: .trigramLM
        )
        try Data("abcd".utf8).write(to: curTri)
        let afterLatest = MacLexiconCatalog.installedTrigramLM(in: dir, current: fakeLatest)
        XCTAssertEqual(afterLatest?.version, fakeLatest.version)
        XCTAssertEqual(afterLatest?.isLatest, true)

        MacLexiconCatalog.removeOtherVersions(in: dir, keeping: fakeLatest)
        XCTAssertTrue(FileManager.default.fileExists(atPath: lexFile.path), "清理旧三元模型绝不能删掉完整词库")
        XCTAssertTrue(FileManager.default.fileExists(atPath: curTri.path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: oldTri.path), "旧版三元模型应被清理")
    }
}

/// 假的挑镜像：记下问过哪些地址，等测试答复
private final class HeldMirrorChooser: @unchecked Sendable {
    private let lock = NSLock()
    private var questions: [[URL]] = []
    private var waiting: [CheckedContinuation<Result<URL, DownloadMirror.Unavailable>, Never>] = []

    var asked: [[URL]] { lock.withLock { questions } }

    @Sendable func choose(_ urls: [URL], _ bytes: Int64) async -> Result<URL, DownloadMirror.Unavailable> {
        await withCheckedContinuation { continuation in
            lock.withLock {
                questions.append(urls)
                waiting.append(continuation)
            }
        }
    }

    func answerAll(_ result: Result<URL, DownloadMirror.Unavailable>) {
        let ready = lock.withLock {
            defer { waiting = [] }
            return waiting
        }
        ready.forEach { $0.resume(returning: result) }
    }
}

/// 不联网的假服务器：记下请求的地址。body 是空的就一直不答复，下载停在途中
private final class OfflineServer: URLProtocol {
    private static let lock = NSLock()
    nonisolated(unsafe) private static var urls: [URL] = []
    nonisolated(unsafe) static var body: Data?

    static var requested: [URL] {
        get { lock.withLock { urls } }
        set { lock.withLock { urls = newValue } }
    }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}

    override func startLoading() {
        guard let url = request.url else { return }
        Self.lock.withLock { Self.urls.append(url) }
        guard let body = Self.body else { return }
        let response = HTTPURLResponse(url: url, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: nil)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: body)
        client?.urlProtocolDidFinishLoading(self)
    }
}
