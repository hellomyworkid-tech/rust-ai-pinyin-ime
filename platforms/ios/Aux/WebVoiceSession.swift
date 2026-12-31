import AVFoundation
import CoreMedia
import CoreVideo
import Foundation
import os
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

/// 语音收音期间防止屏幕自动变暗与锁屏（纯公开 API，零音频会话干扰，收音结束/取消/析构立即释放）：
/// 1. `ProcessInfo` `idleDisplaySleepDisabled` 系统活动断言；
/// 2. 挂载在可见 `captureView` 上的极小透明 `AVSampleBufferDisplayLayer`（`preventsDisplaySleepDuringVideoPlayback = true` + `CMTimebase` 播放态），
///    由 `MediaToolbox` 维持前台视频防息屏断言，弥补键盘扩展无法访问 `UIApplication.shared.isIdleTimerDisabled` 的限制。
@MainActor
private final class DisplayKeepAwake: @unchecked Sendable {
    private let layer = AVSampleBufferDisplayLayer()
    private var activity: NSObjectProtocol?
    private var timer: Timer?
    private var pixelBuffer: CVPixelBuffer?
    private var formatDesc: CMVideoFormatDescription?

    func attachIfNeeded(to hostView: UIView) {
        guard layer.superlayer == nil else { return }
        layer.frame = CGRect(x: 0, y: 0, width: 2, height: 2)
        layer.opacity = 0.01
        layer.videoGravity = .resize
        layer.preventsDisplaySleepDuringVideoPlayback = false
        hostView.layer.addSublayer(layer)
    }

    func start(in hostView: UIView) {
        stop()
        attachIfNeeded(to: hostView)

        activity = ProcessInfo.processInfo.beginActivity(
            options: [.userInitiated, .idleDisplaySleepDisabled],
            reason: "语音输入期间保持屏幕常亮"
        )

        var tb: CMTimebase?
        if CMTimebaseCreateWithSourceClock(
            allocator: kCFAllocatorDefault,
            sourceClock: CMClockGetHostTimeClock(),
            timebaseOut: &tb
        ) == noErr, let tb {
            CMTimebaseSetTime(tb, time: .zero)
            CMTimebaseSetRate(tb, rate: 1.0)
            layer.controlTimebase = tb
        }
        layer.preventsDisplaySleepDuringVideoPlayback = true
        enqueueKeepAwakeFrame()

        timer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.enqueueKeepAwakeFrame()
            }
        }
    }

    func stop() {
        timer?.invalidate()
        timer = nil

        layer.preventsDisplaySleepDuringVideoPlayback = false
        if let tb = layer.controlTimebase {
            CMTimebaseSetRate(tb, rate: 0.0)
        }
        layer.controlTimebase = nil
        layer.sampleBufferRenderer.flush(removingDisplayedImage: true, completionHandler: nil)
        layer.removeFromSuperlayer()

        if let act = activity {
            activity = nil
            ProcessInfo.processInfo.endActivity(act)
        }
    }

    private func enqueueKeepAwakeFrame() {
        guard ensureSampleResources(),
              let pb = pixelBuffer,
              let desc = formatDesc else {
            return
        }
        if layer.sampleBufferRenderer.requiresFlushToResumeDecoding {
            layer.sampleBufferRenderer.flush()
        }
        let pts = layer.controlTimebase.map { CMTimebaseGetTime($0) } ?? .zero
        var timing = CMSampleTimingInfo(
            duration: CMTime(seconds: 2, preferredTimescale: 600),
            presentationTimeStamp: pts,
            decodeTimeStamp: .invalid
        )
        var sampleBuffer: CMSampleBuffer?
        guard CMSampleBufferCreateForImageBuffer(
            allocator: kCFAllocatorDefault,
            imageBuffer: pb,
            dataReady: true,
            makeDataReadyCallback: nil,
            refcon: nil,
            formatDescription: desc,
            sampleTiming: &timing,
            sampleBufferOut: &sampleBuffer
        ) == noErr, let sampleBuffer else {
            return
        }
        if layer.sampleBufferRenderer.isReadyForMoreMediaData {
            layer.sampleBufferRenderer.enqueue(sampleBuffer)
        }
    }

    private func ensureSampleResources() -> Bool {
        if pixelBuffer != nil && formatDesc != nil {
            return true
        }
        var pb: CVPixelBuffer?
        let attrs: [CFString: Any] = [
            kCVPixelBufferIOSurfacePropertiesKey: [:] as [CFString: Any]
        ]
        guard CVPixelBufferCreate(
            kCFAllocatorDefault,
            2,
            2,
            kCVPixelFormatType_32BGRA,
            attrs as CFDictionary,
            &pb
        ) == kCVReturnSuccess, let pb else {
            return false
        }
        CVPixelBufferLockBaseAddress(pb, [])
        if let base = CVPixelBufferGetBaseAddress(pb) {
            memset(base, 0, CVPixelBufferGetDataSize(pb))
        }
        CVPixelBufferUnlockBaseAddress(pb, [])

        var desc: CMVideoFormatDescription?
        guard CMVideoFormatDescriptionCreateForImageBuffer(
            allocator: kCFAllocatorDefault,
            imageBuffer: pb,
            formatDescriptionOut: &desc
        ) == noErr, let desc else {
            return false
        }
        pixelBuffer = pb
        formatDesc = desc
        return true
    }
}

