import XCTest

/// 固定地址会跳转到带有效期的临时链接（GitHub 30 分钟、Hugging Face 1 小时）时，断点续传和重下的行为。
/// 用真正的 URLSession 和本机服务器跑：续传数据由系统生成，格式没有公开，换成假数据就测不出系统改了格式
final class DownloadResumeTests: XCTestCase {
    private var body: Data!
    private var server: ExpiringLinkServer!
    private var staging: URL!
    private var transport: BackgroundDownloadTransport!
    private var events: [DownloadEvent] = []

    override func setUpWithError() throws {
        body = Data((0..<3 * 1024 * 1024).map { UInt8(truncatingIfNeeded: $0 &* 31 &+ $0 >> 9) })
        server = try ExpiringLinkServer(body: body)
        staging = FileManager.default.temporaryDirectory.appendingPathComponent("resume-\(UUID().uuidString)")
        transport = BackgroundDownloadTransport(configuration: .ephemeral, stagingDirectory: staging)
        transport.onEvent = { [weak self] in self?.events.append($0) }
    }

    override func tearDownWithError() throws {
        server.stop()
        try? FileManager.default.removeItem(at: staging)
    }

    @discardableResult
    private func wait(_ what: String, seconds: Double = 10, until condition: () -> Bool) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.02))
            if condition() { return true }
        }
        XCTFail("没有等到：\(what)，事件 \(events.suffix(3))，请求 \(server.requests)")
        return false
    }

    private var finishedFile: URL? {
        events.lazy.compactMap { if case .finished(_, let file, _) = $0 { return file } else { return nil } }.first
    }

    private var failure: DownloadFailure? {
        events.lazy.compactMap { if case .failed(_, let failure, _) = $0 { return failure } else { return nil } }.first
    }

    /// 下到一半暂停，交回系统生成的续传数据
    private func pauseHalfway() throws -> Data {
        transport.start(id: "m1", url: server.assetURL, resumeData: nil)
        wait("下了一部分") {
            events.contains { if case .progress(_, let received, _) = $0 { return received > 0 } else { return false } }
        }
        transport.pause(id: "m1")
        var resumeData: Data?
        wait("暂停") {
            for case .paused(_, let data) in events { resumeData = data; return true }
            return false
        }
        events = []
        return try XCTUnwrap(resumeData, "系统应当给出续传数据")
    }

    func testResumeAfterTheTemporaryLinkExpiredContinuesFromTheBreakpoint() throws {
        let resumeData = try pauseHalfway()
        let received = try XCTUnwrap(ResumeInfo.bytesReceived(in: resumeData), "读不出系统续传数据里的已下字节数")
        XCTAssertGreaterThan(received, 0)
        XCTAssertLessThan(received, Int64(body.count))
        XCTAssertEqual(ResumeInfo.originalURL(in: resumeData), server.assetURL, "换下载源时靠它判断还能不能接着下")
        server.expireLinks()
        let before = server.requests.count

        transport.start(id: "m1", url: server.assetURL, resumeData: resumeData)
        wait("下完") { finishedFile != nil || failure != nil }

        XCTAssertNil(failure)
        XCTAssertEqual(try finishedFile.map { try Data(contentsOf: $0) }, body, "接起来的文件要和原文件一致")
        XCTAssertEqual(Array(server.requests.dropFirst(before)), [
            .init(path: "/asset", range: "bytes=\(received)-", status: 302),
            .init(path: "/signed", range: "bytes=\(received)-", status: 206),
        ], "先回固定地址拿新链接，再从断点接着下")
    }

    /// 系统在后台自己重连时用的也是旧链接，这时没有机会改续传数据：不报失败，从固定地址重下
    func testRejectedTemporaryLinkStartsOverFromTheFixedAddress() throws {
        server.rejectNextLinks(1)
        transport.start(id: "m1", url: server.assetURL, resumeData: nil)
        wait("下完") { finishedFile != nil || failure != nil }

        XCTAssertNil(failure)
        XCTAssertEqual(try finishedFile.map { try Data(contentsOf: $0) }, body)
        XCTAssertEqual(server.requests.map(\.status), [302, 618, 302, 200])
    }

    func testStartsOverOnlyOncePerStart() {
        server.rejectNextLinks(.max)
        for round in 1...2 {
            events = []
            transport.start(id: "m1", url: server.assetURL, resumeData: nil)
            wait("失败") { failure != nil }
            XCTAssertEqual(failure, .http(618))
            XCTAssertEqual(server.requests.count, round * 4, "每次开始最多两趟，每趟两个请求")
        }
    }

    /// 固定地址本身就没有这个文件：没有临时链接的事，马上报失败
    func testMissingAssetFailsWithoutRetrying() {
        transport.start(id: "m1", url: server.missingURL, resumeData: nil)
        wait("失败") { failure != nil }
        XCTAssertEqual(failure, .http(404))
        XCTAssertEqual(server.requests.count, 1)
    }

    func testUnreadableResumeDataIsLeftAlone() throws {
        XCTAssertNil(ResumeInfo.startingFromOriginalURL(Data("乱码".utf8)))
        XCTAssertNil(ResumeInfo.originalURL(in: Data("乱码".utf8)))
        let legacy = try PropertyListSerialization.data(
            fromPropertyList: ["NSURLSessionResumeBytesReceived": 1], format: .binary, options: 0)
        XCTAssertNil(ResumeInfo.startingFromOriginalURL(legacy), "没有原始请求可换")
    }
}
