import XCTest

/// 空闲时顶栏上的提示：词库没装好、词库或本地模型有新版
final class KeyboardNoticeTests: XCTestCase {
    private var root: URL!
    private var models: URL { root.appendingPathComponent("Models") }
    private var lexicons: URL { root.appendingPathComponent("Lexicon") }
    private var dismissedFile: URL { root.appendingPathComponent("AIPinyin/dismissed_updates.json") }

    private let lexicon = LexiconCatalog.current
    private let trigramLM = LexiconCatalog.currentTrigramLM
    private let model = LocalModel(
        id: "new", title: "", fileName: "new.gguf", downloadURL: URL(string: "https://example.com/new.gguf")!,
        bytes: 10, residentMiB: 10, note: "", earlierFiles: [.init(id: "old", fileName: "old.gguf", bytes: 20)])

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("notice-\(UUID().uuidString)")
        for directory in [models, lexicons] {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        }
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: root)
    }

    private enum Installed { case earlier, current }

    /// 装着这些文件时键盘该提示什么
    private func notice(lexicon installed: Installed = .current, trigramLM installedLM: Installed? = .current,
                        model: LocalModel? = nil) -> KeyboardNotice? {
        func url(_ release: LexiconRelease, _ installed: Installed) -> URL {
            lexicons.appendingPathComponent(installed == .current ? release.fileName : "\(release.kind.filePrefix)2026.1.1.bin")
        }
        return notice(source: .downloaded(url(lexicon, installed)), trigramLM: installedLM.map { url(trigramLM, $0) }, model: model)
    }

    private func notice(source: LexiconSource?, trigramLM: URL? = nil, model: LocalModel? = nil) -> KeyboardNotice? {
        KeyboardNotice.current(lexicon: source, trigramLM: trigramLM, model: model,
                               dismissed: KeyboardNotice.dismissed(at: dismissedFile),
                               lexiconDirectory: lexicons, modelsDirectory: models)
    }

    private func installModel(_ installed: Installed) throws {
        let (name, bytes) = installed == .current ? ("new.gguf", 10) : ("old.gguf", 20)
        try Data(count: bytes).write(to: models.appendingPathComponent(name))
    }

    func testNothingToSayWhenEverythingIsCurrent() throws {
        try installModel(.earlier)
        try installModel(.current)
        XCTAssertNil(notice(model: model))
        // 调试构建打在包里的词库没有版本，不提示
        XCTAssertNil(notice(source: .bundledFull(URL(fileURLWithPath: "/merged_lexicon.bin"))))
    }

    /// 没有完整词库时一直提示，关不掉，也排在模型更新前面
    func testMissingLexiconComesFirst() throws {
        try installModel(.earlier)
        let missing = try XCTUnwrap(notice(source: nil, model: model))
        XCTAssertEqual(missing, .noLexicon)
        XCTAssertEqual(missing.text, "还没有中文词库，打开 AI 拼音下载")
        let basic = try XCTUnwrap(notice(source: .fallback(URL(fileURLWithPath: "/fallback.bin")), model: model))
        XCTAssertEqual(basic, .basicLexicon)
        XCTAssertEqual(basic.text, "基础词库，打开 AI 拼音下载完整词库")
        for notice in [missing, basic] {
            XCTAssertFalse(notice.isDismissible)
            XCTAssertEqual(notice.destination.absoluteString, "aipinyin://home")
        }
    }

    /// 三元语言模型在 App 里和词库一起更新，对用户来说都是词库
    func testOlderLexiconOrLanguageModelIsALexiconUpdate() {
        XCTAssertEqual(notice(lexicon: .earlier), .update(lexicon: [lexicon], model: nil))
        XCTAssertEqual(notice(trigramLM: .earlier), .update(lexicon: [trigramLM], model: nil))
        XCTAssertEqual(notice(trigramLM: nil), .update(lexicon: [trigramLM], model: nil))
        XCTAssertEqual(notice(lexicon: .earlier, trigramLM: .earlier), .update(lexicon: [lexicon, trigramLM], model: nil))
        XCTAssertEqual(notice(lexicon: .earlier)?.text, "词库有新版，打开 AI 拼音更新")
        XCTAssertEqual(notice(lexicon: .earlier)?.destination.absoluteString, "aipinyin://home")
    }

    func testOnlyTheModelInUseCounts() throws {
        XCTAssertNil(notice(model: model), "选了但还没下载，不算有新版")
        try installModel(.earlier)
        XCTAssertNil(notice(), "没在用本地模型")
        let update = try XCTUnwrap(notice(model: model))
        XCTAssertEqual(update, .update(lexicon: [], model: model))
        XCTAssertEqual(update.text, "本地模型有新版，打开 AI 拼音更新")
        XCTAssertEqual(update.destination.absoluteString, "aipinyin://ai")
    }

    /// 两样都有时合成一条，点了先去首页（那里两样都看得到）
    func testLexiconAndModelShareOneNotice() throws {
        try installModel(.earlier)
        let both = try XCTUnwrap(notice(lexicon: .earlier, model: model))
        XCTAssertEqual(both, .update(lexicon: [lexicon], model: model))
        XCTAssertEqual(both.text, "词库和模型有新版，打开 AI 拼音更新")
        XCTAssertEqual(both.destination.absoluteString, "aipinyin://home")
    }

    /// 关掉的是「这个版本的提示」：同时有的都不再提示，以后别的更新照样提示
    func testDismissedVersionStaysQuiet() throws {
        try XCTUnwrap(notice(lexicon: .earlier)).dismiss(at: dismissedFile)
        XCTAssertNil(notice(lexicon: .earlier))
        try installModel(.earlier)
        let update = try XCTUnwrap(notice(lexicon: .earlier, model: model))
        XCTAssertEqual(update, .update(lexicon: [], model: model), "只剩模型的更新没关掉过")
        update.dismiss(at: dismissedFile)
        XCTAssertNil(notice(lexicon: .earlier, model: model))
        XCTAssertEqual(notice(lexicon: .earlier, trigramLM: .earlier, model: model), .update(lexicon: [trigramLM], model: nil))
        XCTAssertEqual(KeyboardNotice.dismissed(at: dismissedFile), [lexicon.id, model.id])
    }

    func testUnreadableDismissalsCountAsNone() throws {
        XCTAssertEqual(KeyboardNotice.dismissed(at: dismissedFile), [])
        XCTAssertEqual(KeyboardNotice.dismissed(at: nil), [])
        try FileManager.default.createDirectory(at: dismissedFile.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("坏了".utf8).write(to: dismissedFile)
        XCTAssertEqual(KeyboardNotice.dismissed(at: dismissedFile), [])
        XCTAssertNotNil(notice(lexicon: .earlier))
    }

    /// 用户已经在 App 里点了更新，就不用再提示；标记放了一天还在，多半是 App 被划掉、下载断了，又提示
    func testNoNoticeWhileTheAppIsDownloading() throws {
        try installModel(.earlier)
        DownloadMarker.set(true, for: model.fileName, in: models)
        DownloadMarker.set(true, for: lexicon.fileName, in: lexicons)
        XCTAssertNil(notice(lexicon: .earlier, model: model))
        XCTAssertEqual(LexiconCatalog.installedLexiconURL(in: lexicons), nil, "标记不能被当成词库")

        let dayOld = Date().addingTimeInterval(-DownloadMarker.lifetime - 1)
        try FileManager.default.setAttributes([.modificationDate: dayOld],
                                              ofItemAtPath: DownloadMarker.url(for: model.fileName, in: models).path)
        XCTAssertEqual(notice(lexicon: .earlier, model: model), .update(lexicon: [], model: model))

        DownloadMarker.set(false, for: lexicon.fileName, in: lexicons)
        XCTAssertEqual(notice(lexicon: .earlier, model: model), .update(lexicon: [lexicon], model: model))
    }
}