/// `WebVoiceSession` 内部使用的端侧语音转写器统一接口（由 `OnDeviceTranscriber` 与 `SenseVoiceTranscriber` 实现）。
@MainActor
private protocol VoiceStreamingTranscribing: AnyObject {
    func appendPCM16(_ data: Data, sampleRate: Double)
    func flushForPause()
    func finishWithOutcome() async -> (transcript: String, status: VoiceFinishStatus, diagnostics: String)
    func cancel() async
}

extension OnDeviceTranscriber: VoiceStreamingTranscribing {
    func finishWithOutcome() async -> (transcript: String, status: VoiceFinishStatus, diagnostics: String) {
        let text = await finish()
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let status: VoiceFinishStatus
        if !trimmed.isEmpty {
            status = .ok
        } else if receivedInputSamples == 0 {
            status = .noAudioCaptured
        } else if yieldedOutputSamples == 0 {
            status = .audioProcessingFailed
        } else {
            status = .noValidText
        }
        let diag = "inSamples=\(receivedInputSamples) outSamples=\(yieldedOutputSamples)"
        return (text, status, diag)
    }
}

extension SenseVoiceTranscriber: VoiceStreamingTranscribing {
    func finishWithOutcome() async -> (transcript: String, status: VoiceFinishStatus, diagnostics: String) {
        let summary = await finishWithSummary()
        let c = summary.chunkerDiagnostics
        let diag = String(
            format: "inChunks=%d inSamples=%d convSamples=%d segs=%d segSamples=%d nativeFail=%d emptyRet=%d filtEmpty=%d okSeg=%d peak=%d maxBP=%.5f floor=%.5f splitP=%d splitCap=%d flushP=%d emitF=%d rej=%d trim=%d tl=%@",
            summary.receivedChunks,
            summary.receivedInputSamples,
            summary.convertedSamples,
            summary.dispatchedSegments,
            summary.dispatchedSamples,
            summary.nativeFailureCount,
            summary.emptyReturnCount,
            summary.filteredEmptyCount,
            summary.meaningfulSegmentCount,
            c.maxPeak,
            c.maxVoicedBPRMS,
            c.estimatedSpeechBandFloorRMS,
            c.pauseSplitCount,
            c.hardCapSplitCount,
            c.pauseFlushCount,
            c.finishEmitCount,
            c.rejectedSegmentCount,
            c.silentTrimCount,
            summary.segmentTimeline
        )
        return (summary.transcript, summary.status, diag)
    }
}

/// 隐藏 WKWebView 收音 + 端侧识别会话（支持 Apple Speech 与本地 SenseVoice，运行在按需加载的 `AIPinyinAux.framework` 内）。
@objc(AIPinyinWebVoiceSession)
@MainActor
final class WebVoiceSession: NSObject, AuxVoiceSession, WKUIDelegate, WKNavigationDelegate, WKScriptMessageHandler {
    private static let handlerName = "voice"
    private static let maxBufferedSeconds: Double = 8.0
    private static let logger = Logger(subsystem: "com.zengji.aipinyin", category: "voice")

