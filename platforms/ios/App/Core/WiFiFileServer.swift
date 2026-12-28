import Foundation
import Combine
import Network
import Darwin

@MainActor
final class WiFiFileServer: ObservableObject {
    @Published private(set) var address = ""
    @Published private(set) var status = ""
    @Published private(set) var enabled = false
    private var session: TransferSession?

    func start(_ files: ManagedFiles) {
        stop()
        guard let ip = Self.wifiAddress() else { status = "请先连接 Wi-Fi"; return }
        enabled = true
        status = "正在启动…"
        let current = TransferSession(files: files, ip: ip)
        session = current
        current.start { [weak self, weak current] url in
            Task { @MainActor in
                guard let self, let current, self.session === current else { return }
                if let url { self.address = url; self.status = "仅限可信 Wi-Fi，链接包含本次访问凭证。" }
                else { self.stop(); self.status = "无法监听，请检查本地网络权限、Wi-Fi 或端口占用。" }
            }
        }
    }
    func stop() {
        session?.stop()
        session = nil
        enabled = false
        address = ""
        status = ""
    }
    private static func wifiAddress() -> String? {
        var list: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&list) == 0, let first = list else { return nil }
        defer { freeifaddrs(first) }
        var current: UnsafeMutablePointer<ifaddrs>? = first
        while let item = current?.pointee {
            current = item.ifa_next
            guard String(cString: item.ifa_name) == "en0", let addr = item.ifa_addr,
                  addr.pointee.sa_family == AF_INET else { continue }
            var buffer = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            if getnameinfo(addr, socklen_t(addr.pointee.sa_len), &buffer, socklen_t(buffer.count), nil, 0, NI_NUMERICHOST) == 0 {
                return String(cString: buffer)
            }
        }
        return nil
    }
}

// 所有连接和文件操作都在同一后台队列上，停止后取消已接受的连接。
private final class TransferSession: @unchecked Sendable {
    private let queue = DispatchQueue(label: "ime.files.wifi", qos: .utility)
    private let token = UUID().uuidString
    private let files: ManagedFiles
    private let ip: String
    private var listener: NWListener?
    private var clients: [ObjectIdentifier: NWConnection] = [:]
    private var stopped = false
    init(files: ManagedFiles, ip: String) { self.files = files; self.ip = ip }
    func start(_ report: @escaping @Sendable (String?) -> Void) {
        queue.async { self.listen(8080, report) }
    }
    func stop() {
        queue.async {
            self.stopped = true
            self.listener?.cancel()
            self.clients.values.forEach { $0.cancel() }
            self.clients.removeAll()
        }
    }
    private func listen(_ number: UInt16, _ report: @escaping @Sendable (String?) -> Void) {
        guard !stopped else { return }
        guard number <= 8090, let port = NWEndpoint.Port(rawValue: number) else { report(nil); return }
        let options = NWParameters.tcp
        options.requiredInterfaceType = .wifi
        options.requiredLocalEndpoint = .hostPort(host: NWEndpoint.Host(ip), port: port)
        do {
            let server = try NWListener(using: options)
            listener = server
            let host = "\(ip):\(number)"
            server.stateUpdateHandler = { [weak self, weak server] state in
                guard let self, !self.stopped, self.listener === server else { return }
                switch state {
                case .ready: report("http://\(host)/#\(self.token)")
                case .failed(.posix(.EADDRINUSE)), .waiting(.posix(.EADDRINUSE)):
                    server?.cancel(); self.listen(number + 1, report)
                case .failed, .waiting: report(nil)
                default: break
                }
            }
            server.newConnectionHandler = { [weak self] client in
                guard let self, !self.stopped, self.clients.count < 6 else { client.cancel(); return }
                let id = ObjectIdentifier(client)
                self.clients[id] = client
                client.stateUpdateHandler = { [weak self] state in
                    if case .cancelled = state { self?.clients[id] = nil }
                }
                client.start(queue: self.queue)
                self.queue.asyncAfter(deadline: .now() + 120) { [weak client] in client?.cancel() }
                self.receive(client, host, Request())
            }
            server.start(queue: queue)
        } catch { listen(number + 1, report) }
    }

