import Foundation
import UIKit
import WebKit

private final class WeakScriptMessageHandler: NSObject, WKScriptMessageHandler {
    private weak var target: WKScriptMessageHandler?

    init(target: WKScriptMessageHandler) {
        self.target = target
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        target?.userContentController(userContentController, didReceive: message)
    }
}

/// 隐藏 WKWebView 收音 + Apple Speech 端侧流式识别会话（运行在按需加载的 `AIPinyinAux.framework` 内）。
@objc(AIPinyinWebVoiceSession)
@MainActor
final class WebVoiceSession: NSObject, AuxVoiceSession, WKUIDelegate, WKNavigationDelegate, WKScriptMessageHandler {
    private static let handlerName = "voice"
    private static let maxBufferedSeconds: Double = 5.0

    private weak var delegate: AuxVoiceSessionDelegate?

    let captureView: UIView

    private var webView: WKWebView?
    private var isPageReady = false
    private var pendingJSStart = false

    private var generation: UInt64 = 0
    private var isActive = false
    private var isFinishing = false
    private var transcriber: OnDeviceTranscriber?
    private var prepareTask: Task<Void, Never>?
    private var maxDurationTimer: Timer?
    private var currentMaxDuration: TimeInterval = 60
    private var bufferedChunks: [(Data, Double)] = []
    private var bufferedSeconds: Double = 0

    init(delegate: AuxVoiceSessionDelegate) {
        self.delegate = delegate
        let container = UIView(frame: CGRect(x: 0, y: 0, width: 1, height: 1))
        container.backgroundColor = .clear
        container.isUserInteractionEnabled = false
        self.captureView = container
        super.init()
    }

    func start(localeIdentifier: String, contextualStrings: [String], maxDuration: TimeInterval) {
        stopActiveResources(notifyJS: isActive)

        generation &+= 1
        let gen = generation
        isActive = true
        isFinishing = false
        currentMaxDuration = maxDuration
        bufferedChunks.removeAll()
        bufferedSeconds = 0

        ensureWebView()
        if isPageReady {
            pendingJSStart = false
            webView?.evaluateJavaScript("window.__aipyStart()", completionHandler: nil)
        } else {
            pendingJSStart = true
        }

        prepareTask = Task { @MainActor [weak self] in
            guard let self else { return }
            do {
                let created = try await OnDeviceTranscriber.prepare(
                    localeIdentifier: localeIdentifier,
                    contextualStrings: contextualStrings
                ) { [weak self] text in
                    guard let self, self.generation == gen, self.isActive else { return }
                    self.delegate?.voiceSessionDidUpdateTranscript(text)
                }

                guard self.generation == gen, self.isActive else {
                    await created.cancel()
                    return
                }

                self.transcriber = created
                let pending = self.bufferedChunks
                self.bufferedChunks.removeAll()
                self.bufferedSeconds = 0
                for (data, rate) in pending {
                    created.appendPCM16(data, sampleRate: rate)
                }

                // 若用户在模型 prepare 完成前就点了「完成」，此时立刻补做定稿并回调
                if self.isFinishing {
                    self.transcriber = nil
                    let transcript = await created.finish()
                    guard self.generation == gen else { return }
                    self.isActive = false
                    self.isFinishing = false
                    self.delegate?.voiceSessionDidFinish(transcript: transcript)
                }
            } catch let failure as OnDeviceTranscriber.Failure {
                guard self.generation == gen, self.isActive else { return }
                switch failure {
                case .unsupported:
                    self.failSession(code: .unsupported, message: "这台设备不支持离线语音识别")
                case .modelNotInstalled:
                    self.failSession(code: .modelNotInstalled, message: "离线语音模型尚未下载")
                case .recognition(let msg):
                    self.failSession(code: .recognitionFailed, message: msg)
                }
            } catch {
                guard self.generation == gen, self.isActive else { return }
                self.failSession(code: .recognitionFailed, message: error.localizedDescription)
            }
        }
    }

    func finish() {
        guard isActive, !isFinishing else { return }
        isFinishing = true
        stopTimer()
        pendingJSStart = false
        webView?.evaluateJavaScript("window.__aipyStop && window.__aipyStop()", completionHandler: nil)

        let gen = generation
        if let activeTranscriber = transcriber {
            transcriber = nil
            Task { @MainActor [weak self] in
                let transcript = await activeTranscriber.finish()
                guard let self, self.generation == gen else { return }
                self.isActive = false
                self.isFinishing = false
                self.delegate?.voiceSessionDidFinish(transcript: transcript)
            }
        } else if prepareTask == nil {
            isActive = false
            isFinishing = false
            delegate?.voiceSessionDidFinish(transcript: "")
        }
    }

    func cancel() {
        generation &+= 1
        stopActiveResources(notifyJS: true)
    }

    // MARK: - WKWebView

