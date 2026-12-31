import Foundation

/// 用 URLSession 后台会话下载：App 退到后台或被系统杀掉，下载照样继续，
/// 下完后系统再把 App 唤起来交付结果。
///
/// 任务用 taskDescription 记模型 id 和用户答应过的网络（TaskLabel）。下好的文件在 didFinishDownloadingTo 返回前就会被系统删掉，
/// 所以当场挪到暂存目录（同一个磁盘，是改名，不是复制）。
final class BackgroundDownloadTransport: NSObject, DownloadTransport, URLSessionDownloadDelegate, @unchecked Sendable {
    static let sessionIdentifier = "com.zengji.aipinyin.model-download"
    /// 词库用另一条后台会话：两个下载管理器各接一个传输层的事件
    static let lexiconSessionIdentifier = "com.zengji.aipinyin.lexicon-download"
    /// 本地语音模型用独立后台会话与暂存目录，互不干扰
    static let voiceASRSessionIdentifier = "com.zengji.aipinyin.voice-asr-download"

    /// 下模型用的实例。暂存目录在 App 自己的容器里，键盘看不到。
    static let shared = make(identifier: sessionIdentifier, stagingDirectory: stagingDirectory)
    /// 下词库用的实例
    static let lexicon = make(identifier: lexiconSessionIdentifier, stagingDirectory: lexiconStagingDirectory)
    /// 下本地语音模型用的实例
    static let voiceASR = make(identifier: voiceASRSessionIdentifier, stagingDirectory: voiceASRStagingDirectory)

    static var stagingDirectory: URL {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("ModelDownloads", isDirectory: true)
    }

    static var lexiconStagingDirectory: URL {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("LexiconDownloads", isDirectory: true)
    }

    static var voiceASRStagingDirectory: URL {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("VoiceASRDownloads", isDirectory: true)
    }

    /// 按会话标识找实例（AppDelegate 收到系统唤起时用）
    static func instance(for identifier: String) -> BackgroundDownloadTransport? {
        switch identifier {
        case sessionIdentifier: return shared
        case lexiconSessionIdentifier: return lexicon
        case voiceASRSessionIdentifier: return voiceASR
        default: return nil
        }
    }

    private static func make(identifier: String, stagingDirectory: URL) -> BackgroundDownloadTransport {
        let config = URLSessionConfiguration.background(withIdentifier: identifier)
        config.sessionSendsLaunchEvents = true
        config.isDiscretionary = false
        return BackgroundDownloadTransport(configuration: config, stagingDirectory: stagingDirectory)
    }

    var onEvent: ((DownloadEvent) -> Void)? {
        didSet { flushPending() }
    }

    private enum Intent { case pause, cancel }

    private let configuration: URLSessionConfiguration
    private let stagingDirectory: URL
    private let queue: OperationQueue
    /// 不是 private：测试要在同一条会话里放一个旧版本留下的任务
    private(set) lazy var session = URLSession(configuration: configuration, delegate: self, delegateQueue: queue)

    private let lock = NSLock()
    private var tasks: [String: URLSessionDownloadTask] = [:]
    /// 每个 id 最近一次开始（或重新接上）的任务编号。任务结束后也留着：更早的任务迟到的回调据此认出来、丢掉
    private var latestTaskIDs: [String: Int] = [:]
    private var intents: [String: Intent] = [:]
    /// 这次 start 之后已经自动从头重下过一次的 id
    private var restarted: Set<String> = []
    /// 从头开始、还没收到过文件内容的 id
    private var untouched: Set<String> = []
    private var lastProgress: [String: Date] = [:]
    private var pendingEvents: [DownloadEvent] = []
    private var backgroundCompletion: (() -> Void)?

    init(configuration: URLSessionConfiguration, stagingDirectory: URL) {
        self.configuration = configuration
        self.stagingDirectory = stagingDirectory
        let queue = OperationQueue()
        queue.maxConcurrentOperationCount = 1
        queue.name = "com.zengji.aipinyin.download-delegate"
        self.queue = queue
        super.init()
        try? FileManager.default.createDirectory(at: stagingDirectory, withIntermediateDirectories: true)
    }

    // MARK: - DownloadTransport