    private final class Request {
        var data = Data()
        var length: Int?
        var route = ""
        var path = ""
    }

    private func receive(_ client: NWConnection, _ host: String, _ request: Request) {
        client.receive(minimumIncompleteLength: 1, maximumLength: 65536) { [weak self] data, _, end, error in
            guard let self, !self.stopped, error == nil, let data else { client.cancel(); return }
            request.data.append(data)
            if request.length == nil {
                guard let delimiter = request.data.range(of: Data("\r\n\r\n".utf8)) else {
                    if request.data.count > 16384 || end { client.cancel() } else { self.receive(client, host, request) }
                    return
                }
                let lines = String(decoding: request.data[..<delimiter.lowerBound], as: UTF8.self).components(separatedBy: "\r\n")
                let line = lines[0].split(separator: " ")
                var headers: [String: String] = [:]
                for field in lines.dropFirst() {
                    let pair = field.split(separator: ":", maxSplits: 1)
                    if pair.count == 2 { headers[pair[0].lowercased()] = pair[1].trimmingCharacters(in: .whitespaces) }
                }
                guard line.count == 3, headers["host"] == host, headers["transfer-encoding"] == nil,
                      let length = Int(headers["content-length"] ?? "0"), (0...33554432).contains(length),
                      let url = URLComponents(string: String(line[1])) else { self.fail(client); return }
                if line[0] == "GET", line[1] == "/" {
                    self.reply(client, Data(TransferPage.html.utf8), type: "text/html; charset=utf-8"); return
                }
                guard headers["authorization"] == "Bearer " + self.token,
                      headers["origin"] == nil || headers["origin"] == "http://" + host else { self.fail(client); return }
                request.route = String(line[0]) + " " + url.path
                request.path = url.queryItems?.first(where: { $0.name == "path" })?.value ?? ""
                request.length = length
                request.data.removeSubrange(..<delimiter.upperBound)
            }
            if request.data.count == request.length { self.handle(client, request) }
            else if !end, request.data.count < (request.length ?? 0) { self.receive(client, host, request) }
            else { self.fail(client) }
        }
    }

    private func handle(_ client: NWConnection, _ request: Request) {
        do {
            let path = request.path
            switch request.route {
            case "GET /list": reply(client, try JSONEncoder().encode(files.list(path)), type: "application/json"); return
            case "GET /download":
                let url = try files.resolve(path)
                let info = try url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
                guard info.isRegularFile == true, let size = info.fileSize else { fail(client); return }
                let handle = try FileHandle(forReadingFrom: url)
                let header = headers(size, "application/octet-stream", "200 OK")
                client.send(content: header, completion: .contentProcessed { [weak self] error in
                    if error == nil { self?.sendChunk(client, handle) } else { client.cancel() }
                }); return
            case "GET /text": reply(client, try files.read(path)); return
            case "POST /upload": try files.write(path, data: request.data, replace: false)
            case "POST /edit" where path.lowercased().hasSuffix(".json"):
                try files.write(path, data: request.data, replace: true)
            case "POST /mkdir": try files.mkdir(path)
            case "POST /delete": try files.delete(path)
            default: fail(client); return
            }
            reply(client, Data("OK".utf8))
        } catch { fail(client) }
    }
    private func sendChunk(_ client: NWConnection, _ file: FileHandle) {
        guard !stopped, let data = try? file.read(upToCount: 262144), !data.isEmpty else { client.cancel(); return }
        client.send(content: data, completion: .contentProcessed { [weak self] error in
            if error == nil { self?.sendChunk(client, file) } else { client.cancel() }
        })
    }
    private func headers(_ size: Int, _ type: String, _ status: String) -> Data {
        Data("HTTP/1.1 \(status)\r\nContent-Length: \(size)\r\nContent-Type: \(type)\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nConnection: close\r\n\r\n".utf8)
    }
    private func reply(_ client: NWConnection, _ data: Data, type: String = "text/plain; charset=utf-8", status: String = "200 OK") {
        client.send(content: headers(data.count, type, status) + data, completion: .contentProcessed { _ in client.cancel() })
    }
    private func fail(_ client: NWConnection) { reply(client, Data("请求失败：请检查授权、路径、重名、格式或大小".utf8), status: "400 Bad Request") }
}