    private weak var delegate: AuxVoiceSessionDelegate?

    let captureView: UIView

    private let keepAwake = DisplayKeepAwake()
    private var webView: WKWebView?
    private var isPageReady = false
    private var pendingJSStart = false

    private var generation: UInt64 = 0
    private var isActive = false
    private var isPaused = false
    private var pendingPauseFlush = false
    private var isFinishing = false
    private var isDrainingJS = false
    private var activeEngineKind: VoiceEngineKind = .apple
    private var transcriber: (any VoiceStreamingTranscribing)?
    /// 正在收尾的识别器：收尾途中取消，让 SenseVoice 停下、放掉内存（Apple 的识别收尾时取消不了，会自己收完）
    private var finishingTranscriber: (any VoiceStreamingTranscribing)?
    private var prepareTask: Task<Void, Never>?
    private var maxDurationTimer: Timer?
    private var currentMaxDuration: TimeInterval = 180
    private var activeListeningStart: Date?
    private var accumulatedListeningDuration: TimeInterval = 0
    private var bufferedChunks: [(Data, Double)] = []
    private var bufferedSeconds: Double = 0
    private var receivedPCMPackets: Int = 0
    private var receivedPCMSamples: Int = 0
    private var droppedPrePrepareChunks: Int = 0
    private var droppedPrePrepareSamples: Int = 0
    private var lastSampleRate: Double = 0
    private var trackSettingsSummary: String = "unknown"

    init(delegate: AuxVoiceSessionDelegate) {
        self.delegate = delegate
        let container = UIView(frame: CGRect(x: 0, y: 0, width: 2, height: 2))
        container.backgroundColor = .clear
        container.isUserInteractionEnabled = false
        // 只用来录音，读屏扫不到
        container.accessibilityElementsHidden = true
        self.captureView = container
        super.init()
    }

    deinit {
        let box = keepAwake
        if Thread.isMainThread {
            MainActor.assumeIsolated {
                box.stop()
            }
        } else {
            Task { @MainActor in
                box.stop()
            }
        }
    }

    func start(localeIdentifier: String,
               contextualStrings: [String],
               maxDuration: TimeInterval,
               engineMode: Int,
               modelPath: String?) {
        stopActiveResources(notifyJS: isActive)

        generation &+= 1
        let gen = generation
        isActive = true
        isPaused = false
        pendingPauseFlush = false
        isFinishing = false
        isDrainingJS = false
        currentMaxDuration = maxDuration
        activeListeningStart = nil
        accumulatedListeningDuration = 0
        bufferedChunks.removeAll()
        bufferedSeconds = 0
        receivedPCMPackets = 0
        receivedPCMSamples = 0
        droppedPrePrepareChunks = 0
        droppedPrePrepareSamples = 0
        lastSampleRate = 0
        trackSettingsSummary = "unknown"

        keepAwake.start(in: captureView)
        ensureWebView()
        if isPageReady {
            pendingJSStart = false
            webView?.evaluateJavaScript("window.__aipyStart()", completionHandler: nil)
        } else {
            pendingJSStart = true
        }

        let engineKind = VoiceEngineKind(rawValue: engineMode) ?? .apple
        activeEngineKind = engineKind
        prepareTask = Task { @MainActor [weak self] in
            guard let self else { return }
            do {
                let created: any VoiceStreamingTranscribing
                switch engineKind {
                case .apple:
                    created = try await OnDeviceTranscriber.prepare(
                        localeIdentifier: localeIdentifier,
                        contextualStrings: contextualStrings
                    ) { [weak self] settled, pending in
                        guard let self, self.generation == gen, self.isActive else { return }
                        self.delegate?.voiceSessionDidUpdateTranscript(settled: settled, pending: pending)
                    }
                case .senseVoice:
                    guard let path = modelPath, !path.isEmpty else {
                        throw OnDeviceTranscriber.Failure.modelNotInstalled
                    }
                    created = try await SenseVoiceTranscriber.prepare(
                        modelPath: path
                    ) { [weak self] settled, pending in
                        guard let self, self.generation == gen, self.isActive else { return }
                        self.delegate?.voiceSessionDidUpdateTranscript(settled: settled, pending: pending)
                    }
                }

                guard self.generation == gen, self.isActive else {
                    await created.cancel()
                    return
                }

                self.transcriber = created
                self.prepareTask = nil
                let pending = self.bufferedChunks
                self.bufferedChunks.removeAll()
                self.bufferedSeconds = 0
                for (data, rate) in pending {
                    created.appendPCM16(data, sampleRate: rate)
                }

                // 若用户在模型 prepare 完成前就点了「完成」或「暂停」，就绪后立即补执行对应动作
                if self.isFinishing && !self.isDrainingJS {
                    self.pendingPauseFlush = false
                    self.finalizeTranscriberIfReady(generation: gen)
                } else if self.isPaused || self.pendingPauseFlush {
                    self.pendingPauseFlush = false
                    created.flushForPause()
                }
            } catch let failure as OnDeviceTranscriber.Failure {
                guard self.generation == gen, self.isActive else { return }
                switch failure {
                case .unsupported:
                    self.failSession(code: .unsupported, message: "这台设备不支持离线语音识别")
                case .modelNotInstalled:
                    if engineKind == .senseVoice {
                        self.failSession(code: .senseVoiceModelNotInstalled, message: "本地语音模型尚未下载")
                    } else {
                        self.failSession(code: .modelNotInstalled, message: "离线语音模型尚未下载")
                    }
                case .recognition(let msg):
                    self.failSession(code: .recognitionFailed, message: msg)
                }
            } catch {
                guard self.generation == gen, self.isActive else { return }
                self.failSession(code: .recognitionFailed, message: error.localizedDescription)
            }
        }
    }

