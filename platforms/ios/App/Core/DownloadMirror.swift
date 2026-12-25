import Foundation

/// 镜像站上的地址，以及开始下载前挑一个能用的。iPhone 和 Mac 共用；键盘不联网，用不到它。
enum DownloadMirror {
    /// Hugging Face 上的文件：魔搭社区（ModelScope）有同一份，大小和 SHA-256 都与目录里登记的一致。
    /// 换模型文件时这里要跟着换，测试会检查目录里的每个文件都有镜像
    private static let modelScope = [
        "https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/main/qwen2.5-0.5b-instruct-q4_k_m.gguf":
            "https://modelscope.cn/models/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/master/qwen2.5-0.5b-instruct-q4_k_m.gguf",
        "https://huggingface.co/unsloth/Qwen3-0.6B-GGUF/resolve/main/Qwen3-0.6B-Q4_K_M.gguf":
            "https://modelscope.cn/models/unsloth/Qwen3-0.6B-GGUF/resolve/master/Qwen3-0.6B-Q4_K_M.gguf",
        "https://huggingface.co/lovemefan/sense-voice-gguf/resolve/main/sense-voice-small-q4_k.gguf":
            "https://modelscope.cn/models/lovemefan/SenseVoiceGGUF/resolve/master/sense-voice-small-q4_k.gguf",
    ]

    /// GitHub 上的文件：经加速站转发，写法是把原地址接在加速站后面。按顺序试。
    /// 加速站是别人办的公益服务，可能停办或限流，所以不止列一个，下载前也要先看能不能用（见 firstUsable）
    private static let gitHubProxies = ["https://gh-proxy.org/", "https://ghproxy.net/"]

    /// 这个文件在镜像站上的地址，按先后顺序。空的表示没有镜像（比如调试时换成了本机地址），只能从原站下
    static func urls(for original: URL) -> [URL] {
        let address = original.absoluteString
        if let copy = modelScope[address] { return [copy].compactMap(URL.init(string:)) }
        guard original.host == "github.com" else { return [] }
        return gitHubProxies.compactMap { URL(string: $0 + address) }
    }

    /// 一个能用的镜像地址都没有
    struct Unavailable: Error, Equatable {
        /// 给用户看的原因
        let message: String

        static let noNetwork = Unavailable(message: "没有可用的网络连接")
        static let noMirror = Unavailable(message: "镜像站暂时不可用，请稍后重试，或将下载源改为原站")
    }

    /// 从这些地址里挑第一个能用的：各要文件的第一个字节，答复的总长度和目录里登记的一致才算。
    /// 这样停办、限流、连上了没反应的，还有域名换了主人、返回不相干网页的，都会跳过，不用等下完才发现
    static func firstUsable(of urls: [URL], bytes: Int64, timeout: TimeInterval = 8,
                            session: URLSession = .shared) async -> Result<URL, Unavailable> {
        for url in urls {
            var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
            request.setValue("bytes=0-0", forHTTPHeaderField: "Range")
            do {
                // bytes(for:) 收到响应头就返回。不理会 Range、要把整个文件发过来的站，到这里就断开，不会真的下
                let (body, response) = try await session.bytes(for: request)
                body.task.cancel()
                if let http = response as? HTTPURLResponse, http.statusCode == 206,
                   http.value(forHTTPHeaderField: "Content-Range")?.hasSuffix("/\(bytes)") == true {
                    return .success(url)
                }
            } catch let error as URLError where [.notConnectedToInternet, .dataNotAllowed, .internationalRoamingOff].contains(error.code) {
                return .failure(.noNetwork)
            } catch {
                continue
            }
        }
        return .failure(.noMirror)
    }
}
