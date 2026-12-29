import Foundation

/// 基于原生 URLSession 的 Ollama / 云端大模型选词客户端：
/// - 自动走 macOS 原生 TLS 1.3 与系统代理/VPN；
/// - 支持 OpenAI 兼容接口（Ollama / LM Studio / DeepSeek / OpenAI / SiliconFlow / 自定义）、Anthropic Claude、Google Gemini。
final class RemoteChoiceModel: MacChoiceModel {
    enum ClientError: Error, LocalizedError {
        case invalidURL(String)
        case missingAPIKey(String)
        case httpError(Int, String)
        case invalidResponse(String)

        var errorDescription: String? {
            switch self {
            case .invalidURL(let u): return "接口地址无效：\(u)"
            case .missingAPIKey(let name): return "请先填写 \(name) 的 API Key"
            case .httpError(let code, let body): return "HTTP \(code)：\(body.prefix(160))"
            case .invalidResponse(let msg): return "无法解析接口返回：\(msg)"
            }
        }
    }

    let config: MacSettings.RemoteAIConfig
    private let session: URLSession

    init(config: MacSettings.RemoteAIConfig, session: URLSession = .shared) {
        self.config = config
        self.session = session
    }

    func choose(_ request: MacChoiceRequest) async throws -> String? {
        let options = MacChoicePrompt.deduplicatedOptions(from: request.candidates)
        guard options.count >= 2 else { return options.first }
        let raw = try await queryRawText(
            systemPrompt: MacChoicePrompt.instructions,
            userPrompt: MacChoicePrompt.userPrompt(for: request, options: options),
            timeoutSeconds: Double(config.timeoutMs) / 1000.0
        )
        return MacChoicePrompt.matchCandidate(from: raw, options: options)
    }

    func testConnection() async -> Result<String, Error> {
        let start = CFAbsoluteTimeGetCurrent()
        let probe = MacChoiceRequest(
            id: 0,
            context: "我对天发誓这是我的",
            pinyin: "shiyan",
            candidates: ["实验", "誓言"]
        )
        do {
            let options = probe.candidates
            let raw = try await queryRawText(
                systemPrompt: MacChoicePrompt.instructions,
                userPrompt: MacChoicePrompt.userPrompt(for: probe, options: options),
                timeoutSeconds: max(5.0, Double(config.timeoutMs) / 1000.0)
            )
            let ms = Int((CFAbsoluteTimeGetCurrent() - start) * 1000)
            let matched = MacChoicePrompt.matchCandidate(from: raw, options: options) ?? raw.trimmingCharacters(in: .whitespacesAndNewlines)
            return .success("连接成功（\(ms) ms），测试选词：\(matched)")
        } catch {
            return .failure(error)
        }
    }

    private func queryRawText(systemPrompt: String, userPrompt: String, timeoutSeconds: TimeInterval) async throws -> String {
        let profile = config.activeProfile
        let trimmedBase = profile.baseURL.trimmingCharacters(in: .whitespacesAndNewlines).trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        let apiKey = profile.apiKey.trimmingCharacters(in: .whitespacesAndNewlines)
        let model = profile.model.trimmingCharacters(in: .whitespacesAndNewlines)

        guard !trimmedBase.isEmpty else { throw ClientError.invalidURL("空地址") }
        if config.provider.requiresAPIKey && apiKey.isEmpty {
            throw ClientError.missingAPIKey(config.provider.displayName)
        }

        let urlRequest: URLRequest
        switch config.provider {
        case .ollama, .deepseek, .openai, .custom:
            urlRequest = try buildOpenAIRequest(
                baseURL: trimmedBase,
                apiKey: apiKey,
                model: model,
                systemPrompt: systemPrompt,
                userPrompt: userPrompt,
                timeout: timeoutSeconds
            )
        case .anthropic:
            urlRequest = try buildAnthropicRequest(
                baseURL: trimmedBase,
                apiKey: apiKey,
                model: model,
                systemPrompt: systemPrompt,
                userPrompt: userPrompt,
                timeout: timeoutSeconds
            )
        case .gemini:
            urlRequest = try buildGeminiRequest(
                baseURL: trimmedBase,
                apiKey: apiKey,
                model: model,
                systemPrompt: systemPrompt,
                userPrompt: userPrompt,
                timeout: timeoutSeconds
            )
        }

        let (data, response) = try await session.data(for: urlRequest)
        if let http = response as? HTTPURLResponse, !(200..<300).contains(http.statusCode) {
            let body = String(data: data, encoding: .utf8) ?? ""
            throw ClientError.httpError(http.statusCode, body)
        }
        return try Self.extractText(provider: config.provider, from: data)
    }