    func setPaused(_ paused: Bool) {
        guard isActive, !isFinishing, isPaused != paused else { return }
        isPaused = paused
        if let wv = webView, isPageReady {
            wv.evaluateJavaScript(
                "window.__aipySetPaused && window.__aipySetPaused(\(paused ? "true" : "false"))",
                completionHandler: nil
            )
        }
        if paused {
            if let start = activeListeningStart {
                accumulatedListeningDuration += max(0, Date().timeIntervalSince(start))
                activeListeningStart = nil
            }
            stopTimer()
            if let activeTranscriber = transcriber {
                pendingPauseFlush = false
                activeTranscriber.flushForPause()
            } else {
                pendingPauseFlush = true
            }
        } else {
            pendingPauseFlush = false
            activeListeningStart = Date()
            let remaining = max(1, currentMaxDuration - accumulatedListeningDuration)
            scheduleMaxDurationTimer(maxDuration: remaining, generation: generation)
        }
    }

    func finish() {
        guard isActive, !isFinishing else { return }
        isPaused = false
        isFinishing = true
        keepAwake.stop()
        stopTimer()
        pendingJSStart = false

        let gen = generation
        if let wv = webView, isPageReady {
            isDrainingJS = true
            wv.evaluateJavaScript("window.__aipyStop && window.__aipyStop()") { [weak self] _, _ in
                Task { @MainActor [weak self] in
                    guard let self, self.generation == gen, self.isDrainingJS else { return }
                    self.isDrainingJS = false
                    self.finalizeTranscriberIfReady(generation: gen)
                }
            }
            // 兜底：若 WebContent 未在 150ms 内响应，不等直接进入识别定稿
            Task { @MainActor [weak self] in
                try? await Task.sleep(for: .milliseconds(150))
                guard let self, self.generation == gen, self.isDrainingJS else { return }
                self.isDrainingJS = false
                self.finalizeTranscriberIfReady(generation: gen)
            }
        } else {
            isDrainingJS = false
            finalizeTranscriberIfReady(generation: gen)
        }
    }

