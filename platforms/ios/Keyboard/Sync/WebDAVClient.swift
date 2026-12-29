import Foundation

/// 同步过程中给人看的错误
enum SyncError: LocalizedError, Equatable {
    case invalidConfig
    case unauthorized
    case network(String)
    case server(Int)
    case message(String)

    var errorDescription: String? {
        switch self {
        case .invalidConfig:
            return "请填写 https WebDAV 地址、账号和同步加密口令"
        case .unauthorized:
            return "网盘拒绝了这个账号或应用密码"
        case .network(let detail):
            return "连不上网盘，请检查地址和网络：\(detail)"
        case .server(let status):
            return "网盘返回异常状态（HTTP \(status)）"
        case .message(let text):
            return text
        }
    }

    var message: String { errorDescription ?? "同步失败" }
}

/// 极简 WebDAV 客户端：只用 GET / PUT / MKCOL + Basic 认证。
///
/// 同步目录固定在用户填写的地址下的 `aipinyin-sync/`，与 iOS 键盘、Windows 版共用同一套文件：
/// `common.json`、`settings-ios.json`、`settings-pc.json`、`phrases.json`、`clipboard.json`、`userwords.json`。
/// 只在用户点「测试连接」或「同步」时创建（临时 URLSession，用完即释放），键盘常驻内存不受影响。
final class WebDAVClient {
    struct Response {
        let status: Int
        let data: Data
    }

    private let base: String
    private let authHeader: String
    private let session: URLSession

    init(config: SyncConfig) throws {
        let base = config.normalizedURL
        guard !base.isEmpty, let parsed = URL(string: base),
              let scheme = parsed.scheme?.lowercased(), scheme == "https",
              parsed.host != nil else {
            throw SyncError.invalidConfig
        }
        self.base = base
        let token = Data("\(config.username):\(config.password)".utf8).base64EncodedString()
        self.authHeader = "Basic \(token)"
        let configuration = URLSessionConfiguration.ephemeral
        configuration.timeoutIntervalForRequest = 15
        configuration.timeoutIntervalForResource = 45
        configuration.waitsForConnectivity = false
        configuration.requestCachePolicy = .reloadIgnoringLocalAndRemoteCacheData
        self.session = URLSession(configuration: configuration)
    }

    deinit {
        session.invalidateAndCancel()
    }

    private var folderURLString: String { base + "/aipinyin-sync" }

    private func fileURLString(_ name: String) -> String { folderURLString + "/" + name }

    /// 同步阻塞调用（只在后台线程调用）
    private func perform(method: String, urlString: String, body: Data?) -> Result<Response, SyncError> {
        guard let url = URL(string: urlString) else { return .failure(.invalidConfig) }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.setValue(authHeader, forHTTPHeaderField: "Authorization")
        request.setValue("application/json; charset=utf-8", forHTTPHeaderField: "Content-Type")
        request.setValue("RustAIPinyin/1.0", forHTTPHeaderField: "User-Agent")
        request.httpBody = body

        let semaphore = DispatchSemaphore(value: 0)
        var result: Result<Response, SyncError> = .failure(.network("请求未完成"))
        let task = session.dataTask(with: request) { data, response, error in
            if let error {
                result = .failure(.network(error.localizedDescription))
            } else if let http = response as? HTTPURLResponse {
                result = .success(Response(status: http.statusCode, data: data ?? Data()))
            } else {
                result = .failure(.network("响应无效"))
            }
            semaphore.signal()
        }
        task.resume()
        if semaphore.wait(timeout: .now() + 50) == .timedOut {
            task.cancel()
            return .failure(.network("连接超时"))
        }
        return result
    }

    /// 保证远端同步目录存在（MKCOL：201 新建、405 已存在都算成功）
    func ensureFolder() -> Result<Void, SyncError> {
        switch perform(method: "MKCOL", urlString: folderURLString, body: nil) {
        case .failure(let error):
            return .failure(error)
        case .success(let response):
            switch response.status {
            case 200, 201, 204, 405, 301, 302, 307, 308:
                return .success(())
            case 401, 403:
                return .failure(.unauthorized)
            case 409:
                return .failure(.message("网盘地址不正确：找不到上级目录，请填写已有的 WebDAV 目录"))
            default:
                return .failure(.server(response.status))
            }
        }
    }

    /// 读取远端文件；不存在（404）返回 nil
    func get(_ name: String) -> Result<Data?, SyncError> {
        switch perform(method: "GET", urlString: fileURLString(name), body: nil) {
        case .failure(let error):
            return .failure(error)
        case .success(let response):
            switch response.status {
            case 200:
                return .success(response.data)
            case 404:
                return .success(nil)
            case 401, 403:
                return .failure(.unauthorized)
            default:
                return .failure(.server(response.status))
            }
        }
    }

    func put(_ name: String, data: Data) -> Result<Void, SyncError> {
        switch perform(method: "PUT", urlString: fileURLString(name), body: data) {
        case .failure(let error):
            return .failure(error)
        case .success(let response):
            switch response.status {
            case 200, 201, 204:
                return .success(())
            case 401, 403:
                return .failure(.unauthorized)
            case 409:
                return .failure(.message("网盘同步目录不存在，请重试"))
            default:
                return .failure(.server(response.status))
            }
        }
    }
}
