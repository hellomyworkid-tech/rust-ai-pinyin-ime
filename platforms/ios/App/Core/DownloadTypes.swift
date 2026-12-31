import Foundation

/// 字节数的显示（统一用十进制单位，和系统「存储空间」里的写法一致）
enum ByteFormat {
    static func string(_ bytes: Int64) -> String {
        ByteCountFormatter.string(fromByteCount: bytes, countStyle: .file)
    }

    /// 精确字节数，如「396,705,472 字节」
    static func exact(_ bytes: Int64) -> String {
        bytes.formatted(.number.grouping(.automatic)) + " 字节"
    }
}

/// 下载管理器（DownloadManager）能处理的文件：本地模型、完整词库
protocol DownloadableFile: Identifiable, Equatable where ID == String {
    /// 原站上的地址（镜像站上的见 DownloadMirror）
    var downloadURL: URL { get }
    /// 下载的字节数（压缩包的大小）
    var bytes: Int64 { get }
    /// 下载文件的 SHA-256（十六进制小写）；nil 表示不核对
    var sha256: String? { get }
    /// 装好后的文件名（键盘读的就是它）
    var fileName: String { get }
    /// 装好后的字节数（不压缩时等于 bytes）
    var installedBytes: Int64 { get }
    /// 解压后的 SHA-256；不压缩或不核对时为 nil
    var installedSHA256: String? { get }
    /// 下载的是 xz 压缩包：核对后先解压再装
    var isXZCompressed: Bool { get }
    /// 目录里有同一项以前版本的文件。这一版装好之前继续用它
    func hasEarlierFile(in directory: URL) -> Bool
    func removeEarlierFiles(in directory: URL)
}

extension DownloadableFile {
    /// 解压要另外占的空间（下载的压缩包和解出来的文件会同时在盘上）
    var expansionBytes: Int64 { isXZCompressed ? installedBytes : 0 }

    func hasEarlierFile(in directory: URL) -> Bool { false }
    func removeEarlierFiles(in directory: URL) {}
}

extension LocalModel: DownloadableFile {
    var installedBytes: Int64 { bytes }
    var installedSHA256: String? { nil }
    var isXZCompressed: Bool { false }

    func hasEarlierFile(in directory: URL) -> Bool { earlierURL(in: directory) != nil }

    /// 键盘若还映射着旧文件，删掉名字不影响它，下次出现时换新的
    func removeEarlierFiles(in directory: URL) {
        for file in earlierFiles {
            try? FileManager.default.removeItem(at: directory.appendingPathComponent(file.fileName))
        }
    }
}

extension VoiceASRModel: DownloadableFile {
    var installedBytes: Int64 { bytes }
    var installedSHA256: String? { nil }
    var isXZCompressed: Bool { false }
}

extension LexiconRelease: DownloadableFile {
    var isXZCompressed: Bool { true }
}

/// 一个模型（或词库）当前的下载状态
enum ModelDownloadState: Equatable {
    case notDownloaded
    case downloading(received: Int64, total: Int64)
    /// 暂停。received 为 0 表示不知道已下了多少
    case paused(received: Int64, total: Int64)
    /// 下完了，正在核对大小和 SHA-256、移到键盘能读到的位置
    /// （也可能是启动时接手的、上次没核对完的文件）
    case finishing
    case downloaded
    case failed(DownloadFailure)

    /// 不用用户再做什么，自己会下完、装好
    var isRunning: Bool {
        switch self {
        case .downloading, .finishing: return true
        default: return false
        }
    }
}

enum DownloadFailure: Equatable {
    case network(String)
    /// 一个能用的镜像地址都没有
    case mirrorUnavailable
    case http(Int)
    case sizeMismatch(expected: Int64, actual: Int64)
    /// 大小对，但内容的 SHA-256 与目录里写的不同（传输中损坏，或服务器上的文件换了）
    case checksumMismatch
    case insufficientSpace(needed: Int64, available: Int64)
    case storage(String)

    /// 给用户看的原因。从镜像站下的文件不对或被拒绝时，换回原站就能解决，要说出来；已经换回去了就只说重试
    func message(fromMirror: Bool, current source: DownloadSource) -> String {
        if fromMirror {
            let wayOut = source == .mirror ? "请重试，或将下载源改为原站" : "请重试"
            switch self {
            case .http(let code):
                return "镜像站返回了错误（\(code)），\(wayOut)"
            case .sizeMismatch(let expected, let actual):
                return "镜像站上的文件大小不对（应为 \(ByteFormat.exact(expected))，实际 \(ByteFormat.exact(actual))），已丢弃。\(wayOut)"
            case .checksumMismatch:
                return "镜像站上的文件没有通过校验，已丢弃。\(wayOut)"
            default:
                break
            }
        }
        switch self {
        case .network(let text):
            return text
        case .mirrorUnavailable:
            return source == .mirror ? DownloadMirror.Unavailable.noMirror.message : "镜像站暂时不可用，请重试"
        case .http(let code):
            return "服务器返回了错误（\(code)），请稍后再试"
        case .sizeMismatch(let expected, let actual):
            // 差得很少时换算成 MB 会显示成一样的数，所以直接写字节数
            return "下载的文件大小不对（应为 \(ByteFormat.exact(expected))，实际 \(ByteFormat.exact(actual))），已丢弃，请重新下载"
        case .checksumMismatch:
            return "下载的文件没有通过校验（内容和官方发布的不一致），已丢弃，请重新下载"
        case .insufficientSpace(let needed, let available):
            return "存储空间不足：需要约 \(ByteFormat.string(needed))，目前只剩 \(ByteFormat.string(available))"
        case .storage(let text):
            return "保存文件失败：\(text)"
        }
    }
}

