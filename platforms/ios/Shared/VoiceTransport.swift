import Foundation

struct VoiceAPI: Codable, Sendable {
    let base: String
    let key: String
    let model: String

    private var endpoint: URL? {
        guard let u = URL(string: base), u.scheme?.lowercased() == "https", u.host?.isEmpty == false,
              u.user == nil, u.password == nil, u.query == nil, u.fragment == nil else { return nil }
        return u.appendingPathComponent("audio/transcriptions")
    }
    var valid: Bool {
        endpoint != nil && [key, model].allSatisfy {
            !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && $0.rangeOfCharacter(from: .controlCharacters) == nil
        }
    }
    private final class Delegate: NSObject, URLSessionTaskDelegate {
        func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                        newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) { completionHandler(nil) }
    }
    private static let session: URLSession = {
        let config = URLSessionConfiguration.ephemeral
        config.timeoutIntervalForResource = 60
        config.urlCache = nil
        config.httpShouldSetCookies = false
        return URLSession(configuration: config, delegate: Delegate(), delegateQueue: nil)
    }()

    static func wav(_ pcm: Data) -> Data {
        var data = Data("RIFF".utf8)
        func put<T: FixedWidthInteger>(_ value: T) {
            withUnsafeBytes(of: value.littleEndian) { data.append(contentsOf: $0) }
        }
        put(UInt32(pcm.count + 36))
        data.append(contentsOf: "WAVEfmt ".utf8)
        put(UInt32(16)); put(UInt16(1)); put(UInt16(1))
        put(UInt32(16000)); put(UInt32(32000)); put(UInt16(2)); put(UInt16(16))
        data.append(contentsOf: "data".utf8)
        put(UInt32(pcm.count)); data.append(pcm)
        return data
    }

    func transcribe(_ pcm: Data) async throws -> String {
        guard valid, let endpoint else { throw URLError(.badURL) }
        let boundary = UUID().uuidString
        var request = URLRequest(url: endpoint, timeoutInterval: 30)
        request.httpMethod = "POST"
        request.setValue("Bearer \(key)", forHTTPHeaderField: "Authorization")
        request.setValue("multipart/form-data; boundary=\(boundary)", forHTTPHeaderField: "Content-Type")
        var body = Data("--\(boundary)\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n\(model)\r\n".utf8)
        body.append(contentsOf: "--\(boundary)\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n".utf8)
        body.append(Self.wav(pcm))
        body.append(contentsOf: "\r\n--\(boundary)--\r\n".utf8)
        try Task.checkCancellation()
        let (data, response) = try await Self.session.upload(for: request, from: body)
        let code = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(code) else {
            throw NSError(domain: "VoiceAPI", code: code, userInfo: [NSLocalizedDescriptionKey: "HTTP \(code)"])
        }
        struct Response: Decodable { let text: String }
        return try JSONDecoder().decode(Response.self, from: data).text.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

// MLX weights alone exceed the keyboard extension budget. Only the foreground app runs MLX.
enum QwenBundle {
    static let repository = "aufklarer/Qwen3-ASR-0.6B-MLX-4bit"
    static let files: [(String, Int64)] = [
        ("config.json", 7187), ("merges.txt", 1671853), ("tokenizer_config.json", 12487),
        ("vocab.json", 2776833), ("model.safetensors.index.json", 71814), ("model.safetensors", 708236945)
    ]
    static func installed(_ directory: URL) -> Bool {
        files.allSatisfy { name, size in
            let attrs = try? FileManager.default.attributesOfItem(atPath: directory.appendingPathComponent(name).path)
            return (attrs?[.size] as? NSNumber)?.int64Value == size
        }
    }
    static func audio(_ directory: URL) -> URL { directory.appendingPathComponent("pending.pcm") }
    static func result(_ directory: URL) -> URL { directory.appendingPathComponent("result.txt") }
    static func fresh(_ url: URL) -> Bool {
        guard let values = try? url.resourceValues(forKeys: [.contentModificationDateKey]),
              let date = values.contentModificationDate else { return false }
        if date.timeIntervalSinceNow > -600 { return true }
        try? FileManager.default.removeItem(at: url)
        return false
    }
}
