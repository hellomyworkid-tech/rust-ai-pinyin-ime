import XCTest
import CryptoKit

/// 没问过用户就不能用流量下载：限制写在每个请求上，续传、换源、重新打开 App 以后都还在；用户答应了才放开
final class DownloadNetworkTransportTests: XCTestCase {
    private var body: Data!
    private var server: ExpiringLinkServer!
    private var staging: URL!
    private var transport: BackgroundDownloadTransport!
    private var events: [DownloadEvent] = []

    override func setUpWithError() throws {
        body = Data((0..<3 * 1024 * 1024).map { UInt8(truncatingIfNeeded: $0 &* 31 &+ $0 >> 9) })
        server = try ExpiringLinkServer(body: body)
        staging = FileManager.default.temporaryDirectory.appendingPathComponent("network-\(UUID().uuidString)")
        transport = BackgroundDownloadTransport(configuration: .ephemeral, stagingDirectory: staging)
        transport.onEvent = { [weak self] in self?.events.append($0) }
    }

    override func tearDownWithError() throws {
        transport.session.invalidateAndCancel()
        server.stop()
        try? FileManager.default.removeItem(at: staging)
    }

    private func wait(_ what: String, seconds: Double = 10, until condition: () -> Bool) {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.02))
            if condition() { return }
        }
        XCTFail("没有等到：\(what)，事件 \(events.suffix(3))，请求 \(server.requests)")
    }

    private func waitForProgress() {
        wait("下了一部分") {
            events.contains { if case .progress(_, let received, _) = $0 { return received > 0 } else { return false } }
        }
    }

    private var finishedFile: URL? {
        events.lazy.compactMap { if case .finished(_, let file, _) = $0 { return file } else { return nil } }.first
    }

    private func pause() throws -> Data {
        transport.pause(id: "m1")
        var data: Data?
        wait("暂停") {
            for case .paused(_, let value) in events { data = value; return true }
            return false
        }
        events = []
        return try XCTUnwrap(data)
    }

    /// 会话里正在跑的任务，请求上允许的网络（跳转前和跳转后）
    private func runningTask() throws -> URLSessionDownloadTask {
        var found: [URLSessionTask] = []
        let done = expectation(description: "tasks")
        transport.session.getAllTasks { found = $0; done.fulfill() }
        wait(for: [done], timeout: 5)
        return try XCTUnwrap(found.first { $0.state == .running } as? URLSessionDownloadTask)
    }

    private func networks(of task: URLSessionDownloadTask) -> [MeteredNetwork?] {
        [task.originalRequest?.allowedMeteredNetworks, task.currentRequest?.allowedMeteredNetworks]
    }

    func testRequestsCarryWhatTheUserAllowed() throws {
        for allowed: MeteredNetwork in [[], .expensive, .constrained, [.expensive, .constrained]] {
            events = []
            transport.start(id: "m1", url: server.assetURL, resumeData: nil, allowing: allowed)
            waitForProgress()
            let task = try runningTask()
            XCTAssertEqual(networks(of: task), [allowed, allowed], "跳转到临时链接以后限制也还在")
            XCTAssertEqual(task.currentRequest?.url?.path, "/signed")
            transport.cancel(id: "m1")
        }
    }

    /// 续传的任务照着续传数据里记的请求来。Wi‑Fi 上开始的，用户答应用流量后要真的能用；反过来也要收回
    func testResumingFollowsTheNewPermissionNotTheOldOne() throws {
        transport.start(id: "m1", url: server.assetURL, resumeData: nil)
        waitForProgress()
        for allowed: MeteredNetwork in [.expensive, [], [.expensive, .constrained], .constrained] {
            let data = try pause()
            let received = try XCTUnwrap(ResumeInfo.bytesReceived(in: data))
            transport.start(id: "m1", url: server.assetURL, resumeData: data, allowing: allowed)
            waitForProgress()
            let task = try runningTask()
            XCTAssertEqual(networks(of: task), [allowed, allowed])
            XCTAssertEqual(server.requests.last, .init(path: "/signed", range: "bytes=\(received)-", status: 206), "从断点接着下")
        }
        wait("下完") { finishedFile != nil }
        XCTAssertEqual(try finishedFile.map { try Data(contentsOf: $0) }, body)
    }

    /// 临时链接过期、从头重下的任务：答应过的照旧，没答应过的不放开
    func testStartingOverKeepsThePermission() throws {
        for allowed: MeteredNetwork in [[], .expensive] {
            events = []
            server.rejectNextLinks(1)
            transport.start(id: "m1", url: server.assetURL, resumeData: nil, allowing: allowed)
            waitForProgress()
            XCTAssertEqual(networks(of: try runningTask()), [allowed, allowed])
            let reported = events.compactMap { event -> MeteredNetwork? in
                if case .active(_, _, _, let value) = event { return value } else { return nil }
            }
            XCTAssertEqual(reported, [allowed])
            transport.cancel(id: "m1")
        }
    }

    /// 答应的是剩下的那一截。续传时临时链接已经过期、只好重新下整个文件的，不能再用流量
    func testStartingOverAfterAPartGivesUpThePermission() throws {
        transport.start(id: "m1", url: server.assetURL, resumeData: nil)
        waitForProgress()
        let data = try pause()
        server.rejectNextLinks(1)
        transport.start(id: "m1", url: server.assetURL, resumeData: data, allowing: .expensive)
        wait("从头重下") { !activeEvents().isEmpty }
        XCTAssertEqual(activeEvents().map(\.allowed), [[]])
        XCTAssertEqual(activeEvents().map(\.received), [0])
        guard case .active? = events.first else { return XCTFail("618 附带的说明不是进度：\(events)") }
        waitForProgress()
        XCTAssertEqual(networks(of: try runningTask()), [[], []])
        XCTAssertEqual(server.requests.map(\.status), [302, 200, 302, 618, 302, 200])
        wait("下完") { finishedFile != nil }
    }

    // MARK: - 重新打开 App

    private func activeEvents() -> [(received: Int64, allowed: MeteredNetwork)] {
        events.compactMap { if case .active("m1", let received, _, let allowed) = $0 { return (received, allowed) } else { return nil } }
    }

    private var hasReconnected: Bool {
        events.contains { if case .reconnected = $0 { return true } else { return false } }
    }

    func testReconnectReportsThePermissionOfARunningTask() throws {
        transport.start(id: "m1", url: server.assetURL, resumeData: nil, allowing: .expensive)
        waitForProgress()
        let before = try runningTask().taskIdentifier
        transport.reconnect()
        wait("查完") { hasReconnected }
        XCTAssertEqual(activeEvents().map(\.allowed), [.expensive])
        XCTAssertEqual(try runningTask().taskIdentifier, before, "记着的任务不用换")
    }

    /// 1.6.0 开始的任务没有限制、也没有记：换成只用 Wi‑Fi 的，从断点接着下，不报失败
    func testTaskFromAnOlderVersionIsLimitedToWiFi() throws {
        let old = transport.session.downloadTask(with: server.assetURL)
        old.taskDescription = "m1"
        XCTAssertEqual(networks(of: old), [[.expensive, .constrained], [.expensive, .constrained]])
        old.resume()
        waitForProgress()
        events = []
        transport.reconnect()
        wait("查完") { hasReconnected }

        XCTAssertEqual(activeEvents().map(\.allowed), [[]])
        XCTAssertGreaterThan(activeEvents().first?.received ?? 0, 0)
        guard case .reconnected? = events.last(where: { if case .progress = $0 { return false } else { return true } }) else {
            return XCTFail("要先报 .active，再报 .reconnected：\(events)")
        }
        let task = try runningTask()
        XCTAssertNotEqual(task.taskIdentifier, old.taskIdentifier)
        XCTAssertEqual(networks(of: task).first, [])
        wait("下完") { finishedFile != nil }
        XCTAssertEqual(try finishedFile.map { try Data(contentsOf: $0) }, body)
        XCTAssertEqual(server.requests.last?.status, 206, "从断点接着下")
        XCTAssertFalse(events.contains { if case .failed = $0 { return true } else { return false } }, "\(events)")
    }

    /// 旧版本的任务在 App 没打开时就下完了：照样收下
    func testFinishedTaskFromAnOlderVersionIsAccepted() throws {
        let old = transport.session.downloadTask(with: server.assetURL)
        old.taskDescription = "m1"
        old.resume()
        wait("下完") { finishedFile != nil }
        XCTAssertEqual(finishedFile?.lastPathComponent, "m1.download")
    }

    func testTaskLabel() {
        for allowed: MeteredNetwork in [[], .expensive, .constrained, [.expensive, .constrained]] {
            let label = TaskLabel(id: "qwen2.5-0.5b-2026.12.26", allowed: allowed)
            XCTAssertEqual(TaskLabel(label.text), label)
        }
        XCTAssertEqual(TaskLabel("lexicon-2026.12.20"), TaskLabel(id: "lexicon-2026.12.20", allowed: nil))
        XCTAssertEqual(TaskLabel("a#b"), TaskLabel(id: "a#b", allowed: nil))
    }

    func testUnreadableResumeDataHasNoRewrite() {
        XCTAssertNil(ResumeInfo.startingFromOriginalURL(Data("乱码".utf8), allowing: .expensive))
    }
}