    func start(id: String, url: URL, resumeData: Data?, allowing: MeteredNetwork = []) {
        locked { _ = restarted.remove(id) }
        begin(id: id, url: url, resumeData: resumeData, allowing: allowing)
    }

    @discardableResult
    private func begin(id: String, url: URL, resumeData: Data?, allowing: MeteredNetwork) -> URLSessionDownloadTask {
        let task = resumeData.flatMap { resumedTask($0, allowing: allowing) }
            ?? session.downloadTask(with: URLRequest(url: url, allowing: allowing))
        task.taskDescription = TaskLabel(id: id, allowed: allowing).text
        locked {
            tasks[id] = task
            latestTaskIDs[id] = task.taskIdentifier
            intents[id] = nil
            lastProgress[id] = nil
            if resumeData == nil { untouched.insert(id) } else { untouched.remove(id) }
        }
        task.resume()
        return task
    }

    /// 用续传数据建任务。续传数据的格式没有公开，改写不了时看它原来的限制和这次要的是不是一样；
    /// 不一样就不用它、从头下，不能因此用了没问过用户的流量
    private func resumedTask(_ data: Data, allowing: MeteredNetwork) -> URLSessionDownloadTask? {
        let task = session.downloadTask(withResumeData: ResumeInfo.startingFromOriginalURL(data, allowing: allowing) ?? data)
        if let request = task.originalRequest, request.allowedMeteredNetworks == allowing { return task }
        task.cancel()
        return nil
    }

    /// 服务器拒绝的如果是跳转后的临时链接（系统在后台自己重连时链接已经过期），固定地址还是好的：从头重下，不报失败。
    /// 每次 start 只自动重来一次，免得服务器一直拒绝时反复下载；用户正好点了暂停或取消就不重来。
    /// 已经下过一部分的，用户答应用流量时看到的是还剩多少，要重新下整个文件就不算数了，先只用 Wi‑Fi。
    /// App 可能没开着，管理器管不到，所以在这里定
    private func restartFromOriginalURL(_ task: URLSessionDownloadTask, label: TaskLabel, response: HTTPURLResponse) -> Bool {
        let id = label.id
        guard let original = task.originalRequest?.url, response.url != original,
              locked({ intents[id] == nil && restarted.insert(id).inserted }) else { return false }
        let allowed = locked { untouched.contains(id) } ? label.allowed ?? [] : []
        let fresh = begin(id: id, url: original, resumeData: nil, allowing: allowed)
        // App 刚被系统唤起时管理器还不知道有这个任务，告诉它正在下，免得它再开始一个
        emit(.active(id: id, received: 0, total: 0, allowed: allowed), from: fresh)
        return true
    }

    func pause(id: String) {
        guard let task = locked({ tasks[id] }) else {
            emit(.paused(id: id, resumeData: nil))
            return
        }
        locked { intents[id] = .pause }
        task.cancel(byProducingResumeData: { [weak self] data in
            self?.emit(.paused(id: id, resumeData: data), from: task)
        })
    }

    func cancel(id: String) {
        locked { intents[id] = .cancel }
        locked({ tasks[id] })?.cancel()
        locked { tasks[id] = nil }
        try? FileManager.default.removeItem(at: stagedURL(id))
    }

    func reconnect() {
        session.getAllTasks { [weak self] all in
            guard let self else { return }
            let converting = DispatchGroup()
            for case let task as URLSessionDownloadTask in all {
                guard let label = TaskLabel(task), task.state == .running || task.state == .suspended else { continue }
                self.locked {
                    self.tasks[label.id] = task
                    self.latestTaskIDs[label.id] = task.taskIdentifier
                }
                guard let allowed = label.allowed else {
                    self.limitToWiFi(task, id: label.id, group: converting)
                    continue
                }
                if task.state == .suspended { task.resume() }
                self.emit(.active(id: label.id, received: task.countOfBytesReceived,
                                  total: task.countOfBytesExpectedToReceive, allowed: allowed))
            }
            // 和 .active 走同一条主线程队列，排在它们后面
            converting.notify(queue: .main) { self.emit(.reconnected) }
        }
    }

