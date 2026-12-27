import Darwin
import Foundation
import UIKit
import os

/// 可取消的异步操作句柄（供跨动态库边界取消端侧模型推理任务）
@objc(AIPinyinAuxCancellable)
public protocol AuxCancellable: AnyObject {
    func cancel()
}

/// 快捷设置面板里的原生 SwiftUI `Link` 覆盖层宿主接口：
/// 让键盘主二进制完全不链接 `SwiftUI.framework`，仅在用户点开设置面板时按需从 `AIPinyinAux.framework` 创建。
@objc(AIPinyinAuxLinkHostControlling)
public protocol AuxLinkHostControlling: AnyObject {
    @MainActor var viewController: UIViewController { get }
    @MainActor func update(destination: URL,
                           isInteractive: Bool,
                           accessibilityLabel: String,
                           accessibilityValue: String,
                           onPressChanged: @escaping (Bool) -> Void)
}

/// 语音输入失败码（键盘与 Aux 共用）
enum VoiceErrorCode: Int {
    case unsupported = 1
    case modelNotInstalled = 2
    case microphoneDenied = 3
    case captureFailed = 4
    case recognitionFailed = 5
    case webContentTerminated = 6
    case senseVoiceModelNotInstalled = 7
}

/// 跨模块传递的语音引擎标识（避免在 @objc 协议中暴露 Swift 枚举）
enum VoiceEngineKind: Int {
    case apple = 0
    case senseVoice = 1
    case qwen3ASR = 2
    case cloud = 3
}

/// 语音会话结束状态码（用于精准区分正常完成、无音频、转换失败、未听清、底层推理失败与无有效文字）
enum VoiceFinishStatus: Int {
    case ok = 0
    case noAudioCaptured = 1
    case audioProcessingFailed = 2
    case noSpeechDetected = 3
    case nativeRecognitionFailed = 4
    case noValidText = 5
    /// 已有部分片段成功识别并上屏，但存在其他片段底层识别失败
    case partialRecognitionFailure = 6
    case stagedForQwen = 7
}

/// 键盘扩展侧接收 Aux 语音会话状态与实时转写的回调协议
@objc(AIPinyinAuxVoiceSessionDelegate)
public protocol AuxVoiceSessionDelegate: AnyObject {
    @MainActor func voiceSessionDidBeginListening()
    @MainActor func voiceSessionDidUpdateTranscript(_ text: String)
    @MainActor func voiceSessionDidUpdateLevel(_ level: Float)
    @MainActor func voiceSessionDidFinish(transcript: String, status: Int)
    @MainActor func voiceSessionDidFail(code: Int, message: String)
}

/// 封装隐藏 WKWebView 收音 + 端侧识别（Apple Speech 或本地 SenseVoice）的跨模块语音会话接口
@objc(AIPinyinAuxVoiceSession)
public protocol AuxVoiceSession: AnyObject {
    /// 1×1 容器视图，内含隐藏 WKWebView；start 之前必须已挂进可见窗口
    @MainActor var captureView: UIView { get }
    @MainActor func start(localeIdentifier: String,
                          contextualStrings: [String],
                          maxDuration: TimeInterval,
                          engineMode: Int,
                          modelPath: String?, cloudConfiguration: Data?)
    /// 暂停或恢复收音（暂停期间静音麦克风并保留当前转写，恢复后继续追加）
    @MainActor func setPaused(_ paused: Bool)
    /// 停止收音 → 定稿 → 回调 voiceSessionDidFinish
    @MainActor func finish()
    /// 停止并丢弃，不回调 finish
    @MainActor func cancel()
}