/// 管理器接真的传输层：服务器不认续传、把整个文件从头给一遍，用户答应的只是剩下的那一截
@MainActor
final class DownloadRestartTests: XCTestCase {
    func testServerThatIgnoresRangeCannotUseUpMoreData() async throws {
        let body = Data((0..<3 * 1024 * 1024).map { UInt8(truncatingIfNeeded: $0 &* 13 &+ $0 >> 7) })
        let server = try ExpiringLinkServer(body: body)
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("restart-\(UUID().uuidString)")
        let staging = root.appendingPathComponent("Staging")
        let transport = BackgroundDownloadTransport(configuration: .ephemeral, stagingDirectory: staging)
        defer {
            transport.session.invalidateAndCancel()
            server.stop()
            try? FileManager.default.removeItem(at: root)
        }
        let model = LocalModel(id: "m1", title: "测试模型", fileName: "m1.gguf", downloadURL: server.assetURL,
                               bytes: Int64(body.count), residentMiB: 10, note: "",
                               sha256: SHA256.hash(data: body).map { String(format: "%02x", $0) }.joined())
        let network = FakeNetwork()
        let manager = ModelDownloadManager(catalog: [model], transport: transport, directory: root.appendingPathComponent("Models"),
                                           stagingDirectory: staging, network: network, freeSpace: { 10_000_000_000 })
        func waitUntil(_ what: String, _ condition: () -> Bool) async {
            let deadline = Date().addingTimeInterval(15)
            while !condition() {
                guard Date() < deadline else { return XCTFail("没有等到：\(what)，\(manager.state(of: model))，\(server.requests)") }
                try? await Task.sleep(for: .milliseconds(5))
            }
        }
        func allowedNow() async -> [MeteredNetwork?] {
            await transport.session.allTasks.filter { $0.state == .running }.map { $0.originalRequest?.allowedMeteredNetworks }
        }
        manager.start(model)
        await waitUntil("下了一部分") {
            if case .downloading(let received, _) = manager.state(of: model) { return received > model.bytes / 5 } else { return false }
        }
        manager.pause(model)
        await waitUntil("停下来") { if case .paused(let received, _) = manager.state(of: model) { return received > 0 } else { return false } }
        let agreed = manager.remainingBytes(of: model)
        XCTAssertLessThan(agreed, model.bytes * 4 / 5)

        server.stopSupportingRange()
        network.isExpensive = true
        manager.start(model, allowing: .expensive)
        XCTAssertEqual(manager.blockedNetworks(of: model), [])
        await waitUntil("发现要从头下，停着等") { manager.blockedNetworks(of: model) == .expensive }
        XCTAssertGreaterThan(manager.remainingBytes(of: model), agreed, "按现在的大小重新问")
        await waitUntil("换成只用 Wi‑Fi 的任务") { server.requests.filter { $0.path == "/asset" }.count == 3 }
        let limited = await allowedNow()
        XCTAssertEqual(limited, [[]])

        manager.start(model, allowing: .expensive)
        XCTAssertEqual(manager.blockedNetworks(of: model), [], "再答应一次就接着下，不会又停下来")
        await waitUntil("下完") { manager.state(of: model) == .downloaded }
        XCTAssertEqual(try Data(contentsOf: root.appendingPathComponent("Models/m1.gguf")), body)
    }
}