    private func finalizeTranscriberIfReady(generation gen: UInt64) {
        guard generation == gen, isActive, isFinishing, !isDrainingJS else { return }
        if let activeTranscriber = transcriber {
            transcriber = nil
            finishingTranscriber = activeTranscriber
            let engineName = activeEngineKind == .senseVoice ? "senseVoice" : "apple"
            let rxPackets = receivedPCMPackets
            let rxSamples = receivedPCMSamples
            let dropChunks = droppedPrePrepareChunks
            let dropSamples = droppedPrePrepareSamples
            let rate = lastSampleRate
            let trackInfo = trackSettingsSummary
            Task { @MainActor [weak self] in
                let outcome = await activeTranscriber.finishWithOutcome()
                guard let self else { return }
                if self.finishingTranscriber === activeTranscriber { self.finishingTranscriber = nil }
                guard self.generation == gen else { return }
                let resolvedStatus: VoiceFinishStatus
                if outcome.transcript.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && rxSamples == 0 {
                    resolvedStatus = .noAudioCaptured
                } else {
                    resolvedStatus = outcome.status
                }
                Self.logSessionMetrics(
                    engine: engineName,
                    sampleRate: rate,
                    trackSettings: trackInfo,
                    receivedPackets: rxPackets,
                    receivedSamples: rxSamples,
                    droppedChunks: dropChunks,
                    droppedSamples: dropSamples,
                    transcriberDiag: outcome.diagnostics,
                    status: resolvedStatus,
                    transcriptCharCount: outcome.transcript.count
                )
                self.keepAwake.stop()
                self.isActive = false
                self.isFinishing = false
                self.delegate?.voiceSessionDidFinish(
                    transcript: outcome.transcript,
                    status: resolvedStatus.rawValue
                )
            }
        } else if prepareTask == nil {
            let status: VoiceFinishStatus = receivedPCMSamples == 0 ? .noAudioCaptured : .audioProcessingFailed
            Self.logSessionMetrics(
                engine: activeEngineKind == .senseVoice ? "senseVoice" : "apple",
                sampleRate: lastSampleRate,
                trackSettings: trackSettingsSummary,
                receivedPackets: receivedPCMPackets,
                receivedSamples: receivedPCMSamples,
                droppedChunks: droppedPrePrepareChunks,
                droppedSamples: droppedPrePrepareSamples,
                transcriberDiag: "transcriber=nil",
                status: status,
                transcriptCharCount: 0
            )
            keepAwake.stop()
            isActive = false
            isFinishing = false
            delegate?.voiceSessionDidFinish(transcript: "", status: status.rawValue)
        }
    }

    private static func logSessionMetrics(
        engine: String,
        sampleRate: Double,
        trackSettings: String,
        receivedPackets: Int,
        receivedSamples: Int,
        droppedChunks: Int,
        droppedSamples: Int,
        transcriberDiag: String,
        status: VoiceFinishStatus,
        transcriptCharCount: Int
    ) {
        let ver = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?"
        // 仅记录数值与状态码，绝不记录原始音频或任何识别文本
        logger.info(
            "voice_finish ver=\(ver, privacy: .public) engine=\(engine, privacy: .public) sr=\(Int(sampleRate)) track=\(trackSettings, privacy: .public) rxPkt=\(receivedPackets) rxSmp=\(receivedSamples) dropClk=\(droppedChunks) dropSmp=\(droppedSamples) \(transcriberDiag, privacy: .public) status=\(status.rawValue) chars=\(transcriptCharCount)"
        )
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

        let wv = WKWebView(frame: CGRect(x: 0, y: 0, width: 2, height: 2), configuration: config)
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
        keepAwake.stop()
        stopTimer()
        isActive = false
        isPaused = false
        pendingPauseFlush = false
        isFinishing = false
        isDrainingJS = false
        pendingJSStart = false
        activeListeningStart = nil
        accumulatedListeningDuration = 0
        bufferedChunks.removeAll()
        bufferedSeconds = 0
        receivedPCMPackets = 0
        receivedPCMSamples = 0
        droppedPrePrepareChunks = 0
        droppedPrePrepareSamples = 0
        lastSampleRate = 0
        trackSettingsSummary = "unknown"
        prepareTask?.cancel()
        prepareTask = nil
        if notifyJS { stopCapture() }
        if let active = transcriber ?? finishingTranscriber {
            transcriber = nil
            finishingTranscriber = nil
            Task { await active.cancel() }
        }
    }

