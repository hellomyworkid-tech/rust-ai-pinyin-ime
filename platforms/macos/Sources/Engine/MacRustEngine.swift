import Foundation
import ImeFFI

/// 宿主应用识别：按 Bundle ID 自动切换解码语义场景与默认英文策略。
enum SceneDetector {
    private static let codeEditorBundles: Set<String> = [
        "com.apple.dt.Xcode",
        "com.microsoft.VSCode",
        "com.microsoft.VSCodeInsiders",
        "com.todesktop.230313mzl4w4u92", // Cursor
        "dev.zed.Zed",
        "com.exafunction.windsurf",
        "com.apple.Terminal",
        "com.googlecode.iterm2",
        "dev.warp.Warp-Stable",
        "com.mitchellh.ghostty",
        "net.kovidgoyal.kitty",
        "com.github.wez.wezterm",
        "com.sublimetext.4",
        "com.jetbrains.intellij",
        "com.jetbrains.pycharm",
        "com.jetbrains.rustrover",
        "com.jetbrains.goland",
        "com.jetbrains.WebStorm",
        "com.jetbrains.CLion",
    ]

    private static let chatBundles: Set<String> = [
        "com.tencent.xinWeChat",
        "com.tencent.qq",
        "com.apple.MobileSMS",
        "com.tinyspeck.slackmacgap",
        "ru.keepcoder.Telegram",
        "com.hnc.Discord",
        "com.bytedance.feishu",
        "com.electron.lark",
        "com.alibaba.DingTalkMac",
        "com.tencent.WeWorkMac",
    ]

    private static let documentBundles: Set<String> = [
        "com.apple.iWork.Pages",
        "com.microsoft.Word",
        "com.apple.Notes",
        "md.obsidian",
        "notion.id",
        "abnerworks.Typora",
        "net.shinyfrog.bear",
        "com.apple.TextEdit",
    ]

    static func scene(for bundleIdentifier: String?) -> MacAppScene {
        guard let id = bundleIdentifier, !id.isEmpty else { return .general }
        if codeEditorBundles.contains(id) || id.hasPrefix("com.jetbrains.") {
            return .codeEditor
        }
        if chatBundles.contains(id) {
            return .chat
        }
        if documentBundles.contains(id) {
            return .document
        }
        return .general
    }

    static func shouldAutoEnglish(bundleIdentifier: String?, configuredIDs: [String]) -> Bool {
        guard let id = bundleIdentifier, !id.isEmpty else { return false }
        return configuredIDs.contains { $0.caseInsensitiveCompare(id) == .orderedSame }
    }
}

/// Rust `ime-ffi` 引擎的线程安全 macOS 封装（自带进程内 llama.cpp 打分与宿主选词回调）。
final class MacRustEngine {
    enum Failure: Error, LocalizedError {
        case abiMismatch(library: Int32, header: Int32)
        case creationFailed(String)
        case llmLoadFailed(String)

        var errorDescription: String? {
            switch self {
            case .abiMismatch(let lib, let hdr):
                return "ime-ffi ABI 版本不匹配（库 \(lib)，头文件 \(hdr)）"
            case .creationFailed(let msg), .llmLoadFailed(let msg):
                return msg
            }
        }
    }

    private let handle: OpaquePointer

    var onAINotify: (() -> Void)? {
        didSet { installNotifyCallback() }
    }

    var onChoiceRequest: ((MacChoiceRequest) -> Void)? {
        didSet { installChooserCallback() }
    }

    var onChoiceCancel: ((UInt64) -> Void)? {
        didSet { installChooserCallback() }
    }

    static var supportsLocalLLM: Bool { ime_llm_supported() }

    init(lexiconURL: URL, userDictionaryURL: URL?) throws {
        let libABI = ime_ffi_abi_version()
        guard libABI == IME_FFI_ABI_VERSION else {
            throw Failure.abiMismatch(library: libABI, header: IME_FFI_ABI_VERSION)
        }
        var errPtr: UnsafeMutablePointer<CChar>?
        let raw: OpaquePointer? = lexiconURL.path.withCString { lex in
            if let userPath = userDictionaryURL?.path {
                return userPath.withCString { ime_engine_new(lex, $0, &errPtr) }
            }
            return ime_engine_new(lex, nil, &errPtr)
        }
        guard let raw else {
            let msg = errPtr.map { ptr -> String in
                defer { ime_string_free(ptr) }
                return String(cString: ptr)
            } ?? "无法创建引擎"
            throw Failure.creationFailed(msg)
        }
        self.handle = raw
    }

    deinit {
        ime_engine_set_ai_notify(handle, nil, nil)
        ime_engine_set_chooser(handle, nil, nil)
        ime_engine_free(handle)
    }

