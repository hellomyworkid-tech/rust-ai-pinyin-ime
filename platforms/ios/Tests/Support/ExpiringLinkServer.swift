import Foundation
import Network

/// 本机上的小服务器，模拟 GitHub Release 和 Hugging Face 的下载：固定地址 /asset 跳转到临时链接 /signed，
/// 临时链接过期后返回 618 和一小段说明；支持 Range / If-Range，也可以装作不认；分块慢慢发，好在半路暂停
final class ExpiringLinkServer: @unchecked Sendable {
    struct Request: Equatable {
        let path: String
        let range: String?
        let status: Int
    }

    private static let etag = "\"test-asset\""
    private let body: Data
    private let listener: NWListener
    private let queue = DispatchQueue(label: "com.zengji.aipinyin.tests.expiring-link-server")
    private var validLinks: Set<Int> = []
    private var issuedLinks = 0
    private var linksToReject = 0
    private var ignoresRange = false
    private var log: [Request] = []

    var assetURL: URL { url("/asset") }
    var missingURL: URL { url("/missing") }
    var requests: [Request] { queue.sync { log } }

    init(body: Data) throws {
        self.body = body
        let parameters = NWParameters.tcp
        parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        listener = try NWListener(using: parameters)
        let ready = DispatchSemaphore(value: 0)
        listener.stateUpdateHandler = { if case .ready = $0 { ready.signal() } }
        listener.newConnectionHandler = { [weak self] connection in
            guard let self else { return connection.cancel() }
            connection.start(queue: self.queue)
            self.read(connection, buffer: Data())
        }
        listener.start(queue: queue)
        guard ready.wait(timeout: .now() + 5) == .success else { throw URLError(.cannotConnectToHost) }
    }

    func stop() { listener.cancel() }

    /// 已经发出去的临时链接全部过期
    func expireLinks() { queue.sync { validLinks = [] } }

    /// 不认续传，每次都从头给整个文件
    func stopSupportingRange() { queue.sync { ignoresRange = true } }

    /// 接下来的几个临时链接一发出去就是过期的
    func rejectNextLinks(_ count: Int) { queue.sync { linksToReject = count } }

    private func url(_ path: String) -> URL { URL(string: "http://127.0.0.1:\(listener.port?.rawValue ?? 0)\(path)")! }

    private func read(_ connection: NWConnection, buffer: Data) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 64 * 1024) { [weak self] data, _, isComplete, error in
            guard let self, error == nil else { return connection.cancel() }
            var buffer = buffer
            if let data { buffer.append(data) }
            if let end = buffer.range(of: Data("\r\n\r\n".utf8)) {
                self.respond(to: String(decoding: buffer[..<end.lowerBound], as: UTF8.self), on: connection)
            } else if isComplete {
                connection.cancel()
            } else {
                self.read(connection, buffer: buffer)
            }
        }
    }

    private func respond(to head: String, on connection: NWConnection) {
        let lines = head.components(separatedBy: "\r\n")
        let target = lines[0].split(separator: " ").dropFirst().first.map(String.init) ?? "/"
        func header(_ name: String) -> String? {
            lines.dropFirst().first { $0.lowercased().hasPrefix(name.lowercased() + ":") }
                .map { $0.dropFirst(name.count + 1).trimmingCharacters(in: .whitespaces) }
        }
        let path = String(target.split(separator: "?")[0])
        let range = header("Range")
        func reply(_ status: Int, _ headers: [String], from offset: Int? = nil, note: String = "") {
            log.append(Request(path: path, range: range, status: status))
            let length = offset.map { body.count - $0 } ?? note.utf8.count
            let text = (["HTTP/1.1 \(status) Test", "Content-Length: \(length)", "Connection: close"] + headers)
                .joined(separator: "\r\n") + "\r\n\r\n" + note
            connection.send(content: Data(text.utf8), completion: .contentProcessed { [weak self] _ in
                if let offset { self?.send(from: offset, on: connection) } else { connection.cancel() }
            })
        }
        switch path {
        case "/asset":
            issuedLinks += 1
            if linksToReject > 0 { linksToReject -= 1 } else { validLinks.insert(issuedLinks) }
            reply(302, ["Location: /signed?link=\(issuedLinks)"])
        case "/signed":
            guard let link = Int(target.components(separatedBy: "link=").last ?? ""), validLinks.contains(link) else {
                return reply(618, [], note: "jwt:expired")
            }
            let shared = ["ETag: \(Self.etag)", "Accept-Ranges: bytes"]
            if !ignoresRange, let range, let start = Int(range.dropFirst("bytes=".count).prefix(while: \.isNumber)),
               header("If-Range").map({ $0 == Self.etag }) ?? true {
                reply(206, shared + ["Content-Range: bytes \(start)-\(body.count - 1)/\(body.count)"], from: start)
            } else {
                reply(200, shared, from: 0)
            }
        default:
            reply(404, [])
        }
    }

    private func send(from offset: Int, on connection: NWConnection) {
        guard offset < body.count else { return connection.cancel() }
        let end = min(offset + 64 * 1024, body.count)
        connection.send(content: body.subdata(in: offset..<end), completion: .contentProcessed { [weak self] error in
            guard let self, error == nil else { return connection.cancel() }
            self.queue.asyncAfter(deadline: .now() + 0.01) { self.send(from: end, on: connection) }
        })
    }
}