/// 管理器这一侧：什么时候算在等 Wi‑Fi、答应用流量后怎么接着下、什么时候自动开始、坏地址怎么记
@MainActor
final class DownloadNetworkManagerTests: XCTestCase {
    private var root: URL!
    private var transport: FakeDownloadTransport!
    private var network: FakeNetwork!
    private var manager: ModelDownloadManager!
    /// 每次挑镜像问到的地址
    private var asked: Asked!

    private final class Asked: @unchecked Sendable {
        private let lock = NSLock()
        private var lists: [[URL]] = []
        private var down: Set<URL> = []
        var all: [[URL]] { lock.withLock { lists } }
        func add(_ urls: [URL]) { lock.withLock { lists.append(urls) } }
        /// 连不上的镜像
        var unusable: Set<URL> {
            get { lock.withLock { down } }
            set { lock.withLock { down = newValue } }
        }
        func answer(_ urls: [URL]) -> Result<URL, DownloadMirror.Unavailable> {
            urls.first { !unusable.contains($0) }.map { .success($0) } ?? .failure(.noMirror)
        }
    }

    private let model = LocalModel(
        id: "test-model", title: "测试模型", fileName: "test-model.gguf",
        downloadURL: URL(string: "https://github.com/test/test/releases/download/v1/test-model.gguf")!,
        bytes: 1000, residentMiB: 10, note: "", sha256: String(repeating: "0", count: 64))
    private var mirrors: [URL] { DownloadMirror.urls(for: model.downloadURL) }
    private var state: ModelDownloadState { manager.state(of: model) }

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("allowed-\(UUID().uuidString)")
        network = FakeNetwork()
        asked = Asked()
        manager = makeManager()
    }

    override func tearDownWithError() throws { try? FileManager.default.removeItem(at: root) }

    private func makeManager() -> ModelDownloadManager {
        transport = FakeDownloadTransport()
        let asked = asked!
        return ModelDownloadManager(
            catalog: [model], transport: transport, directory: root.appendingPathComponent("Models"),
            stagingDirectory: root.appendingPathComponent("Staging"), network: network,
            freeSpace: { 10_000_000_000 },
            chooseMirror: { urls, _ in asked.add(urls); return asked.answer(urls) })
    }

    private func waitUntil(_ what: String, _ condition: () -> Bool) async {
        let deadline = Date().addingTimeInterval(5)
        while !condition() {
            guard Date() < deadline else { return XCTFail("没有等到：\(what)") }
            try? await Task.sleep(for: .milliseconds(5))
        }
    }

    /// 和系统给的续传数据同样的格式
    private func resumeData(received: Int, from url: URL? = nil) -> Data {
        func archive(_ object: Any) -> Data {
            let archiver = NSKeyedArchiver(requiringSecureCoding: true)
            archiver.encode(object, forKey: "NSKeyedArchiveRootObjectKey")
            archiver.finishEncoding()
            return archiver.encodedData
        }
        return archive(["NSURLSessionResumeBytesReceived": received,
                        "NSURLSessionResumeOriginalRequest": archive(NSURLRequest(url: url ?? model.downloadURL))] as NSDictionary)
    }

    // MARK: - 等 Wi‑Fi，改用流量

    func testLeavingWiFiShowsWaitingAndTheUserCanGoOnWithData() {
        manager.start(model)
        transport.emit(.progress(id: model.id, received: 300, total: 1000))
        XCTAssertEqual(manager.blockedNetworks(of: model), [])
        network.isExpensive = true
        XCTAssertEqual(manager.blockedNetworks(of: model), .expensive, "Wi‑Fi 上开始的，没问过能不能用流量")

        manager.start(model)
        XCTAssertEqual(transport.pauses, [], "没有新答应什么，不动它")
        manager.start(model, allowing: .expensive)
        XCTAssertEqual(transport.pauses, [model.id], "能用哪些网络在任务建好时就定了，要先停下来")
        XCTAssertEqual(state, .downloading(received: 300, total: 1000), "界面上一直在下载")
        XCTAssertEqual(manager.blockedNetworks(of: model), [])
        manager.start(model, allowing: .expensive)
        XCTAssertEqual(transport.pauses.count, 1)

        let data = resumeData(received: 350)
        transport.emit(.paused(id: model.id, resumeData: data))
        XCTAssertEqual(transport.starts.last, .init(id: model.id, url: model.downloadURL, resumeData: data, allowed: .expensive))
        XCTAssertEqual(state, .downloading(received: 350, total: 1000))
    }

    /// 还一点没下、系统给不出续传数据：从头下，一样算数
    func testGoingOnWithDataBeforeAnythingArrived() {
        manager.start(model)
        network.isExpensive = true
        manager.start(model, allowing: .expensive)
        transport.emit(.paused(id: model.id, resumeData: nil))
        XCTAssertEqual(transport.starts.last, .init(id: model.id, url: model.downloadURL, resumeData: nil, allowed: .expensive))
    }

    /// 答应的只是当时问的那种网络
    func testEachKindOfNetworkIsAskedSeparately() {
        network.isConstrained = true
        XCTAssertEqual(manager.preflight(model), .metered(.constrained))
        manager.start(model, allowing: .constrained)
        XCTAssertEqual(manager.blockedNetworks(of: model), [])
        network.isConstrained = false
        network.isExpensive = true
        XCTAssertEqual(manager.blockedNetworks(of: model), .expensive, "在低数据模式的 Wi‑Fi 上答应的，不等于答应用流量")
        manager.start(model, allowing: .expensive)
        transport.emit(.paused(id: model.id, resumeData: nil))
        XCTAssertEqual(transport.starts.last?.allowed, [.constrained, .expensive])
        network.isConstrained = true
        XCTAssertEqual(manager.preflight(model), .metered([.expensive, .constrained]))
        XCTAssertEqual(manager.blockedNetworks(of: model), [])
    }

    /// 上次答应过用流量，不等于这次也答应：暂停、失败以后再开始要重新问
    func testPermissionLastsForOneDownload() {
        network.isExpensive = true
        manager.start(model, allowing: .expensive)
        XCTAssertEqual(transport.starts.last?.allowed, .expensive)
        transport.emit(.failed(id: model.id, failure: .network("连接超时"), resumeData: resumeData(received: 10)))
        XCTAssertEqual(manager.preflight(model), .metered(.expensive))
        network.isExpensive = false
        manager.start(model)
        XCTAssertEqual(transport.starts.last?.allowed, [])
    }

    func testPausingWhileSwitchingToDataStaysPaused() {
        manager.start(model)
        network.isExpensive = true
        manager.start(model, allowing: .expensive)
        manager.pause(model)
        XCTAssertEqual(transport.pauses.count, 1)
        transport.emit(.paused(id: model.id, resumeData: resumeData(received: 200)))
        XCTAssertEqual(state, .paused(received: 200, total: 1000))
        XCTAssertEqual(transport.starts.count, 1)
    }

    func testCancellingWhileSwitchingToDataDropsIt() {
        manager.start(model)
        manager.start(model, allowing: .expensive)
        manager.cancel(model)
        transport.emit(.paused(id: model.id, resumeData: resumeData(received: 200)))
        XCTAssertEqual(state, .notDownloaded)
        XCTAssertEqual(transport.starts.count, 1)
    }

    /// 暂停还没落定就在流量上点了继续
    func testResumingBeforeThePauseSettlesKeepsThePermission() {
        manager.start(model)
        manager.pause(model)
        network.isExpensive = true
        manager.start(model, allowing: .expensive)
        transport.emit(.paused(id: model.id, resumeData: nil))
        XCTAssertEqual(transport.starts.last?.allowed, .expensive)
    }

    func testReopenedAppKnowsWhatWasAllowed() {
        for (allowed, blocked): (MeteredNetwork, MeteredNetwork) in [([], .expensive), (.expensive, [])] {
            manager = makeManager()
            transport.emit(.active(id: model.id, received: 400, total: 1000, allowed: allowed))
            transport.emit(.reconnected)
            network.isExpensive = true
            XCTAssertEqual(state, .downloading(received: 400, total: 1000))
            XCTAssertEqual(manager.blockedNetworks(of: model), blocked)
        }
    }

    // MARK: - 换下载源

    func testSwitchingTheSourceKeepsThePermission() async {
        for allowed: MeteredNetwork in [[], .expensive] {
            manager = makeManager()
            network.isExpensive = !allowed.isEmpty
            manager.start(model, allowing: allowed)
            network.isExpensive = true
            manager.source = .mirror
            await waitUntil("从镜像站开始") { transport.starts.count == 2 }
            XCTAssertEqual(transport.starts[1], .init(id: model.id, url: mirrors[0], resumeData: nil, allowed: allowed))
            XCTAssertEqual(manager.blockedNetworks(of: model), MeteredNetwork.expensive.subtracting(allowed))
        }
    }

    /// 答应用流量时，界面写的是接着下还剩多少。原来的镜像不能用、要换一个从头下，这个答应就不算数了
    func testPermissionForTheRestDoesNotCoverStartingOver() async {
        manager.source = .mirror
        manager.start(model)
        await waitUntil("开始") { transport.starts.count == 1 }
        let data = resumeData(received: 900, from: mirrors[0])
        func pauseAt900() {
            manager.pause(model)
            transport.emit(.paused(id: model.id, resumeData: data))
            XCTAssertEqual(state, .paused(received: 900, total: 1000), "界面写还剩 100")
        }
        pauseAt900()
        network.isExpensive = true
        manager.start(model, allowing: .expensive)
        await waitUntil("接着下") { transport.starts.count == 2 }
        XCTAssertEqual(transport.starts[1], .init(id: model.id, url: mirrors[0], resumeData: data, allowed: .expensive))

        pauseAt900()
        asked.unusable = [mirrors[0]]
        manager.start(model, allowing: .expensive)
        await waitUntil("换一个镜像") { transport.starts.count == 3 }
        XCTAssertEqual(transport.starts[2], .init(id: model.id, url: mirrors[1], resumeData: nil, allowed: []))
        XCTAssertEqual(manager.blockedNetworks(of: model), .expensive, "停着等，可以再点「用流量继续」")
        XCTAssertEqual(state, .downloading(received: 0, total: 1000), "按整个文件的大小问")
    }

    /// 正在用流量接着下剩下的 100（共 1000）
    private func goOnWithDataFor100() async {
        let address = manager.source == .mirror ? mirrors[0] : model.downloadURL
        manager.start(model)
        await waitUntil("开始") { transport.starts.count == 1 }
        transport.emit(.progress(id: model.id, received: 900, total: 1000))
        network.isExpensive = true
        XCTAssertEqual(manager.remainingBytes(of: model), 100, "界面上写还剩这么多")
        manager.start(model, allowing: .expensive)
        transport.emit(.paused(id: model.id, resumeData: resumeData(received: 900, from: address)))
        await waitUntil("接着下") { transport.starts.count == 2 }
        XCTAssertEqual(transport.starts[1].allowed, .expensive)
        XCTAssertEqual(manager.blockedNetworks(of: model), [])
    }

    /// 停着等，写整个文件的大小；再答应一次就真的能下，不会又停下来
    private func expectAskingForTheWholeFile(_ what: String, line: UInt = #line) async {
        let count = transport.starts.count
        XCTAssertEqual(transport.starts.last?.allowed, [], what, line: line)
        XCTAssertNil(transport.starts.last?.resumeData, what, line: line)
        XCTAssertEqual(manager.blockedNetworks(of: model), .expensive, what, line: line)
        XCTAssertEqual(manager.remainingBytes(of: model), 1000, what, line: line)
        manager.start(model, allowing: .expensive)
        transport.emit(.paused(id: model.id, resumeData: nil))
        await waitUntil("再答应一次以后开始") { transport.starts.count == count + 1 }
        XCTAssertEqual(transport.starts.last?.allowed, .expensive, what, line: line)
        XCTAssertEqual(manager.blockedNetworks(of: model), [], what, line: line)
    }

    /// 用户自己换下载源也一样：新的源要从头下
    func testPermissionForTheRestDoesNotCoverAnotherSource() async {
        for from: DownloadSource in [.original, .mirror] {
            manager = makeManager()
            manager.source = from
            await goOnWithDataFor100()
            manager.source = from == .original ? .mirror : .original
            await waitUntil("从新的源开始") { transport.starts.count == 3 }
            await expectAskingForTheWholeFile("从 \(from) 换走")
        }
    }

    /// 刚开始就换源的，答应的本来就是整个文件，不用再问
    func testSwitchingTheSourceEarlyKeepsThePermission() async {
        for (received, allowed): (Int64, MeteredNetwork) in [(50, .expensive), (51, [])] {
            manager = makeManager()
            network.isExpensive = true
            manager.start(model, allowing: .expensive)
            transport.emit(.progress(id: model.id, received: received, total: 1000))
            manager.source = .mirror
            await waitUntil("从镜像站开始") { transport.starts.count == 2 }
            XCTAssertEqual(transport.starts[1].allowed, allowed, "已下 \(received)")
        }
    }

    /// 系统没给续传数据，只能从头下
    func testPermissionForTheRestNeedsResumeData() async {
        manager.start(model)
        transport.emit(.progress(id: model.id, received: 900, total: 1000))
        network.isExpensive = true
        manager.start(model, allowing: .expensive)
        transport.emit(.paused(id: model.id, resumeData: nil))
        await expectAskingForTheWholeFile("没有续传数据")
    }

    /// 传输层自己从头重下了（临时链接过期），或者服务器不认续传、进度倒退
    func testPermissionForTheRestEndsWhenTheDownloadStartsOver() async {
        await goOnWithDataFor100()
        transport.emit(.active(id: model.id, received: 0, total: 0, allowed: []))
        XCTAssertEqual(state, .downloading(received: 0, total: 1000))
        XCTAssertEqual(manager.blockedNetworks(of: model), .expensive)
        XCTAssertEqual(transport.pauses.count, 1, "传输层已经只用 Wi‑Fi 了，不用再停")
        manager.start(model, allowing: .expensive)
        XCTAssertEqual(manager.blockedNetworks(of: model), [])

        manager = makeManager()
        network.isExpensive = false
        await goOnWithDataFor100()
        transport.emit(.progress(id: model.id, received: 880, total: 1000))
        XCTAssertEqual(transport.pauses.count, 1, "系统自己重连，退回去一点点")
        transport.emit(.progress(id: model.id, received: 950, total: 1000))
        XCTAssertEqual(manager.blockedNetworks(of: model), [])
        transport.emit(.progress(id: model.id, received: 10, total: 1000))
        XCTAssertEqual(manager.blockedNetworks(of: model), .expensive)
        XCTAssertEqual(transport.pauses.count, 2, "停下来换成只用 Wi‑Fi 的任务")
        transport.emit(.progress(id: model.id, received: 12, total: 1000))
        XCTAssertEqual(transport.pauses.count, 2)
        transport.emit(.paused(id: model.id, resumeData: nil))
        await expectAskingForTheWholeFile("服务器从头给")
    }

    /// 正在停下来、准备改用流量时，传输层报告已经从头重下：刚答应的是剩下的那一截
    func testStartingOverWhileSwitchingToDataIsNoticed() async {
        manager.start(model)
        transport.emit(.progress(id: model.id, received: 900, total: 1000))
        network.isExpensive = true
        manager.start(model, allowing: .expensive)
        transport.emit(.active(id: model.id, received: 0, total: 0, allowed: []))
        transport.emit(.paused(id: model.id, resumeData: nil))
        await expectAskingForTheWholeFile("停下来的时候从头重下了")
    }

    /// 失败以后重试，进度还接得上：写的是还剩多少，换了镜像才按整个文件重新问
    func testRetryAfterFailureAsksForTheRest() async {
        manager.source = .mirror
        manager.start(model)
        await waitUntil("开始") { transport.starts.count == 1 }
        network.isExpensive = true
        let data = resumeData(received: 900, from: mirrors[0])
        transport.emit(.failed(id: model.id, failure: .network("网络连接中断"), resumeData: data))
        XCTAssertEqual(manager.remainingBytes(of: model), 100)
        manager.start(model, allowing: .expensive)
        await waitUntil("接着下") { transport.starts.count == 2 }
        XCTAssertEqual(transport.starts[1], .init(id: model.id, url: mirrors[0], resumeData: data, allowed: .expensive))

        transport.emit(.failed(id: model.id, failure: .network("网络连接中断"), resumeData: data))
        asked.unusable = [mirrors[0]]
        manager.start(model, allowing: .expensive)
        await waitUntil("换一个镜像") { transport.starts.count == 3 }
        XCTAssertEqual(transport.starts[2].url, mirrors[1])
        await expectAskingForTheWholeFile("原来的镜像连不上")
    }

    /// 点了暂停马上换源：之前的进度接不上，不能还写着
    func testSwitchingTheSourceWhilePausingShowsNoProgress() {
        manager.start(model)
        transport.emit(.progress(id: model.id, received: 900, total: 1000))
        manager.pause(model)
        manager.source = .mirror
        transport.emit(.paused(id: model.id, resumeData: resumeData(received: 900)))
        XCTAssertEqual(state, .paused(received: 0, total: 1000))
        XCTAssertEqual(manager.remainingBytes(of: model), 1000)
        manager.source = .original
        XCTAssertEqual(state, .paused(received: 900, total: 1000), "换回来又接得上")
    }

    /// 刚点了暂停、取消，传输层才报告从头重下：听用户的
    func testLateRestartDoesNotUndoPauseOrCancel() {
        manager.start(model)
        transport.emit(.progress(id: model.id, received: 900, total: 1000))
        manager.pause(model)
        transport.emit(.active(id: model.id, received: 0, total: 0, allowed: []))
        transport.emit(.paused(id: model.id, resumeData: resumeData(received: 20)))
        XCTAssertEqual(state, .paused(received: 20, total: 1000))

        manager.start(model)
        manager.cancel(model)
        let count = transport.cancels.count
        transport.emit(.active(id: model.id, received: 0, total: 0, allowed: []))
        XCTAssertEqual(state, .notDownloaded)
        XCTAssertEqual(transport.cancels.count, count + 1, "还在后台跑的也停掉")
    }

    func testAllowingDataWhileChoosingAMirror() async {
        manager.source = .mirror
        manager.start(model)
        network.isExpensive = true
        manager.start(model, allowing: .expensive)
        XCTAssertEqual(transport.pauses, [], "传输层还没有任务")
        await waitUntil("开始") { !transport.starts.isEmpty }
        XCTAssertEqual(transport.starts, [.init(id: model.id, url: mirrors[0], resumeData: nil, allowed: .expensive)])
    }

    // MARK: - 划掉 App 以后才送到的续传数据

    func testResumeDataDeliveredAfterReopeningIsKept() {
        let data = resumeData(received: 800)
        transport.emit(.failed(id: model.id, failure: .network("下载被系统中止了"), resumeData: data))
        transport.emit(.reconnected)
        XCTAssertEqual(state, .paused(received: 800, total: 1000))
        manager = makeManager()
        XCTAssertEqual(state, .paused(received: 800, total: 1000), "存到了磁盘上")
        manager.start(model)
        XCTAssertEqual(transport.starts.last?.resumeData, data)
    }

    func testLateFailureWithoutDataOrAfterCancellingChangesNothing() {
        transport.emit(.failed(id: model.id, failure: .network("下载被系统中止了"), resumeData: nil))
        XCTAssertEqual(state, .notDownloaded)
        manager.start(model)
        manager.cancel(model)
        transport.emit(.failed(id: model.id, failure: .network("下载被系统中止了"), resumeData: resumeData(received: 800)))
        XCTAssertEqual(state, .notDownloaded, "用户取消的，不要了")
    }

    // MARK: - 坏地址

    /// 传输层交来一个大小对、内容不对的文件，等核对出来
    private func deliverBadFile(source: URL? = nil) async throws {
        let file = root.appendingPathComponent("Staging/\(model.id).download")
        try Data(count: 1000).write(to: file)
        transport.emit(.finished(id: model.id, file: file, source: source))
        await waitUntil("核对完") { state == .failed(.checksumMismatch) }
    }

    func testMirrorThatServedABadFileIsTriedLast() async throws {
        manager.source = .mirror
        manager.start(model)
        await waitUntil("开始") { transport.starts.count == 1 }
        XCTAssertEqual(asked.all, [mirrors])
        try await deliverBadFile()
        XCTAssertTrue(manager.canStartAutomatically(model), "还有没出过错的镜像")
        manager.start(model)
        await waitUntil("重试") { transport.starts.count == 2 }
        XCTAssertEqual(asked.all.last, [mirrors[1], mirrors[0]], "出过错的排到最后")
        try await deliverBadFile()
        XCTAssertFalse(manager.canStartAutomatically(model), "两个镜像都给过坏文件")

        // 重新打开 App 也记得；换回原站可以再试；用户点重试照样试
        manager = makeManager()
        XCTAssertEqual(state, .failed(.checksumMismatch))
        XCTAssertTrue(manager.canStartAutomatically(model))
        manager.source = .mirror
        XCTAssertFalse(manager.canStartAutomatically(model))
        manager.start(model)
        await waitUntil("用户重试") { transport.starts.count == 1 }
        manager.cancel(model)
        XCTAssertTrue(manager.canStartAutomatically(model), "放弃以后从头来")
        XCTAssertEqual(makeManager().state(of: model), .notDownloaded)
    }

    /// App 被系统杀掉、下完才唤起来：地址由传输层告诉
    func testBadFileDeliveredAfterReopeningIsBlamedOnItsAddress() async throws {
        manager.source = .mirror
        try await deliverBadFile(source: mirrors[0])
        manager.start(model)
        await waitUntil("重试") { !transport.starts.isEmpty }
        XCTAssertEqual(asked.all.last, [mirrors[1], mirrors[0]])
    }

    /// 有地址给过坏文件时，重新打开 App 显示的是那次失败；随后送到的进度照样要留着
    func testResumeDataIsKeptNextToABadAddress() async throws {
        manager.source = .mirror
        manager.start(model)
        await waitUntil("开始") { transport.starts.count == 1 }
        try await deliverBadFile()
        manager.start(model)
        await waitUntil("换一个镜像") { transport.starts.count == 2 }

        manager = makeManager()
        manager.source = .mirror
        XCTAssertEqual(state, .failed(.checksumMismatch))
        let data = resumeData(received: 900, from: mirrors[1])
        transport.emit(.failed(id: model.id, failure: .network("下载被系统中止了"), resumeData: nil))
        XCTAssertEqual(state, .failed(.checksumMismatch))
        transport.emit(.failed(id: model.id, failure: .network("下载被系统中止了"), resumeData: data))
        XCTAssertEqual(state, .paused(received: 900, total: 1000))
        manager.start(model)
        await waitUntil("接着下") { !transport.starts.isEmpty }
        XCTAssertEqual(transport.starts, [.init(id: model.id, url: mirrors[1], resumeData: data, allowed: [])])
    }

    func testMirrorThatRefusedIsTriedLast() async {
        manager.source = .mirror
        manager.start(model)
        await waitUntil("开始") { transport.starts.count == 1 }
        transport.emit(.failed(id: model.id, failure: .http(503), resumeData: nil))
        XCTAssertTrue(manager.canStartAutomatically(model))
        manager.start(model)
        await waitUntil("重试") { transport.starts.count == 2 }
        XCTAssertEqual(asked.all.last, [mirrors[1], mirrors[0]])
    }

    func testWhichHTTPErrorsAreRepeatedAutomatically() {
        for (code, repeats) in [(404, false), (403, false), (410, false), (408, true), (429, true), (500, true), (503, true), (618, true)] {
            manager = makeManager()
            manager.start(model)
            transport.emit(.failed(id: model.id, failure: .http(code), resumeData: nil))
            XCTAssertEqual(manager.canStartAutomatically(model), repeats, "\(code)")
        }
        manager = makeManager()
        manager.start(model)
        transport.emit(.failed(id: model.id, failure: .network("连接超时"), resumeData: nil))
        XCTAssertTrue(manager.canStartAutomatically(model))
    }

    /// 换了下载源再换回来，坏地址还记着
    func testSwitchingTheSourceKeepsTheRecord() async throws {
        manager.start(model)
        try await deliverBadFile()
        manager.source = .mirror
        manager.start(model)
        await waitUntil("从镜像站开始") { transport.starts.count == 2 }
        manager.source = .original
        XCTAssertEqual(transport.starts.last?.url, model.downloadURL)
        XCTAssertFalse(manager.canStartAutomatically(model))
    }

    /// 写明哪边出的错、还能怎么办。失败以后换了下载源、重新打开了 App，说的还是出错的那边
    func testFailureTextNamesTheSideThatFailed() async throws {
        func text() throws -> String {
            var failure: DownloadFailure?
            if case .failed(let value) = state { failure = value }
            return manager.message(for: try XCTUnwrap(failure, "没有失败：\(state)"), of: model)
        }
        manager.start(model)
        try await deliverBadFile()
        let original = try text()
        XCTAssertFalse(original.contains("镜像站") || original.contains("原站"), original)
        manager.source = .mirror
        XCTAssertEqual(try text(), original, "还没有从镜像站下过")
        manager = makeManager()
        manager.source = .mirror
        XCTAssertEqual(try text(), original)

        manager.cancel(model)
        manager.start(model)
        await waitUntil("从镜像站开始") { !transport.starts.isEmpty }
        try await deliverBadFile()
        for _ in 0..<2 {
            XCTAssertEqual(try text(), "镜像站上的文件没有通过校验，已丢弃。请重试，或将下载源改为原站")
            manager.source = .original
            XCTAssertEqual(try text(), "镜像站上的文件没有通过校验，已丢弃。请重试", "已经改了")
            manager = makeManager()
            manager.source = .mirror
        }

        // 一个镜像都连不上
        asked.unusable = Set(mirrors)
        manager.cancel(model)
        manager.start(model)
        await waitUntil("失败") { !state.isRunning }
        XCTAssertEqual(try text(), "镜像站暂时不可用，请稍后重试，或将下载源改为原站")
        manager.source = .original
        XCTAssertEqual(try text(), "镜像站暂时不可用，请重试")

        for failure in [DownloadFailure.sizeMismatch(expected: 2, actual: 1), .http(502)] {
            XCTAssertTrue(failure.message(fromMirror: true, current: .mirror).contains("将下载源改为原站"))
            XCTAssertFalse(failure.message(fromMirror: false, current: .mirror).contains("镜像站"))
        }
        XCTAssertEqual(DownloadFailure.network("没有网络连接").message(fromMirror: true, current: .mirror), "没有网络连接",
                       "断网不是镜像站的问题")
    }

    // MARK: - 词库自动下载

    private let release = LexiconRelease(
        version: "2099.1.1", downloadURL: URL(string: "https://github.com/test/test/releases/download/v1/lexicon.bin.xz")!,
        bytes: 1000, sha256: String(repeating: "0", count: 64), installedBytes: 2000, installedSHA256: nil, sources: "测试")

    private func makeApp(_ monitor: NetworkMonitor, settings: SettingsStore? = nil,
                         chooseMirror: @escaping MirrorChooser = { urls, _ in .success(urls[0]) }) -> (AppModel, FakeDownloadTransport) {
        let lexiconTransport = FakeDownloadTransport()
        let lexicon = LexiconDownloadManager(
            catalog: [release], transport: lexiconTransport, directory: root.appendingPathComponent("Lexicon"),
            stagingDirectory: root.appendingPathComponent("LexiconStaging"), network: monitor,
            freeSpace: { 10_000_000_000 }, chooseMirror: chooseMirror)
        let app = AppModel(settings: settings ?? SettingsStore(initial: IMESettings(), persist: { _ in }),
                           downloads: manager, lexicon: lexicon, apple: .live(), keyboard: KeyboardInstallMonitor(), network: monitor)
        return (app, lexiconTransport)
    }

    /// 真实的网络状态要过一会儿才到。到之前不能当成 Wi‑Fi 自动开始；到了以后不用等下次打开 App
    func testNothingStartsBeforeTheNetworkIsKnown() {
        let monitor = NetworkMonitor()
        XCTAssertFalse(monitor.isConnected)
        let (app, lexiconTransport) = makeApp(monitor)
        lexiconTransport.emit(.reconnected)
        app.ensureLexicon()
        XCTAssertEqual(lexiconTransport.starts, [])
        monitor.simulatePathChange(isExpensive: true, isConnected: true)
        XCTAssertEqual(lexiconTransport.starts, [], "第一次报来的是蜂窝网络")
        monitor.simulatePathChange(isExpensive: false, isConnected: true)
        XCTAssertEqual(lexiconTransport.starts.map(\.allowed), [[]], "自动开始的只用 Wi‑Fi")
    }

    func testLowDataModeStartsNothingByItself() {
        let monitor = NetworkMonitor(forceConstrained: true)
        let (app, lexiconTransport) = makeApp(monitor)
        lexiconTransport.emit(.reconnected)
        app.ensureLexicon()
        XCTAssertEqual(lexiconTransport.starts, [])
        monitor.simulatePathChange(isExpensive: false, isConnected: true)
        XCTAssertEqual(lexiconTransport.starts.count, 1, "关掉低数据模式就开始")
        monitor.simulatePathChange(isExpensive: false, isConnected: true, isConstrained: true)
        XCTAssertEqual(app.lexicon.blockedNetworks(of: release), .constrained)
    }

    /// 打开 App、回到前台时会再试词库。内容不对的文件再下一遍还是不对，不能每次都整包重下
    func testLexiconWithABadFileIsNotDownloadedAgainAndAgain() async throws {
        let settings = SettingsStore(initial: IMESettings(), persist: { _ in })
        var (app, lexiconTransport) = makeApp(NetworkMonitor(forceWiFi: true), settings: settings)
        func deliverBadFile() async throws {
            let file = root.appendingPathComponent("LexiconStaging/\(release.id).download")
            try Data(count: 1000).write(to: file)
            lexiconTransport.emit(.finished(id: release.id, file: file))
            await waitUntil("核对完") { app.lexicon.state(of: release) == .failed(.checksumMismatch) }
        }
        lexiconTransport.emit(.reconnected)
        app.ensureLexicon()
        XCTAssertEqual(lexiconTransport.starts.count, 1)
        try await deliverBadFile()
        for _ in 0..<3 { app.ensureLexicon() }
        XCTAssertEqual(lexiconTransport.starts.count, 1, "同一个地址不再自动下")

        (app, lexiconTransport) = makeApp(NetworkMonitor(forceWiFi: true), settings: settings)
        lexiconTransport.emit(.reconnected)
        app.ensureLexicon()
        XCTAssertEqual(lexiconTransport.starts.count, 0, "重新打开 App 也一样")
        XCTAssertEqual(app.lexicon.state(of: release), .failed(.checksumMismatch), "界面上看得到原因")
        app.lexicon.start(release)
        XCTAssertEqual(lexiconTransport.starts.count, 1, "用户点重试照样下")
        try await deliverBadFile()

        // 换成镜像站：两个镜像各试一次，都不对就停
        settings.update { $0.downloadSource = .mirror }
        for number in 2...3 {
            await waitUntil("从镜像站下") { lexiconTransport.starts.count == number }
            try await deliverBadFile()
            for _ in 0..<3 { app.ensureLexicon() }
        }
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(lexiconTransport.starts.count, 3)
        XCTAssertEqual(Set(lexiconTransport.starts.map(\.url)).count, 3)
    }

    /// 一个镜像给过坏文件，另一个连不上：自动下载不回头再用坏的那个
    func testLexiconIsNotRepeatedFromABadMirrorWhileTheOtherIsDown() async throws {
        let settings = SettingsStore(initial: IMESettings(), persist: { _ in })
        settings.update { $0.downloadSource = .mirror }
        let bad = DownloadMirror.urls(for: release.downloadURL)[0]
        let (app, lexiconTransport) = makeApp(NetworkMonitor(forceWiFi: true), settings: settings) { urls, _ in
            urls.contains(bad) ? .success(bad) : .failure(.noMirror)
        }
        lexiconTransport.emit(.reconnected)
        app.ensureLexicon()
        await waitUntil("开始") { lexiconTransport.starts.count == 1 }
        let file = root.appendingPathComponent("LexiconStaging/\(release.id).download")
        try Data(count: 1000).write(to: file)
        lexiconTransport.emit(.finished(id: release.id, file: file))
        await waitUntil("核对完") { app.lexicon.state(of: release) == .failed(.checksumMismatch) }
        for _ in 0..<3 {
            app.ensureLexicon()
            await waitUntil("挑完地址") { !app.lexicon.state(of: release).isRunning }
        }
        XCTAssertEqual(lexiconTransport.starts.map(\.url), [bad])
        app.lexicon.start(release)
        await waitUntil("用户点重试照样下") { lexiconTransport.starts.count == 2 }
    }

    /// 暂时的失败照旧自动再试
    func testLexiconIsRetriedAfterATemporaryFailure() {
        let (app, lexiconTransport) = makeApp(NetworkMonitor(forceWiFi: true))
        lexiconTransport.emit(.reconnected)
        app.ensureLexicon()
        lexiconTransport.emit(.failed(id: release.id, failure: .network("连接超时"), resumeData: nil))
        app.ensureLexicon()
        XCTAssertEqual(lexiconTransport.starts.count, 2)
        lexiconTransport.emit(.failed(id: release.id, failure: .http(404), resumeData: nil))
        app.ensureLexicon()
        XCTAssertEqual(lexiconTransport.starts.count, 2, "没有这个文件，这次运行里不再自动问")
    }

    /// 存不下来的也不反复整包重下
    func testLexiconThatCannotBeSavedIsNotRetriedAutomatically() {
        let (app, lexiconTransport) = makeApp(NetworkMonitor(forceWiFi: true))
        lexiconTransport.emit(.reconnected)
        app.ensureLexicon()
        lexiconTransport.emit(.failed(id: release.id, failure: .storage("磁盘错误"), resumeData: nil))
        app.ensureLexicon()
        XCTAssertEqual(lexiconTransport.starts.count, 1)
    }
}