/// 传输层上报的事件。回调一律在主线程。
enum DownloadEvent {
    /// 下载进度。total 为 -1 表示服务器没给长度
    case progress(id: String, received: Int64, total: Int64)
    /// 重新连上了还在后台跑的任务（App 被系统杀掉又重新打开之后）。allowed 是开始时用户答应过的网络
    case active(id: String, received: Int64, total: Int64, allowed: MeteredNetwork = [])
    /// 下载完成。file 已经被传输层放到 App 自己的暂存目录，由管理器校验后挪走；source 是从哪个地址下的
    case finished(id: String, file: URL, source: URL? = nil)
    case failed(id: String, failure: DownloadFailure, resumeData: Data?)
    /// 暂停完成。resumeData 为 nil 表示服务器不支持续传，继续时要从头下
    case paused(id: String, resumeData: Data?)
    /// reconnect() 查完了：还在后台跑的任务都已经报过 .active（排在它们后面送到）
    case reconnected
}

extension DownloadEvent {
    /// 事件属于哪一项下载；.reconnected 不属于任何一项
    var downloadID: String? {
        switch self {
        case .progress(let id, _, _), .active(let id, _, _, _), .finished(let id, _, _),
             .failed(let id, _, _), .paused(let id, _):
            return id
        case .reconnected:
            return nil
        }
    }
}

/// 真正干活的下载通道。生产环境是后台 URLSession，测试里换成假的。
protocol DownloadTransport: AnyObject {
    var onEvent: ((DownloadEvent) -> Void)? { get set }
    /// allowing：除了 Wi‑Fi，用户还答应了用哪些网络。别的网络上不下，等有了合适的网络系统自己接着下
    func start(id: String, url: URL, resumeData: Data?, allowing: MeteredNetwork)
    /// 暂停；完成后发 .paused
    func pause(id: String)
    /// 取消，不发事件
    func cancel(id: String)
    /// 查询还在后台跑的任务，对每个发 .active，查完发 .reconnected
    func reconnect()
}

/// 开始下载前的检查结果
enum DownloadPreflight: Equatable {
    case ok
    case insufficientSpace(needed: Int64, available: Int64)
    /// 当前是蜂窝网络、个人热点，或者开了低数据模式，要先让用户确认
    case metered(MeteredNetwork)
}

/// 要先问过用户才能用来下载的网络。每次下载都带着用户答应过的几种，空的就是只用 Wi‑Fi：
/// 开始时在 Wi‑Fi 上、没有问过，中途换成这些网络就得停下来等，不能接着用
struct MeteredNetwork: OptionSet, Hashable {
    let rawValue: Int
    /// 按流量计费：蜂窝网络、个人热点
    static let expensive = MeteredNetwork(rawValue: 1)
    /// 打开了「低数据模式」（蜂窝网络和 Wi‑Fi 都可以开）
    static let constrained = MeteredNetwork(rawValue: 2)
}

extension URLRequest {
    /// 限制写在每个请求上，不写在会话配置里：同一条后台会话里，有的下载用户答应过用流量，有的没有
    init(url: URL, allowing: MeteredNetwork) {
        self.init(url: url)
        allowedMeteredNetworks = allowing
    }

    var allowedMeteredNetworks: MeteredNetwork {
        get {
            var allowed: MeteredNetwork = []
            if allowsExpensiveNetworkAccess { allowed.insert(.expensive) }
            if allowsConstrainedNetworkAccess { allowed.insert(.constrained) }
            return allowed
        }
        set {
            allowsExpensiveNetworkAccess = newValue.contains(.expensive)
            allowsConstrainedNetworkAccess = newValue.contains(.constrained)
        }
    }
}

/// 当前网络是否按流量计费（蜂窝网络、个人热点）、是否开了低数据模式
@MainActor
protocol NetworkConditions: AnyObject {
    var isExpensive: Bool { get }
    var isConstrained: Bool { get }
}

extension NetworkConditions {
    /// 当前网络属于哪几种要先问用户的；空的表示可以直接下
    var metered: MeteredNetwork {
        var network: MeteredNetwork = []
        if isExpensive { network.insert(.expensive) }
        if isConstrained { network.insert(.constrained) }
        return network
    }
}