    /// 1.6.0 和更早的版本开始的任务什么网络都能用，也没有记用户答应过没有：按没问过处理，
    /// 停下来换成只用 Wi‑Fi 的任务，从断点接着下。用户要用流量，在界面上再点一次。
    /// 换好了才报 .active，这期间管理器还不知道有它，不会来暂停、取消
    private func limitToWiFi(_ task: URLSessionDownloadTask, id: String, group: DispatchGroup) {
        guard let url = task.originalRequest?.url else { return }
        let received = task.countOfBytesReceived
        let total = task.countOfBytesExpectedToReceive
        locked { intents[id] = .pause }
        group.enter()
        task.cancel(byProducingResumeData: { [weak self] data in
            defer { group.leave() }
            // 正好在这时下完了，或者用户已经重新开始了：不用换
            guard let self, self.locked({ self.tasks[id] === task }) else { return }
            let fresh = self.begin(id: id, url: url, resumeData: data, allowing: [])
            self.emit(.active(id: id, received: data == nil ? 0 : received, total: total), from: fresh)
        })
    }

    /// AppDelegate 收到系统唤起时调用：事件处理完再通知系统
    func setBackgroundCompletionHandler(_ handler: @escaping () -> Void) {
        locked { backgroundCompletion = handler }
        _ = session // 重新建立会话，系统才会把积压的事件发过来
    }

    // MARK: - URLSessionDownloadDelegate

    func urlSession(_ session: URLSession, downloadTask: URLSessionDownloadTask,
                    didWriteData bytesWritten: Int64, totalBytesWritten: Int64,
                    totalBytesExpectedToWrite: Int64) {
        guard let id = TaskLabel(downloadTask)?.id, !isSuperseded(downloadTask, id: id) else { return }
        // 被拒绝时服务器附带的说明文字，不是文件的内容
        if let http = downloadTask.response as? HTTPURLResponse, !(200..<300).contains(http.statusCode) { return }
        // 进度回调很密，界面不需要这么多，每 0.25 秒上报一次
        let now = Date()
        let skip: Bool = locked {
            untouched.remove(id)
            if let last = lastProgress[id], now.timeIntervalSince(last) < 0.25 { return true }
            lastProgress[id] = now
            return false
        }
        if skip { return }
        emit(.progress(id: id, received: totalBytesWritten, total: totalBytesExpectedToWrite), from: downloadTask)
    }