    var isComposing: Bool { ime_engine_is_composing(handle) }
    var isEnglish: Bool { ime_engine_is_english(handle) }
    var isLLMLoaded: Bool { ime_engine_llm_loaded(handle) }
    var isAIPending: Bool { ime_engine_ai_pending(handle) }
    var userDictCount: Int { Int(ime_engine_user_dict_count(handle)) }
    static var residentFootprintBytes: UInt64 { ime_phys_footprint() }

    nonisolated static func generateWithLocalModel(
        modelURL: URL,
        loraURL: URL? = nil,
        loraScale: Float = 1.0,
        prompt: String,
        contextSize: Int32 = 768,
        maxTokens: Int32 = 160,
        stop: String? = "<|im_end|>"
    ) -> String? {
        guard ime_llm_supported(), !prompt.isEmpty else { return nil }
        var errorMessage: UnsafeMutablePointer<CChar>?
        let raw: UnsafeMutablePointer<CChar>? = modelURL.path.withCString { modelC in
            prompt.withCString { promptC in
                let invoke: (UnsafePointer<CChar>?, UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar>? = { loraC, stopC in
                    ime_local_llm_generate(
                        modelC,
                        loraC,
                        loraScale,
                        promptC,
                        contextSize,
                        maxTokens,
                        stopC,
                        &errorMessage
                    )
                }
                if let loraPath = loraURL?.path, !loraPath.isEmpty {
                    return loraPath.withCString { loraC in
                        if let stop, !stop.isEmpty {
                            return stop.withCString { stopC in invoke(loraC, stopC) }
                        }
                        return invoke(loraC, nil)
                    }
                } else if let stop, !stop.isEmpty {
                    return stop.withCString { stopC in invoke(nil, stopC) }
                } else {
                    return invoke(nil, nil)
                }
            }
        }
        if let errorMessage {
            ime_string_free(errorMessage)
        }
        guard let raw else { return nil }
        defer { ime_string_free(raw) }
        return String(cString: raw)
    }

    nonisolated static func cancelLocalModelGeneration() {
        ime_local_llm_cancel_generate()
    }

    @discardableResult
    func handle(_ key: MacIMEKey) -> MacIMEResult {
        let (kind, value): (Int32, UInt32) = {
            switch key {
            case .character(let ch): return (Int32(IME_KEY_CHAR), ch.unicodeScalars.first?.value ?? 0)
            case .spaceSelected: return (Int32(IME_KEY_SPACE_SELECTED), 0)
            case .enter: return (Int32(IME_KEY_ENTER), 0)
            case .backspace: return (Int32(IME_KEY_BACKSPACE), 0)
            case .deleteForward: return (Int32(IME_KEY_DELETE), 0)
            case .escape: return (Int32(IME_KEY_ESCAPE), 0)
            case .tab: return (Int32(IME_KEY_TAB), 0)
            case .shiftTab: return (Int32(IME_KEY_SHIFT_TAB), 0)
            case .toggleEnglish: return (Int32(IME_KEY_TOGGLE_ENGLISH), 0)
            case .pageUp: return (Int32(IME_KEY_PAGE_UP), 0)
            case .pageDown: return (Int32(IME_KEY_PAGE_DOWN), 0)
            case .up: return (Int32(IME_KEY_UP), 0)
            case .down: return (Int32(IME_KEY_DOWN), 0)
            case .digit(let d): return (Int32(IME_KEY_DIGIT), d)
            case .cursorLeft: return (Int32(IME_KEY_CURSOR_LEFT), 0)
            case .cursorRightSyllable: return (Int32(IME_KEY_CURSOR_RIGHT), 0)
            case .cursorRightChar: return (Int32(IME_KEY_CURSOR_RIGHT_CHAR), 0)
            case .home: return (Int32(IME_KEY_HOME), 0)
            case .end: return (Int32(IME_KEY_END), 0)
            }
        }()
        return decodeResult(ime_engine_key(handle, kind, value))
    }

    @discardableResult
    func selectCandidate(at globalIndex: Int) -> MacIMEResult {
        guard globalIndex >= 0 else { return .passThrough }
        return decodeResult(ime_engine_select_candidate(handle, UInt32(globalIndex)))
    }

    @discardableResult
    func tapSyllable(at index: Int) -> MacIMEResult {
        guard index >= 0 else { return .passThrough }
        return decodeResult(ime_engine_tap_syllable(handle, UInt32(index)))
    }

    @discardableResult
    func commitFullSentence() -> MacIMEResult {
        decodeResult(ime_engine_commit_full_sentence(handle))
    }

    @discardableResult
    func setEnglish(_ english: Bool) -> MacIMEResult {
        decodeResult(ime_engine_set_english(handle, english))
    }

    func currentView() -> MacIMEView {
        decodeView(ime_engine_view(handle))
    }

    func refreshAfterAIDesktop() -> MacIMEView {
        decodeView(ime_engine_refresh_after_ai_desktop(handle))
    }

    func setContext(_ textBeforeCursor: String?) {
        if let textBeforeCursor {
            textBeforeCursor.withCString { ime_engine_set_context(handle, $0) }
        } else {
            ime_engine_set_context(handle, nil)
        }
    }

    func reset() {
        ime_engine_reset(handle)
    }

    @discardableResult
    func reloadUserDict() -> Bool {
        ime_engine_reload_user_dict(handle) == 1
    }

    func apply(settings: MacSettings, scene: MacAppScene) {
        let payload: [String: Any] = [
            "fuzzy": [
                "z_zh": settings.fuzzy.zZh,
                "c_ch": settings.fuzzy.cCh,
                "s_sh": settings.fuzzy.sSh,
                "n_l": settings.fuzzy.nL,
                "f_h": settings.fuzzy.fH,
                "in_ing": settings.fuzzy.inIng,
                "en_eng": settings.fuzzy.enEng,
                "an_ang": settings.fuzzy.anAng,
                "typo_correction": settings.fuzzy.typoCorrection,
            ],
            "page_size": settings.appearance.pageSize,
            "scene": scene.rawValue,
            "context_memory": settings.input.contextMemory,
            "emoji": settings.input.emojiCandidates,
            "touch_syllable_editing": false,
            "ghost_text": false,
            "chooser_memory": "taught",
        ]
        guard let data = try? JSONSerialization.data(withJSONObject: payload),
              let json = String(data: data, encoding: .utf8) else { return }
        _ = json.withCString { ime_engine_configure(handle, $0) }
    }

    func setScene(_ scene: MacAppScene) {
        let json = "{\"scene\":\"\(scene.rawValue)\"}"
        _ = json.withCString { ime_engine_configure(handle, $0) }
    }

    /// 在后台线程加载 GGUF 本地模型（不会阻塞按键）
    func loadLLM(at url: URL, threads: Int32 = 0) throws {
        var errPtr: UnsafeMutablePointer<CChar>?
        let code = url.path.withCString { ime_engine_load_llm(handle, $0, threads, &errPtr) }
        guard code == 0 else {
            let msg = errPtr.map { ptr -> String in
                defer { ime_string_free(ptr) }
                return String(cString: ptr)
            } ?? "模型加载失败"
            throw Failure.llmLoadFailed(msg)
        }
    }

    func unloadLLM() {
        ime_engine_unload_llm(handle)
    }

    @discardableResult
    func deliverChoice(id: UInt64, text: String?) -> Int32 {
        if let text {
            return text.withCString { ime_engine_deliver_choice(handle, id, $0) }
        }
        return ime_engine_deliver_choice(handle, id, nil)
    }

    private func installNotifyCallback() {
        if onAINotify == nil {
            ime_engine_set_ai_notify(handle, nil, nil)
            return
        }
        let userPtr = Unmanaged.passUnretained(self).toOpaque()
        ime_engine_set_ai_notify(handle, { ctx in
            guard let ctx else { return }
            let engine = Unmanaged<MacRustEngine>.fromOpaque(ctx).takeUnretainedValue()
            engine.onAINotify?()
        }, userPtr)
    }

    private func installChooserCallback() {
        if onChoiceRequest == nil && onChoiceCancel == nil {
            ime_engine_set_chooser(handle, nil, nil)
            return
        }
        let userPtr = Unmanaged.passUnretained(self).toOpaque()
        ime_engine_set_chooser(handle, { ctx, id, jsonPtr in
            guard let ctx else { return }
            let engine = Unmanaged<MacRustEngine>.fromOpaque(ctx).takeUnretainedValue()
            if let jsonPtr {
                let data = Data(bytes: jsonPtr, count: strlen(jsonPtr))
                if let req = MacIMEJSON.decodeChoiceRequest(data) {
                    engine.onChoiceRequest?(req)
                }
            } else {
                engine.onChoiceCancel?(id)
            }
        }, userPtr)
    }

    private func decodeResult(_ ptr: UnsafeMutablePointer<CChar>?) -> MacIMEResult {
        guard let ptr else { return .passThrough }
        defer { ime_string_free(ptr) }
        return MacIMEJSON.decodeResult(Data(bytes: ptr, count: strlen(ptr)))
    }

    private func decodeView(_ ptr: UnsafeMutablePointer<CChar>?) -> MacIMEView {
        guard let ptr else { return .idle }
        defer { ime_string_free(ptr) }
        return MacIMEJSON.decodeView(Data(bytes: ptr, count: strlen(ptr)))
    }
}