/// `AIPinyinAux.framework` 提供的重型系统框架桥接入口（封装 `FoundationModels`、`SwiftUI`、`WebKit` 与 `Speech`）
@objc(AIPinyinAuxBridgeProtocol)
public protocol AuxBridgeProviding: AnyObject {
    init()
    /// 同步探测 Apple 端侧模型是否可用（调用方负责放到后台任务执行）
    func isAppleModelAvailable() -> Bool
    /// 创建并预热一个 Apple 端侧模型会话对象；不可用时返回 nil
    func prewarmAppleSession(instructions: String) -> AnyObject?
    /// 执行一次引导式候选选择，返回可取消句柄
    func chooseWithAppleModel(prompt: String,
                              options: [String],
                              instructions: String,
                              prewarmedSession: AnyObject?,
                              completion: @escaping @Sendable (String?, NSError?) -> Void) -> AuxCancellable
    /// 创建包裹原生 SwiftUI `Link` 的透明子控制器
    @MainActor
    func makeLinkHost(destination: URL,
                      isInteractive: Bool,
                      accessibilityLabel: String,
                      accessibilityValue: String,
                      onPressChanged: @escaping (Bool) -> Void) -> AuxLinkHostControlling
    /// 创建语音输入会话（内含隐藏 WKWebView 与端侧语音识别管线）
    @MainActor
    func makeVoiceSession(delegate: AuxVoiceSessionDelegate) -> AuxVoiceSession
    /// 用 Apple 端侧模型最小改动整理语音口语文本，返回可取消句柄
    func polishWithAppleModel(text: String,
                              instructions: String,
                              prewarmedSession: AnyObject?,
                              completion: @escaping @Sendable (String?, NSError?) -> Void) -> AuxCancellable
}

/// 按需加载 `AIPinyin.app/Frameworks/AIPinyinAux.framework` 并缓存桥接单例。
/// 冷启动呼出键盘的首帧路径绝不调用它，因此 `dyld` 启动期无需映射或初始化 `llama.cpp`、`FoundationModels`、`SwiftUI`。
enum AuxBridgeLoader {
    private static let lock = OSAllocatedUnfairLock<AuxBridgeProviding?>(initialState: nil)

    static func shared() -> AuxBridgeProviding? {
        if let existing = lock.withLock({ $0 }) {
            return existing
        }
        let loaded = instantiateBridge()
        return lock.withLock { state in
            if let existing = state {
                return existing
            }
            state = loaded
            return loaded
        }
    }

    /// 只把 AIPinyinAux.framework 映射进进程并暴露 C ABI 符号，不实例化 Swift 桥接对象。
    /// Nova/tree_lm 在键盘冷启动时调用：Rust 侧从全局符号表解析 nova_tree_*，
    /// 避免 Rust 自己 dlopen 框架带来的 dyld / 初始化风险。
    static func preloadNativeSymbols() {
        loadFrameworkIfNeeded()
    }

    private static func instantiateBridge() -> AuxBridgeProviding? {
        if let cls = NSClassFromString("AIPinyinAuxBridge") as? AuxBridgeProviding.Type {
            return cls.init()
        }
        loadFrameworkIfNeeded()
        guard let cls = NSClassFromString("AIPinyinAuxBridge") as? AuxBridgeProviding.Type else {
            return nil
        }
        return cls.init()
    }

    private static func loadFrameworkIfNeeded() {
        // 框架同时嵌在主 App 与键盘扩展里（自签名无共享权限时只 .appex 内有）。
        // Bundle.main 在扩展里可能是 .appex，也可能是宿主 App，全部候选都试一遍。
        let binary = "AIPinyinAux.framework/AIPinyinAux"
        let mainURL = Bundle.main.bundleURL
        let appURL = mainURL.deletingLastPathComponent().deletingLastPathComponent()
        var paths: [String] = [
            mainURL.appendingPathComponent("Frameworks/" + binary, isDirectory: false).path,
            appURL.appendingPathComponent("Frameworks/" + binary, isDirectory: false).path,
            mainURL.deletingLastPathComponent()
                .appendingPathComponent("Frameworks/" + binary, isDirectory: false).path,
            mainURL.appendingPathComponent("PlugIns/AIPinyinKeyboard.appex/Frameworks/" + binary, isDirectory: false).path,
            "@rpath/" + binary,
            "@executable_path/../../Frameworks/" + binary,
            "@executable_path/Frameworks/" + binary,
        ]
        if let privateFrameworks = Bundle.main.privateFrameworksURL {
            paths.append(privateFrameworks.appendingPathComponent(binary, isDirectory: false).path)
        }
        for path in paths {
            if path.withCString({ dlopen($0, RTLD_LAZY | RTLD_GLOBAL) }) != nil { return }
        }
    }
}
