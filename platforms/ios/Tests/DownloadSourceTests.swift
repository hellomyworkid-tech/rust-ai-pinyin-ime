import XCTest

/// 下载源（原站 / 镜像站）：镜像地址齐不齐、怎么挑一个能用的镜像、换源时正在下和暂停的文件怎么办
@MainActor
final class DownloadSourceTests: XCTestCase {
    private var root: URL!
    private var transport: FakeDownloadTransport!
    private var chooser: FakeMirrorChooser!
    private var manager: ModelDownloadManager!

    /// 放在 GitHub 上的模型，有两个加速站地址
    private let model = LocalModel(
        id: "test-model", title: "测试模型", fileName: "test-model.gguf",
        downloadURL: URL(string: "https://github.com/test/test/releases/download/v1/test-model.gguf")!,
        bytes: 1000, residentMiB: 10, note: "")
    private var mirrors: [URL] { DownloadMirror.urls(for: model.downloadURL) }
    private var state: ModelDownloadState { manager.state(of: model) }

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("source-\(UUID().uuidString)")
        transport = FakeDownloadTransport()
        chooser = FakeMirrorChooser()
        manager = makeManager()
    }

    override func tearDownWithError() throws {
        chooser.answerAll()
        StubProtocol.handler = nil
        try? FileManager.default.removeItem(at: root)
    }

    private func makeManager(_ model: LocalModel? = nil) -> ModelDownloadManager {
        ModelDownloadManager(
            catalog: [model ?? self.model], transport: transport, directory: root.appendingPathComponent("Models"),
            stagingDirectory: root.appendingPathComponent("Staging"), network: FakeNetwork(),
            freeSpace: { 10_000_000_000 }, chooseMirror: chooser.choose)
    }

    private func waitUntil(_ what: String, timeout: TimeInterval = 5, _ condition: () -> Bool) async {
        let deadline = Date().addingTimeInterval(timeout)
        while !condition() {
            guard Date() < deadline else { return XCTFail("没有等到：\(what)") }
            try? await Task.sleep(for: .milliseconds(5))
        }
    }

    /// 等管理器来问用哪个镜像（第几次问），再答复
    private func answer(_ result: Result<URL, DownloadMirror.Unavailable>, toQuestion number: Int = 1) async {
        await waitUntil("第 \(number) 次挑镜像") { chooser.asked.count == number }
        chooser.answerAll(result)
    }

    /// 和系统给的续传数据同样的格式，记着是从哪个地址下的（真的续传数据见 DownloadResumeTests）
    private func resumeData(received: Int, from url: URL) -> Data {
        func archive(_ object: Any) -> Data {
            let archiver = NSKeyedArchiver(requiringSecureCoding: true)
            archiver.encode(object, forKey: "NSKeyedArchiveRootObjectKey")
            archiver.finishEncoding()
            return archiver.encodedData
        }
        return archive(["NSURLSessionResumeBytesReceived": received,
                        "NSURLSessionResumeOriginalRequest": archive(NSURLRequest(url: url))] as NSDictionary)
    }

    /// 下到 received 时暂停
    private func pause(at received: Int, from url: URL) -> Data {
        let data = resumeData(received: received, from: url)
        manager.pause(model)
        transport.emit(.paused(id: model.id, resumeData: data))
        XCTAssertEqual(state, .paused(received: Int64(received), total: 1000))
        return data
    }

    // MARK: - 地址

    /// 目录里每个要下载的文件都得有镜像，换文件时忘了配就会在这里发现
    func testEveryDownloadHasAMirror() {
        let originals = ModelCatalog.all.map(\.downloadURL) + VoiceASRModelCatalog.all.map(\.downloadURL)
            + [LexiconCatalog.current.downloadURL, LexiconCatalog.currentTrigramLM.downloadURL]
        for original in originals {
            let mirrors = DownloadMirror.urls(for: original)
            XCTAssertFalse(mirrors.isEmpty, "没有镜像：\(original)")
            for mirror in mirrors {
                XCTAssertEqual(mirror.scheme, "https")
                XCTAssertNotEqual(mirror.host, original.host)
                XCTAssertEqual(mirror.lastPathComponent, original.lastPathComponent)
                // 加速站要原样带上完整的 GitHub 地址
                if original.host == "github.com" {
                    XCTAssertTrue(mirror.absoluteString.hasSuffix("/" + original.absoluteString), mirror.absoluteString)
                }
            }
        }
        XCTAssertEqual(DownloadMirror.urls(for: URL(string: "http://127.0.0.1:8000/lexicon.bin.xz")!), [],
                       "调试时换成的本机地址没有镜像")
    }

    func testSettingDefaultsToTheOriginalSiteAndSurvivesUnknownValues() throws {
        XCTAssertEqual(IMESettings().downloadSource, .original)
        func decode(_ json: String) throws -> IMESettings { try JSONDecoder().decode(IMESettings.self, from: Data(json.utf8)) }
        XCTAssertEqual(try decode("{}").downloadSource, .original, "旧版本的设置里没有这一项")
        XCTAssertEqual(try decode(#"{"downloadSource":"mirror"}"#).downloadSource, .mirror)
        let unknown = try decode(#"{"downloadSource":"以后才有的源","aiMode":"local"}"#)
        XCTAssertEqual(unknown.downloadSource, .original)
        XCTAssertEqual(unknown.aiMode, .local, "别的设置不受影响")
        var settings = IMESettings()
        settings.downloadSource = .mirror
        XCTAssertEqual(try JSONDecoder().decode(IMESettings.self, from: JSONEncoder().encode(settings)), settings)
    }

    // MARK: - 开始下载

    func testOriginalSourceStartsRightAwayWithoutLookingForMirrors() {
        manager.start(model)
        XCTAssertEqual(transport.starts, [.init(id: model.id, url: model.downloadURL, resumeData: nil)])
        XCTAssertTrue(chooser.asked.isEmpty)
    }

    func testMirrorSourceStartsFromTheChosenMirror() async {
        manager.source = .mirror
        manager.start(model)
        XCTAssertEqual(state, .downloading(received: 0, total: 1000), "挑镜像时界面已经显示在下载")
        XCTAssertTrue(transport.starts.isEmpty)
        await answer(.success(mirrors[1]))
        await waitUntil("开始下载") { !transport.starts.isEmpty }
        XCTAssertEqual(chooser.asked, [mirrors], "按列出的顺序试")
        XCTAssertEqual(chooser.askedBytes, [1000])
        XCTAssertEqual(transport.starts, [.init(id: model.id, url: mirrors[1], resumeData: nil)])
    }

    func testFileWithoutAMirrorComesFromTheOriginalSite() {
        let other = LocalModel(id: "other", title: "", fileName: "other.gguf",
                               downloadURL: URL(string: "https://example.com/other.gguf")!,
                               bytes: 1000, residentMiB: 10, note: "")
        manager = makeManager(other)
        manager.source = .mirror
        manager.start(other)
        XCTAssertEqual(transport.starts.map(\.url), [other.downloadURL])
        XCTAssertTrue(chooser.asked.isEmpty)
    }

    func testNoUsableMirrorIsReportedAndCanBeRetried() async {
        manager.source = .mirror
        manager.start(model)
        await answer(.failure(.noMirror))
        await waitUntil("报告失败") { state == .failed(.mirrorUnavailable) }
        XCTAssertTrue(transport.starts.isEmpty)
        manager.start(model)
        await answer(.success(mirrors[0]), toQuestion: 2)
        await waitUntil("重试后开始下载") { transport.starts.map(\.url) == [mirrors[0]] }
    }

    // MARK: - 挑镜像期间暂停、取消

    func testPausingWhileChoosingKeepsTheEarlierProgress() async {
        manager.source = .mirror
        manager.start(model)
        await answer(.success(mirrors[1]))
        await waitUntil("开始下载") { !transport.starts.isEmpty }
        let data = pause(at: 400, from: mirrors[1])

        manager.resume(model)
        await waitUntil("第二次挑镜像") { chooser.asked.count == 2 }
        XCTAssertEqual(chooser.asked[1], [mirrors[1], mirrors[0]], "先试上次用的那个，还能用就能接着下")
        manager.pause(model)
        XCTAssertEqual(state, .paused(received: 400, total: 1000))
        XCTAssertEqual(transport.pauses.count, 1, "传输层还没有任务，不用叫它暂停")
        chooser.answerAll(.success(mirrors[1]))
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(state, .paused(received: 400, total: 1000), "暂停以后才挑好的地址不算数")
        XCTAssertEqual(transport.starts.count, 1)

        manager.resume(model)
        await answer(.success(mirrors[1]), toQuestion: 3)
        await waitUntil("接着下载") { transport.starts.count == 2 }
        XCTAssertEqual(transport.starts[1], .init(id: model.id, url: mirrors[1], resumeData: data))
        XCTAssertEqual(state, .downloading(received: 400, total: 1000))

        _ = pause(at: 600, from: mirrors[1])
        let reopened = makeManager()
        XCTAssertEqual(reopened.state(of: model), .paused(received: 0, total: 1000), "原站接不上镜像站的进度")
        reopened.source = .mirror
        XCTAssertEqual(reopened.state(of: model), .paused(received: 600, total: 1000), "重新打开 App 后进度还在")
    }

    func testProgressFromOneMirrorIsNotUsedWithAnother() async {
        manager.source = .mirror
        manager.start(model)
        await answer(.success(mirrors[0]))
        await waitUntil("开始下载") { !transport.starts.isEmpty }
        _ = pause(at: 400, from: mirrors[0])
        manager.resume(model)
        await answer(.success(mirrors[1]), toQuestion: 2)
        await waitUntil("换一个镜像下载") { transport.starts.count == 2 }
        XCTAssertEqual(transport.starts[1], .init(id: model.id, url: mirrors[1], resumeData: nil),
                       "续传数据会把系统带回原来的镜像，换了镜像就要从头下")
        XCTAssertEqual(state, .downloading(received: 0, total: 1000))
    }

    func testCancellingWhileChoosingDropsTheAnswer() async {
        manager.source = .mirror
        manager.start(model)
        await waitUntil("挑镜像") { chooser.asked.count == 1 }
        manager.cancel(model)
        XCTAssertEqual(state, .notDownloaded)
        chooser.answerAll(.success(mirrors[0]))
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(state, .notDownloaded)
        XCTAssertTrue(transport.starts.isEmpty)
    }

    // MARK: - 换源

    func testSwitchingTheSourceRestartsARunningDownload() async {
        manager.start(model)
        transport.emit(.progress(id: model.id, received: 300, total: 1000))
        manager.source = .mirror
        XCTAssertEqual(transport.cancels, [model.id])
        XCTAssertEqual(state, .downloading(received: 0, total: 1000))
        transport.emit(.progress(id: model.id, received: 350, total: 1000))
        transport.emit(.active(id: model.id, received: 350, total: 1000))
        transport.emit(.failed(id: model.id, failure: .network("连接超时"), resumeData: nil))
        XCTAssertEqual(state, .downloading(received: 0, total: 1000), "旧任务迟到的进度和失败不算数")
        await answer(.success(mirrors[0]))
        await waitUntil("从镜像站开始") { transport.starts.count == 2 }
        XCTAssertEqual(transport.starts[1], .init(id: model.id, url: mirrors[0], resumeData: nil))

        manager.source = .original
        XCTAssertEqual(transport.starts.last, .init(id: model.id, url: model.downloadURL, resumeData: nil))
    }

    /// 还在挑镜像就换回原站：马上从原站下，迟到的镜像地址不算数
    func testSwitchingBackWhileChoosingUsesTheOriginalSite() async {
        manager.source = .mirror
        manager.start(model)
        await waitUntil("挑镜像") { chooser.asked.count == 1 }
        manager.source = .original
        XCTAssertEqual(transport.starts.map(\.url), [model.downloadURL])
        chooser.answerAll(.success(mirrors[0]))
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(transport.starts.count, 1)
    }

    func testPausedProgressOnlyCountsForItsOwnSource() {
        manager.start(model)
        let data = pause(at: 400, from: model.downloadURL)
        manager.source = .mirror
        XCTAssertEqual(state, .paused(received: 0, total: 1000), "镜像站接不上原站的进度")
        XCTAssertEqual(makeManager().state(of: model), .paused(received: 400, total: 1000), "进度还存着")
        manager.source = .original
        XCTAssertEqual(state, .paused(received: 400, total: 1000), "换回来又接得上")
        manager.resume(model)
        XCTAssertEqual(transport.starts.last, .init(id: model.id, url: model.downloadURL, resumeData: data))
    }

    func testSwitchingTheSourceLeavesAFileBeingVerifiedAlone() async throws {
        let checked = LocalModel(id: model.id, title: "", fileName: model.fileName, downloadURL: model.downloadURL,
                                 bytes: 1000, residentMiB: 10, note: "",
                                 sha256: "541b3e9daa09b20bf85fa273e5cbd3e80185aa4ec298e765db87742b70138a53")
        manager = makeManager(checked)
        manager.start(checked)
        let file = root.appendingPathComponent("Staging/\(checked.id).download")
        try Data(count: 1000).write(to: file)
        transport.emit(.finished(id: checked.id, file: file))
        XCTAssertEqual(manager.state(of: checked), .finishing)
        manager.source = .mirror
        XCTAssertEqual(manager.state(of: checked), .finishing)
        await waitUntil("核对完装好") { manager.state(of: checked) == .downloaded }
        XCTAssertEqual(transport.starts.count, 1)
    }

    /// 设置里一改，词库、选词模型、语音模型都换源；没下成的词库马上从新的源再试
    func testChangingTheSettingSwitchesEveryManager() async {
        let release = LexiconRelease(
            version: "2099.1.1", downloadURL: URL(string: "https://github.com/test/test/releases/download/v1/lexicon.bin.xz")!,
            bytes: 100, sha256: nil, installedBytes: 200, installedSHA256: nil, sources: "测试")
        let network = NetworkMonitor(forceWiFi: true)
        let lexiconTransport = FakeDownloadTransport()
        let lexicon = LexiconDownloadManager(
            catalog: [release], transport: lexiconTransport, directory: root.appendingPathComponent("Lexicon"),
            stagingDirectory: root.appendingPathComponent("LexiconStaging"), network: network,
            freeSpace: { 10_000_000_000 }, chooseMirror: chooser.choose)
        let settings = SettingsStore(initial: IMESettings(), persist: { _ in })
        let app = AppModel(settings: settings, downloads: manager, lexicon: lexicon,
                           apple: .live(), keyboard: KeyboardInstallMonitor(), network: network)
        lexiconTransport.emit(.reconnected)
        lexicon.start(release)
        lexiconTransport.emit(.failed(id: release.id, failure: .network("连接超时"), resumeData: nil))

        settings.update { $0.keyClickSound = false }
        XCTAssertEqual(lexiconTransport.starts.count, 1, "改别的设置不重下")
        settings.update { $0.downloadSource = .mirror }
        XCTAssertEqual([manager.source, lexicon.source, app.voiceASRDownloads.source], [.mirror, .mirror, .mirror])
        let lexiconMirror = DownloadMirror.urls(for: release.downloadURL)[0]
        await answer(.success(lexiconMirror))
        await waitUntil("词库从镜像站重新下") { lexiconTransport.starts.map(\.url) == [release.downloadURL, lexiconMirror] }

        // 重新打开 App：按存着的设置来
        let reopened = AppModel(settings: settings, downloads: makeManager(), lexicon: lexicon,
                                apple: .live(), keyboard: KeyboardInstallMonitor(), network: network)
        XCTAssertEqual(reopened.downloads.source, .mirror)
    }

    // MARK: - 挑一个能用的镜像

    private let first = URL(string: "https://first.example/file.bin")!
    private let second = URL(string: "https://second.example/file.bin")!

    private func firstUsable(_ handler: @escaping (URLRequest) -> StubProtocol.Reply) async -> Result<URL, DownloadMirror.Unavailable> {
        StubProtocol.requests = []
        StubProtocol.handler = handler
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [StubProtocol.self]
        return await DownloadMirror.firstUsable(of: [first, second], bytes: 1000, timeout: 1,
                                                session: URLSession(configuration: configuration))
    }

    private func good(total: Int = 1000) -> StubProtocol.Reply {
        .response(206, ["Content-Range": "bytes 0-0/\(total)", "Content-Length": "1"], Data(count: 1))
    }

    func testFirstMirrorThatServesTheFileIsUsed() async {
        let result = await firstUsable { _ in self.good() }
        XCTAssertEqual(result, .success(first))
        XCTAssertEqual(StubProtocol.requests.map(\.url), [first], "第一个能用就不问第二个")
        XCTAssertEqual(StubProtocol.requests[0].value(forHTTPHeaderField: "Range"), "bytes=0-0", "只要一个字节")
    }

    /// 停办、限流、连不上、没反应、文件不对、域名换了主人返回网页：都换下一个
    func testUnusableMirrorsAreSkipped() async {
        let bad: [(String, StubProtocol.Reply)] = [
            ("没有这个文件", .response(404, [:], Data())),
            ("限流", .response(429, [:], Data())),
            ("返回网页", .response(200, ["Content-Type": "text/html"], Data("<html>".utf8))),
            ("大小不对", good(total: 999)),
            ("连不上", .error(.cannotConnectToHost)),
            ("域名没了", .error(.cannotFindHost)),
            ("没反应", .silence),
        ]
        for (name, reply) in bad {
            let result = await firstUsable { $0.url == self.first ? reply : self.good() }
            XCTAssertEqual(result, .success(second), name)
            XCTAssertEqual(StubProtocol.requests.map(\.url), [first, second], name)
        }
    }

    func testAllMirrorsUnusable() async {
        let result = await firstUsable { _ in .response(503, [:], Data()) }
        XCTAssertEqual(result, .failure(.noMirror))
        XCTAssertEqual(StubProtocol.requests.count, 2)
    }

    /// 联网查一遍：每个文件的每个镜像现在还能不能用（各要一个字节）。平时不跑，发版前加 IME_CHECK_MIRRORS=1 跑
    func testMirrorsAreUpNow() async throws {
        try XCTSkipUnless(ProcessInfo.processInfo.environment["IME_CHECK_MIRRORS"] == "1", "要联网，平时不跑")
        let files = ModelCatalog.all.map { ($0.downloadURL, $0.bytes) } + VoiceASRModelCatalog.all.map { ($0.downloadURL, $0.bytes) }
            + [LexiconCatalog.current, LexiconCatalog.currentTrigramLM].map { ($0.downloadURL, $0.bytes) }
        for (original, bytes) in files {
            for mirror in DownloadMirror.urls(for: original) {
                let result = await DownloadMirror.firstUsable(of: [mirror], bytes: bytes)
                XCTAssertEqual(result, .success(mirror), "用不了：\(mirror)")
            }
        }
    }

    func testOfflineIsReportedAsSuch() async {
        let result = await firstUsable { _ in .error(.notConnectedToInternet) }
        XCTAssertEqual(result, .failure(.noNetwork), "没网不是镜像站的问题")
        XCTAssertEqual(StubProtocol.requests.count, 1)
    }
}

/// 假的挑镜像：记下问过什么，等测试答复
private final class FakeMirrorChooser: @unchecked Sendable {
    private let lock = NSLock()
    private var questions: [(urls: [URL], bytes: Int64)] = []
    private var waiting: [CheckedContinuation<Result<URL, DownloadMirror.Unavailable>, Never>] = []

    var asked: [[URL]] { lock.withLock { questions.map(\.urls) } }
    var askedBytes: [Int64] { lock.withLock { questions.map(\.bytes) } }

    @Sendable func choose(_ urls: [URL], _ bytes: Int64) async -> Result<URL, DownloadMirror.Unavailable> {
        await withCheckedContinuation { continuation in
            lock.withLock {
                questions.append((urls, bytes))
                waiting.append(continuation)
            }
        }
    }

    func answerAll(_ result: Result<URL, DownloadMirror.Unavailable> = .failure(.noMirror)) {
        let ready = lock.withLock {
            defer { waiting = [] }
            return waiting
        }
        ready.forEach { $0.resume(returning: result) }
    }
}

/// 不联网的假服务器：按测试给的规则答复每个请求
private final class StubProtocol: URLProtocol {
    enum Reply {
        case response(Int, [String: String], Data)
        case error(URLError.Code)
        /// 连上了，一直不答复
        case silence
    }

    nonisolated(unsafe) static var handler: ((URLRequest) -> Reply)?
    nonisolated(unsafe) static var requests: [URLRequest] = []

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}

    override func startLoading() {
        Self.requests.append(request)
        switch Self.handler?(request) ?? .error(.unknown) {
        case .response(let status, let headers, let body):
            let response = HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: "HTTP/1.1", headerFields: headers)!
            client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
            client?.urlProtocol(self, didLoad: body)
            client?.urlProtocolDidFinishLoading(self)
        case .error(let code):
            client?.urlProtocol(self, didFailWithError: URLError(code))
        case .silence:
            break
        }
    }
}
