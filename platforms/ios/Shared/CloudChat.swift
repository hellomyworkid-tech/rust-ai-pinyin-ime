import Foundation

/// Shared by the app probe and keyboard. Never follow redirects with typed data.
struct CloudChat: Sendable {
    private let endpoint: URL
    private let key: String
    private let model: String
    private let timeoutMs: Int

    init?(_ settings: IMESettings) {
        timeoutMs = settings.cloudTimeoutMs
        let base = settings.cloudBaseURL.trimmingCharacters(in: .whitespacesAndNewlines)
        key = settings.cloudAPIKey.trimmingCharacters(in: .whitespacesAndNewlines)
        model = settings.cloudModel.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !key.isEmpty, !model.isEmpty, let url = URL(string: base),
              url.scheme?.lowercased() == "https", url.host?.isEmpty == false,
              url.user == nil, url.password == nil, url.query == nil, url.fragment == nil else { return nil }
        guard let root = URL(string: base.trimmingCharacters(in: CharacterSet(charactersIn: "/"))) else { return nil }
        endpoint = root.path.hasSuffix("/chat/completions") ? root : root.appendingPathComponent("chat/completions")
    }

    private final class NoRedirect: NSObject, URLSessionTaskDelegate {
        func urlSession(_ session: URLSession, task: URLSessionTask,
                        willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest,
                        completionHandler: @escaping (URLRequest?) -> Void) { completionHandler(nil) }
    }
    // 每档复用独立会话，避免慢速分块响应绕过请求超时。
    private static let sessions = Dictionary(uniqueKeysWithValues: IMESettings.cloudTimeoutOptions.map { ms in
        let config = URLSessionConfiguration.ephemeral
        config.timeoutIntervalForRequest = Double(ms) / 1000
        config.timeoutIntervalForResource = Double(ms) / 1000
        return (ms, URLSession(configuration: config, delegate: NoRedirect(), delegateQueue: nil))
    })
    private static let voiceSession = URLSession(configuration: .ephemeral, delegate: NoRedirect(), delegateQueue: nil)

    struct Failure: LocalizedError {
        let errorDescription: String?
    }

    func polishTranscript(_ text: String) async -> String? {
        await withTaskGroup(of: String?.self) { group in
            group.addTask {
                try? await complete(VoiceTerms.instruction + "只去除口癖、补全标点，不改原意，不回答问题，只输出整理后的原文：\n" + text, polish: true)
            }
            group.addTask {
                try? await Task.sleep(for: .seconds(3))
                return nil
            }
            defer { group.cancelAll() }
            return await group.next() ?? nil
        }
    }

    func complete(_ prompt: String, polish: Bool = false) async throws -> String {
        guard let session = polish ? Self.voiceSession : Self.sessions[timeoutMs] else {
            throw Failure(errorDescription: "超时档位无效")
        }
        var request = URLRequest(url: endpoint, timeoutInterval: polish ? 3 : Double(timeoutMs) / 1000)
        request.httpMethod = "POST"
        request.setValue("Bearer \(key)", forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(withJSONObject: [
            "model": model, "temperature": polish ? 0.0 : 0.1, "max_tokens": polish ? 2048 : 64,
            "messages": [["role": "user", "content": prompt]]
        ])
        try Task.checkCancellation()
        let (data, response) = try await session.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else { throw Failure(errorDescription: "HTTP \(status)") }
        guard let json = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              let choices = json["choices"] as? [[String: Any]],
              (choices.first?["finish_reason"] as? String) != "length",
              let message = choices.first?["message"] as? [String: Any],
              let content = message["content"] as? String,
              !content.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw Failure(errorDescription: "未收到有效的选词结果")
        }
        return content.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}