    private func stopCapture() {
        webView?.evaluateJavaScript("window.__aipyStop && window.__aipyStop()", completionHandler: nil)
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
                guard let self, self.generation == gen else { return }
                self.recordingEnded(.limitReached)
            }
        }
    }

    private func recordingEnded(_ reason: VoiceStopReason) {
        guard isActive, !isFinishing else { return }
        delegate?.voiceSessionDidStopRecording(reason: reason.rawValue)
        finish()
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
        teardownWebView()
        guard isActive else { return }
        guard isFinishing else {
            if receivedPCMSamples > 0 {
                // 录到的先识别完，和麦克风被收走一样
                recordingEnded(.captureEnded)
            } else {
                failSession(code: .webContentTerminated, message: "语音采集组件已重启，请重试")
            }
            return
        }
        // 已经说完了，不再需要网页：不等它交最后一点声音，收到的照样识别完
        guard isDrainingJS else { return }
        isDrainingJS = false
        finalizeTranscriberIfReady(generation: generation)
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
            guard isActive, !isFinishing else {
                stopCapture()
                return
            }
            if let rate = (body["rate"] as? NSNumber)?.doubleValue, rate > 0 {
                lastSampleRate = rate
            }
            if let ts = body["trackSettings"] as? [String: Any] {
                let sr = (ts["sampleRate"] as? NSNumber)?.intValue ?? 0
                let ch = (ts["channelCount"] as? NSNumber)?.intValue ?? 0
                let agc = (ts["autoGainControl"] as? NSNumber).map { $0.boolValue ? "1" : "0" } ?? "?"
                let ns = (ts["noiseSuppression"] as? NSNumber).map { $0.boolValue ? "1" : "0" } ?? "?"
                let ec = (ts["echoCancellation"] as? NSNumber).map { $0.boolValue ? "1" : "0" } ?? "?"
                trackSettingsSummary = "sr=\(sr),ch=\(ch),agc=\(agc),ns=\(ns),ec=\(ec)"
            }
            if isPaused, let wv = webView {
                wv.evaluateJavaScript("window.__aipySetPaused && window.__aipySetPaused(true)", completionHandler: nil)
            } else {
                activeListeningStart = Date()
                let remaining = max(1, currentMaxDuration - accumulatedListeningDuration)
                scheduleMaxDurationTimer(maxDuration: remaining, generation: generation)
            }
            delegate?.voiceSessionDidBeginListening()

        case "pcm":
            if !isActive { stopCapture() }
            guard isActive, !isPaused, (!isFinishing || isDrainingJS),
                  let b64 = body["d"] as? String,
                  let data = Data(base64Encoded: b64) else {
                return
            }
            let rate = (body["r"] as? NSNumber)?.doubleValue ?? 48_000
            let level = (body["l"] as? NSNumber)?.floatValue ?? 0
            let sampleCount = data.count / MemoryLayout<Int16>.size
            lastSampleRate = rate
            receivedPCMPackets += 1
            receivedPCMSamples += sampleCount
            var accepted = true
            if let activeTranscriber = transcriber {
                activeTranscriber.appendPCM16(data, sampleRate: rate)
            } else {
                let chunkSeconds = Double(sampleCount) / max(rate, 1)
                if bufferedSeconds < Self.maxBufferedSeconds {
                    bufferedChunks.append((data, rate))
                    bufferedSeconds += chunkSeconds
                } else {
                    accepted = false
                    droppedPrePrepareChunks += 1
                    droppedPrePrepareSamples += sampleCount
                }
            }
            if accepted {
                delegate?.voiceSessionDidUpdateLevel(level)
            }

        case "error":
            guard isActive else { return }
            let name = (body["name"] as? String) ?? ""
            let msg = (body["msg"] as? String) ?? "无法采集麦克风音频"
            let code: VoiceErrorCode = (name == "NotAllowedError" || name == "SecurityError")
                ? .microphoneDenied
                : .captureFailed
            failSession(code: code, message: msg)

        case "ended":
            recordingEnded(.captureEnded)

        default:
            break
        }
    }
}