    func urlSession(_ session: URLSession, downloadTask: URLSessionDownloadTask, didFinishDownloadingTo location: URL) {
        guard let label = TaskLabel(downloadTask) else { return }
        let id = label.id
        // 同一个 id 已经换了新任务：旧任务迟到的结果不要（新任务会自己下完）。判断和改记录在同一把锁里，
        // 免得这中间主线程刚开始的新任务被当成这个任务清掉
        let superseded: Bool = locked {
            if let latest = latestTaskIDs[id], latest != downloadTask.taskIdentifier { return true }
            if tasks[id] === downloadTask { tasks[id] = nil }
            return false
        }
        if superseded { return }
        if let http = downloadTask.response as? HTTPURLResponse, !(200..<300).contains(http.statusCode) {
            if restartFromOriginalURL(downloadTask, label: label, response: http) { return }
            emit(.failed(id: id, failure: .http(http.statusCode), resumeData: nil), from: downloadTask)
            return
        }
        let target = stagedURL(id)
        do {
            try? FileManager.default.removeItem(at: target)
            try FileManager.default.moveItem(at: location, to: target)
            emit(.finished(id: id, file: target, source: downloadTask.originalRequest?.url), from: downloadTask)
        } catch {
            emit(.failed(id: id, failure: .storage(error.localizedDescription), resumeData: nil), from: downloadTask)
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let error, let id = TaskLabel(task)?.id else { return }
        // 三件事在同一把锁里做完，免得中间主线程开始了新任务（start 会清掉暂停 / 取消记录）：
        // 1. 同一个 id 已经换了新任务：旧任务的结果不算数，也不能动新任务的暂停 / 取消记录；
        // 2. 我们自己暂停 / 取消的不当失败（暂停的结果走 pause 的回调）；
        // 3. 其余的（包括系统取消的：关掉了「后台 App 刷新」、系统资源不够）报失败，不然状态一直停在下载中
        let reportsFailure: Bool = locked {
            if let latest = latestTaskIDs[id], latest != task.taskIdentifier { return false }
            let intent = intents[id]
            intents[id] = nil
            if intent != nil { return false }
            if tasks[id] === task { tasks[id] = nil }
            return true
        }
        guard reportsFailure else { return }
        let nsError = error as NSError
        let data = nsError.userInfo[NSURLSessionDownloadTaskResumeData] as? Data
        emit(.failed(id: id, failure: .network(Self.describe(nsError)), resumeData: data), from: task)
    }

    func urlSessionDidFinishEvents(forBackgroundURLSession session: URLSession) {
        let handler: (() -> Void)? = locked {
            let value = backgroundCompletion
            backgroundCompletion = nil
            return value
        }
        DispatchQueue.main.async { handler?() }
    }

    // MARK: - 内部

    static func describe(_ error: NSError) -> String {
        guard error.domain == NSURLErrorDomain else { return "下载出错了（\(error.localizedDescription)）" }
        switch error.code {
        case NSURLErrorNotConnectedToInternet: return "没有网络连接"
        case NSURLErrorTimedOut: return "连接超时"
        case NSURLErrorNetworkConnectionLost: return "网络连接中断"
        case NSURLErrorCannotFindHost, NSURLErrorCannotConnectToHost, NSURLErrorDNSLookupFailed:
            return "连不上下载服务器"
        case NSURLErrorInternationalRoamingOff, NSURLErrorDataNotAllowed:
            return "当前网络不允许下载（蜂窝数据或漫游被关闭）"
        case NSURLErrorCancelled:
            return "下载被系统中止了（比如关掉了「后台 App 刷新」），请重试"
        default: return "下载出错了（错误码 \(error.code)）"
        }
    }

    /// 同一个 id 后来又开始了别的任务（重新下载、继续下载）：这个任务的回调迟到了，不再算数。
    /// App 重新启动后系统补发的、本次运行里还没见过的任务的回调照常处理
    private func isSuperseded(_ task: URLSessionTask, id: String) -> Bool {
        isSuperseded(taskID: task.taskIdentifier, id: id)
    }

    private func isSuperseded(taskID: Int, id: String) -> Bool {
        locked {
            guard let latest = latestTaskIDs[id] else { return false }
            return latest != taskID
        }
    }

    private func stagedURL(_ id: String) -> URL {
        stagingDirectory.appendingPathComponent("\(id).download")
    }

    /// 事件一律回到主线程；管理器还没接上时先存着。
    /// from：发出事件的任务。送到主线程时再看一次它是不是还是这个 id 最新的任务：这期间主线程上可能已经
    /// 开始了新任务（start 也在主线程上调用），比如 App 重新打开后系统补发的旧任务的失败，
    /// 不能把正在下的新任务标成失败
    private func emit(_ event: DownloadEvent, from task: URLSessionTask? = nil) {
        let taskID = task?.taskIdentifier
        DispatchQueue.main.async { [self] in
            if let taskID, let id = event.downloadID, isSuperseded(taskID: taskID, id: id) { return }
            if let onEvent {
                onEvent(event)
            } else {
                pendingEvents.append(event)
            }
        }
    }

    private func flushPending() {
        guard onEvent != nil else { return }
        DispatchQueue.main.async { [self] in
            let events = pendingEvents
            pendingEvents = []
            for event in events { onEvent?(event) }
        }
    }

    @discardableResult
    private func locked<T>(_ body: () -> T) -> T {
        lock.lock()
        defer { lock.unlock() }
        return body()
    }
}

/// 任务上的标签：<id>#<用户答应过的网络>。跟着任务存在系统那边，App 退出、重新打开都还在。
/// 没有 # 的是 1.6.0 和更早的版本开始的，不知道用户答应过没有（allowed 为 nil）
struct TaskLabel: Equatable {
    let id: String
    let allowed: MeteredNetwork?

    init(id: String, allowed: MeteredNetwork?) {
        self.id = id
        self.allowed = allowed
    }

    init?(_ task: URLSessionTask) {
        guard let text = task.taskDescription else { return nil }
        self.init(text)
    }

    init(_ text: String) {
        if let mark = text.lastIndex(of: "#"), let value = Int(text[text.index(after: mark)...]) {
            self.init(id: String(text[..<mark]), allowed: MeteredNetwork(rawValue: value))
        } else {
            self.init(id: text, allowed: nil)
        }
    }

    var text: String { allowed.map { "\(id)#\($0.rawValue)" } ?? id }
}