    private func ensureWebView() {
        if webView != nil { return }

        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.allowsInlineMediaPlayback = true
        config.mediaTypesRequiringUserActionForPlayback = []
        config.userContentController.add(WeakScriptMessageHandler(target: self), name: Self.handlerName)

        let wv = WKWebView(frame: CGRect(x: 0, y: 0, width: 1, height: 1), configuration: config)
        wv.alpha = 0.01
        wv.isOpaque = false
        wv.backgroundColor = .clear
        wv.isUserInteractionEnabled = false
        wv.uiDelegate = self
        wv.navigationDelegate = self
        captureView.addSubview(wv)

        isPageReady = false
        webView = wv
        wv.loadHTMLString(VoiceCapturePage.html, baseURL: VoiceCapturePage.baseURL)
    }

    private func teardownWebView() {
        guard let wv = webView else { return }
        wv.configuration.userContentController.removeScriptMessageHandler(forName: Self.handlerName)
        wv.uiDelegate = nil
        wv.navigationDelegate = nil
        wv.removeFromSuperview()
        webView = nil
        isPageReady = false
        pendingJSStart = false
    }

    private func stopActiveResources(notifyJS: Bool) {
        stopTimer()
        isActive = false
        isFinishing = false
        pendingJSStart = false
        bufferedChunks.removeAll()
        bufferedSeconds = 0
        prepareTask?.cancel()
        prepareTask = nil
        if notifyJS {
            webView?.evaluateJavaScript("window.__aipyStop && window.__aipyStop()", completionHandler: nil)
        }
        if let activeTranscriber = transcriber {
            transcriber = nil
            Task { await activeTranscriber.cancel() }
        }
    }

    private func failSession(code: VoiceErrorCode, message: String) {
        stopActiveResources(notifyJS: true)
        delegate?.voiceSessionDidFail(code: code.rawValue, message: message)
    }

    private func scheduleMaxDurationTimer(maxDuration: TimeInterval, generation gen: UInt64) {
        stopTimer()
        guard maxDuration > 0 else { return }
        maxDurationTimer = Timer.scheduledTimer(withTimeInterval: maxDuration, repeats: false) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, self.generation == gen, self.isActive, !self.isFinishing else { return }
                self.finish()
            }
        }
    }

    private func stopTimer() {
        maxDurationTimer?.invalidate()
        maxDurationTimer = nil
    }

    // MARK: - WKUIDelegate

    func webView(
        _ webView: WKWebView,
        requestMediaCapturePermissionFor origin: WKSecurityOrigin,
        initiatedByFrame frame: WKFrameInfo,
        type: WKMediaCaptureType,
        decisionHandler: @escaping (WKPermissionDecision) -> Void
    ) {
        if origin.host == VoiceCapturePage.originHost && type == .microphone {
            decisionHandler(.grant)
        } else {
            decisionHandler(.deny)
        }
    }

    // MARK: - WKNavigationDelegate

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        let wasActive = isActive
        teardownWebView()
        if wasActive {
            failSession(code: .webContentTerminated, message: "语音采集组件已重启，请重试")
        }
    }

    // MARK: - WKScriptMessageHandler

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.name == Self.handlerName,
              let body = message.body as? [String: Any],
              let type = body["t"] as? String else {
            return
        }

        switch type {
        case "ready":
            isPageReady = true
            if pendingJSStart && isActive && !isFinishing {
                pendingJSStart = false
                webView?.evaluateJavaScript("window.__aipyStart()", completionHandler: nil)
            }

        case "started":
            guard isActive, !isFinishing else { return }
            delegate?.voiceSessionDidBeginListening()
            scheduleMaxDurationTimer(maxDuration: currentMaxDuration, generation: generation)

        case "pcm":
            guard isActive, !isFinishing,
                  let b64 = body["d"] as? String,
                  let data = Data(base64Encoded: b64) else {
                return
            }
            let rate = (body["r"] as? NSNumber)?.doubleValue ?? 48_000
            let level = (body["l"] as? NSNumber)?.floatValue ?? 0
            if let activeTranscriber = transcriber {
                activeTranscriber.appendPCM16(data, sampleRate: rate)
            } else {
                let chunkSeconds = Double(data.count / MemoryLayout<Int16>.size) / max(rate, 1)
                if bufferedSeconds < Self.maxBufferedSeconds {
                    bufferedChunks.append((data, rate))
                    bufferedSeconds += chunkSeconds
                }
            }
            delegate?.voiceSessionDidUpdateLevel(level)

        case "error":
            guard isActive else { return }
            let name = (body["name"] as? String) ?? ""
            let msg = (body["msg"] as? String) ?? "无法采集麦克风音频"
            let code: VoiceErrorCode = (name == "NotAllowedError" || name == "SecurityError")
                ? .microphoneDenied
                : .captureFailed
            failSession(code: code, message: msg)

        default:
            break
        }
    }
}