/// 下载续传数据（URLSession 给的一段不透明数据）里能读出、能改的信息。格式没有公开：读不懂就返回 nil，下载照常进行
enum ResumeInfo {
    /// 系统把字段字典归档在这个键下面（就是这串字，不是常量 NSKeyedArchiveRootObjectKey 的值）
    private static let archiveKey = "NSKeyedArchiveRootObjectKey"

    /// 已经下了多少字节；读不出来返回 nil
    static func bytesReceived(in data: Data) -> Int64? {
        (fields(in: data)?["NSURLSessionResumeBytesReceived"] as? NSNumber)?.int64Value
    }

    /// 当初是从哪个地址开始下的（跳转之前的固定地址）；读不出来返回 nil。
    /// 续传只能回到同一个站：换了下载源，之前的续传数据就用不上了
    static func originalURL(in data: Data) -> URL? {
        fields(in: data).flatMap(originalRequest)?.url
    }

    private static func originalRequest(_ fields: [String: Any]) -> URLRequest? {
        guard let request = fields["NSURLSessionResumeOriginalRequest"] as? Data,
              let unarchiver = try? NSKeyedUnarchiver(forReadingFrom: request) else { return nil }
        let decoded = try? unarchiver.decodeTopLevelObject(of: [NSURLRequest.self], forKey: archiveKey)
        return (decoded as? NSURLRequest) as URLRequest?
    }

    private static func archive(_ object: Any) -> Data {
        let archiver = NSKeyedArchiver(requiringSecureCoding: true)
        archiver.encode(object, forKey: archiveKey)
        archiver.finishEncoding()
        return archiver.encodedData
    }

    /// 让续传从固定地址重新开始，而不是从跳转后的临时链接开始。
    ///
    /// GitHub 和 Hugging Face 的固定地址会跳转到带有效期的链接（实测 30 分钟和 1 小时），系统记下的「当前请求」
    /// 就是它：过了有效期再续传会被拒绝（GitHub 返回 618 jwt:expired），已经下的全部作废。
    /// 换回「原始请求」后，系统先去固定地址拿新链接，再带着 Range / If-Range 从断点接着下。
    ///
    /// 能用哪些网络也记在这两个请求里，续传的任务照着它们来，不看新的设置：按这次用户答应的改写，
    /// 不然当初在 Wi‑Fi 上开始的，用户答应用流量以后仍然不走；反过来也一样。
    static func startingFromOriginalURL(_ data: Data, allowing: MeteredNetwork = []) -> Data? {
        guard var fields = fields(in: data), var request = originalRequest(fields) else { return nil }
        request.allowedMeteredNetworks = allowing
        let archived = archive(request as NSURLRequest)
        fields["NSURLSessionResumeOriginalRequest"] = archived
        fields["NSURLSessionResumeCurrentRequest"] = archived
        return archive(fields as NSDictionary)
    }

    private static func fields(in data: Data) -> [String: Any]? {
        if let unarchiver = try? NSKeyedUnarchiver(forReadingFrom: data) {
            let classes: [AnyClass] = [NSDictionary.self, NSString.self, NSNumber.self, NSData.self, NSDate.self, NSURL.self]
            return (try? unarchiver.decodeTopLevelObject(of: classes, forKey: archiveKey)) as? [String: Any]
        }
        return (try? PropertyListSerialization.propertyList(from: data, options: [], format: nil)) as? [String: Any]
    }
}

/// 开始下载前的空间检查
enum StorageCheck {
    /// 除了文件本身，再留一点余量，免得把手机塞满
    static let safetyMargin: Int64 = 100 * 1000 * 1000

    static func requiredBytes(remaining: Int64) -> Int64 {
        max(0, remaining) + safetyMargin
    }

    static func hasEnoughSpace(remaining: Int64, available: Int64) -> Bool {
        available >= requiredBytes(remaining: remaining)
    }

    /// 指定位置所在磁盘的可用字节数（「重要用途」口径，系统会把可清理的缓存也算进来）
    static func availableBytes(at url: URL = URL(fileURLWithPath: NSHomeDirectory())) -> Int64 {
        if let values = try? url.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey]),
           let bytes = values.volumeAvailableCapacityForImportantUsage {
            return bytes
        }
        if let attributes = try? FileManager.default.attributesOfFileSystem(forPath: url.path),
           let free = attributes[.systemFreeSize] as? NSNumber {
            return free.int64Value
        }
        return 0
    }
}

/// 选中模型的规则：下完第一个自动选上；删掉选中的就换一个已下载的，没有就清空
enum ModelSelectionPolicy {
    static func afterDownload(current: String?, completed: String) -> String? {
        current ?? completed
    }

    static func afterRemoval(current: String?, removed: String, downloaded: [String]) -> String? {
        guard current == removed else { return current }
        return downloaded.first { $0 != removed }
    }
}
