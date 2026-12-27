import Foundation

/// Shared by the app probe and keyboard. Never follow redirects with typed data.
struct CloudChat: Sendable {
    private let endpoint: URL
    private let key: String
    private let model: String

    init?(_ settings: IMESettings) {
        let base = settings.cloudBaseURL.trimmingCharacters(in: .whitespacesAndNewlines)
        key = settings.cloudAPIKey.trimmingCharacters(in: .whitespacesAndNewlines)
        model = settings.cloudModel.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !key.isEmpty, !model.isEmpty, let url = URL(string: base),
              url.scheme?.lowercased() == "https", url.host?.isEmpty == false,
              url.user == nil, url.password == nil, url.query == nil, url.fragment == nil else { return nil }
        endpoint = url.appendingPathComponent("chat/completions")
    }

    private final class NoRedirect: NSObject, URLSessionTaskDelegate {
        func urlSession(_ session: URLSession, task: URLSessionTask,
                        willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest,
                        completionHandler: @escaping (URLRequest?) -> Void) { completionHandler(nil) }
    }
    private static let session = URLSession(configuration: .ephemeral, delegate: NoRedirect(), delegateQueue: nil)

    struct Failure: LocalizedError {
        let errorDescription: String?
    }

    func complete(_ prompt: String, probe: Bool = false) async throws -> String {
        var request = URLRequest(url: endpoint, timeoutInterval: probe ? 10 : 1)
        request.httpMethod = "POST"
        request.setValue("Bearer \(key)", forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(withJSONObject: [
            "model": model, "temperature": 0, "max_tokens": 64,
            "messages": [["role": "user", "content": prompt]]
        ])
        try Task.checkCancellation()
        let (data, response) = try await Self.session.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else { throw Failure(errorDescription: "HTTP \(status)") }
        guard let json = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              let choices = json["choices"] as? [[String: Any]],
              let message = choices.first?["message"] as? [String: Any],
              let content = message["content"] as? String,
              !content.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw Failure(errorDescription: "未收到有效的选词结果")
        }
        return content.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}