    private func buildOpenAIRequest(
        baseURL: String,
        apiKey: String,
        model: String,
        systemPrompt: String,
        userPrompt: String,
        timeout: TimeInterval
    ) throws -> URLRequest {
        let endpoint = baseURL.hasSuffix("/chat/completions") ? baseURL : "\(baseURL)/chat/completions"
        guard let url = URL(string: endpoint) else { throw ClientError.invalidURL(endpoint) }
        var req = URLRequest(url: url, timeoutInterval: timeout)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        if !apiKey.isEmpty {
            req.setValue("Bearer \(apiKey)", forHTTPHeaderField: "Authorization")
        }
        let body: [String: Any] = [
            "model": model,
            "temperature": 0.0,
            "max_tokens": 24,
            "stream": false,
            "messages": [
                ["role": "system", "content": systemPrompt],
                ["role": "user", "content": userPrompt],
            ],
        ]
        req.httpBody = try JSONSerialization.data(withJSONObject: body)
        return req
    }

    private func buildAnthropicRequest(
        baseURL: String,
        apiKey: String,
        model: String,
        systemPrompt: String,
        userPrompt: String,
        timeout: TimeInterval
    ) throws -> URLRequest {
        let endpoint = baseURL.hasSuffix("/messages") ? baseURL : "\(baseURL)/messages"
        guard let url = URL(string: endpoint) else { throw ClientError.invalidURL(endpoint) }
        var req = URLRequest(url: url, timeoutInterval: timeout)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.setValue(apiKey, forHTTPHeaderField: "x-api-key")
        req.setValue("2023-06-01", forHTTPHeaderField: "anthropic-version")
        let body: [String: Any] = [
            "model": model,
            "max_tokens": 24,
            "temperature": 0.0,
            "system": systemPrompt,
            "messages": [
                ["role": "user", "content": userPrompt],
            ],
        ]
        req.httpBody = try JSONSerialization.data(withJSONObject: body)
        return req
    }

    private func buildGeminiRequest(
        baseURL: String,
        apiKey: String,
        model: String,
        systemPrompt: String,
        userPrompt: String,
        timeout: TimeInterval
    ) throws -> URLRequest {
        let encodedModel = model.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? model
        let endpoint: String
        if baseURL.contains(":generateContent") {
            endpoint = baseURL
        } else {
            endpoint = "\(baseURL)/models/\(encodedModel):generateContent"
        }
        guard var comps = URLComponents(string: endpoint) else { throw ClientError.invalidURL(endpoint) }
        var items = comps.queryItems ?? []
        if !items.contains(where: { $0.name == "key" }) {
            items.append(URLQueryItem(name: "key", value: apiKey))
        }
        comps.queryItems = items
        guard let url = comps.url else { throw ClientError.invalidURL(endpoint) }
        var req = URLRequest(url: url, timeoutInterval: timeout)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        let body: [String: Any] = [
            "systemInstruction": ["parts": [["text": systemPrompt]]],
            "contents": [["role": "user", "parts": [["text": userPrompt]]]],
            "generationConfig": [
                "temperature": 0.0,
                "maxOutputTokens": 24,
            ],
        ]
        req.httpBody = try JSONSerialization.data(withJSONObject: body)
        return req
    }

    static func extractText(provider: MacSettings.RemoteProvider, from data: Data) throws -> String {
        guard let json = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            throw ClientError.invalidResponse("响应不是 JSON 对象")
        }
        switch provider {
        case .ollama, .deepseek, .openai, .custom:
            if let choices = json["choices"] as? [[String: Any]],
               let first = choices.first,
               let message = first["message"] as? [String: Any],
               let content = message["content"] as? String {
                return content
            }
            throw ClientError.invalidResponse("缺少 choices[0].message.content")
        case .anthropic:
            if let content = json["content"] as? [[String: Any]],
               let text = content.first(where: { ($0["type"] as? String) == "text" })?["text"] as? String {
                return text
            }
            throw ClientError.invalidResponse("缺少 content[].text")
        case .gemini:
            if let candidates = json["candidates"] as? [[String: Any]],
               let first = candidates.first,
               let content = first["content"] as? [String: Any],
               let parts = content["parts"] as? [[String: Any]],
               let text = parts.first?["text"] as? String {
                return text
            }
            throw ClientError.invalidResponse("缺少 candidates[0].content.parts[0].text")
        }
    }
}
