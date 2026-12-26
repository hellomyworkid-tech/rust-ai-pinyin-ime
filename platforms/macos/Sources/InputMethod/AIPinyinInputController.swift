import AppKit
import Carbon
import InputMethodKit

/// macOS InputMethodKit 主控制器（Info.plist 的 InputMethodServerControllerClass）。
/// 负责键盘事件分发、中英 Shift 单击切换、智能标点、上文读取、Inline Marked Text 与毛玻璃候选窗联动。
@objc(AIPinyinInputController)
final class AIPinyinInputController: IMKInputController {
    private var shiftDetector = ShiftTapDetector()
    private var pendingRetroactiveDot = false
    private weak var activeClient: (any IMKTextInput & NSObjectProtocol)?

    override func recognizedEvents(_ sender: Any!) -> Int {
        Int(NSEvent.EventTypeMask.keyDown.rawValue | NSEvent.EventTypeMask.flagsChanged.rawValue)
    }

    override func activateServer(_ sender: Any!) {
        super.activateServer(sender)
        let client = sender as? (any IMKTextInput & NSObjectProtocol)
        activeClient = client
        shiftDetector.reset()
        pendingRetroactiveDot = false

        MainActor.assumeIsolated {
            let rt = IMEAppRuntime.shared
            rt.activeController = self
            rt.noteAIPinyinActivated()
            rt.settingsStore.reloadFromDiskIfNeeded()

            let bundleID = effectiveBundleIdentifier(for: client)
            rt.updateScene(for: bundleID)

            guard let engine = rt.engine else { return }
            _ = engine.reloadUserDict()

            let previousEnglish = engine.isEnglish
            let desiredEnglish = rt.resolveEnglishModeForClient(bundleIdentifier: bundleID)
            if previousEnglish != desiredEnglish {
                _ = engine.setEnglish(desiredEnglish)
                if rt.settings.appearance.showModeHUD, let client {
                    rt.modeHUD.show(
                        isEnglish: desiredEnglish,
                        near: caretRect(for: client),
                        theme: rt.settings.appearance.theme
                    )
                }
            }
            rt.refreshStats()
        }
    }

    override func deactivateServer(_ sender: Any!) {
        let client = (sender as? (any IMKTextInput & NSObjectProtocol)) ?? activeClient
        commitComposition(client)
        shiftDetector.reset()
        pendingRetroactiveDot = false
        MainActor.assumeIsolated {
            let rt = IMEAppRuntime.shared
            if rt.activeController === self {
                rt.candidatePanel.hide()
                rt.aiController.cancelActiveWork()
            }
        }
        super.deactivateServer(sender)
    }

    override func commitComposition(_ sender: Any!) {
        let client = (sender as? (any IMKTextInput & NSObjectProtocol)) ?? activeClient
        MainActor.assumeIsolated {
            let rt = IMEAppRuntime.shared
            guard let engine = rt.engine, engine.isComposing else {
                rt.candidatePanel.hide()
                return
            }
            let result = engine.commitFullSentence()
            switch result {
            case .commit(let text, _, _):
                insertCommittedText(text, into: client)
            default:
                clearMarkedText(in: client)
            }
            engine.reset()
            rt.candidatePanel.hide()
            rt.refreshStats()
        }
    }

    override func handle(_ event: NSEvent!, client sender: Any!) -> Bool {
        guard let event else { return false }
        let client = (sender as? (any IMKTextInput & NSObjectProtocol)) ?? activeClient
        activeClient = client

        if event.type == .flagsChanged {
            return handleFlagsChanged(event, client: client)
        }
        guard event.type == .keyDown else {
            return false
        }
        shiftDetector.noteKeyDown()
        return handleKeyDown(event, client: client)
    }

    override func menu() -> NSMenu! {
        let menu = NSMenu(title: "AI 拼音")
        MainActor.assumeIsolated {
            let rt = IMEAppRuntime.shared

            let modeTitle = rt.isEnglishMode ? "切换为中文输入（当前：英文）" : "切换为英文输入（当前：中文）"
            let toggleItem = NSMenuItem(title: modeTitle, action: #selector(toggleLanguageFromMenu(_:)), keyEquivalent: "")
            toggleItem.target = self
            menu.addItem(toggleItem)

            menu.addItem(.separator())

            let prefItem = NSMenuItem(title: "偏好设置…", action: #selector(showPreferences(_:)), keyEquivalent: ",")
            prefItem.target = self
            menu.addItem(prefItem)

            let lexStatus = rt.lexiconSource?.summary ?? "词库未加载"
            let lexItem = NSMenuItem(title: lexStatus, action: nil, keyEquivalent: "")
            lexItem.isEnabled = false
            menu.addItem(lexItem)

            if rt.downloader.lexiconState != .downloaded {
                let hasUpdate: Bool = {
                    if case .full(_, _, isLatest: false) = rt.lexiconSource { return true }
                    return false
                }()
                let idleTitle = hasUpdate
                    ? "立即更新完整词库（\(MacLexiconCatalog.current.version)）"
                    : "立即下载完整词库（\(MacLexiconCatalog.current.version)）"
                let dlTitle = rt.downloader.lexiconState.isBusy ? (rt.downloadBannerText ?? "正在下载完整词库…") : idleTitle
                let dlItem = NSMenuItem(title: dlTitle, action: #selector(triggerLexiconDownloadFromMenu(_:)), keyEquivalent: "")
                dlItem.target = self
                dlItem.isEnabled = !rt.downloader.lexiconState.isBusy
                menu.addItem(dlItem)
            }

            let reloadItem = NSMenuItem(title: "重载个人词库（已学 \(rt.userDictCount) 词）", action: #selector(reloadUserDictFromMenu(_:)), keyEquivalent: "")
            reloadItem.target = self
            menu.addItem(reloadItem)
        }
        return menu
    }

    @objc override func showPreferences(_ sender: Any!) {
        MainActor.assumeIsolated {
            IMEAppRuntime.shared.showPreferences()
        }
    }

    @objc private func toggleLanguageFromMenu(_ sender: Any?) {
        MainActor.assumeIsolated {
            toggleChineseEnglish(client: activeClient, showHUD: true)
        }
    }

    @objc private func triggerLexiconDownloadFromMenu(_ sender: Any?) {
        MainActor.assumeIsolated {
            IMEAppRuntime.shared.downloader.startLexiconDownload()
        }
    }

    @objc private func reloadUserDictFromMenu(_ sender: Any?) {
        MainActor.assumeIsolated {
            _ = IMEAppRuntime.shared.engine?.reloadUserDict()
            IMEAppRuntime.shared.refreshStats()
        }
    }

    // MARK: - 来自悬浮窗的鼠标操作与异步 AI 刷新

    @MainActor
    func handlePanelCandidateClick(globalIndex: Int) {
        guard let engine = IMEAppRuntime.shared.engine else { return }
        let res = engine.selectCandidate(at: globalIndex)
        apply(result: res, client: activeClient)
    }

    @MainActor
    func handlePanelSyllableTap(index: Int) {
        guard let engine = IMEAppRuntime.shared.engine else { return }
        let res = engine.tapSyllable(at: index)
        apply(result: res, client: activeClient)
    }

    @MainActor
    func handlePanelCommitFullSentence() {
        guard let engine = IMEAppRuntime.shared.engine else { return }
        let res = engine.commitFullSentence()
        apply(result: res, client: activeClient)
    }

    @MainActor
    func handlePanelPageUp() {
        guard let engine = IMEAppRuntime.shared.engine else { return }
        apply(result: engine.handle(.pageUp), client: activeClient)
    }

    @MainActor
    func handlePanelPageDown() {
        guard let engine = IMEAppRuntime.shared.engine else { return }
        apply(result: engine.handle(.pageDown), client: activeClient)
    }

    @MainActor
    func handleAsyncAIRefresh() {
        let rt = IMEAppRuntime.shared
        guard let engine = rt.engine, engine.isComposing else { return }
        let view = engine.refreshAfterAIDesktop()
        render(view: view, client: activeClient)
    }

    @MainActor
    func refreshUIFromCurrentEngine() {
        let rt = IMEAppRuntime.shared
        guard let engine = rt.engine, engine.isComposing else {
            rt.candidatePanel.hide()
            return
        }
        render(view: engine.currentView(), client: activeClient)
    }

    @MainActor
    func resetTransientInputStateForSleepWake() {
        shiftDetector.reset()
        pendingRetroactiveDot = false
    }

    // MARK: - 键盘事件核心处理

    private func handleFlagsChanged(_ event: NSEvent, client: (any IMKTextInput & NSObjectProtocol)?) -> Bool {
        let suppress = MainActor.assumeIsolated {
            IMEAppRuntime.shared.shouldSuppressShiftTapNow()
        }
        if suppress {
            shiftDetector.reset()
            return false
        }
        let toggled = shiftDetector.handleFlagsChanged(
            modifierFlags: event.modifierFlags,
            keyCode: event.keyCode,
            timestamp: event.timestamp
        )
        guard toggled else { return false }
        MainActor.assumeIsolated {
            guard IMEAppRuntime.shared.settings.input.shiftTogglesEnglish else { return }
            toggleChineseEnglish(client: client, showHUD: true)
        }
        return false
    }

    private func handleKeyDown(_ event: NSEvent, client: (any IMKTextInput & NSObjectProtocol)?) -> Bool {
        MainActor.assumeIsolated {
            let rt = IMEAppRuntime.shared
            guard let engine = rt.engine else { return false }

            let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            let hasCmd = mods.contains(.command)
            let hasCtrl = mods.contains(.control)
            let hasOpt = mods.contains(.option)
            let hasShift = mods.contains(.shift)
            let capsLock = mods.contains(.capsLock)

            // ⌘ 快捷键永远放行给宿主应用（⌘C / ⌘V / ⌘S / ⌘Space 等）
            if hasCmd {
                return false
            }

            let keyCode = event.keyCode
            let chars = event.characters ?? ""
            let charsIgnoringMods = event.charactersIgnoringModifiers ?? ""

            if engine.isComposing {
                return handleComposingKeyDown(
                    keyCode: keyCode,
                    chars: chars,
                    charsIgnoringMods: charsIgnoringMods,
                    hasCtrl: hasCtrl,
                    hasOpt: hasOpt,
                    hasShift: hasShift,
                    engine: engine,
                    settings: rt.settings,
                    client: client
                )
            }

            // 空闲态：带 Control / Option 的快捷键一律放行
            if hasCtrl || hasOpt {
                pendingRetroactiveDot = false
                return false
            }

            // 英文直通模式或 CapsLock 开启时全部原样放行
            if engine.isEnglish || capsLock {
                pendingRetroactiveDot = false
                return false
            }

            // 仅小写英文字母 a-z 开启拼音组合；大写字母（Shift+A）空闲态直通英文
            if !hasShift, chars.count == 1, let ch = chars.first, ch >= "a" && ch <= "z" {
                let ctx = readContextBeforeCursor(client: client)
                engine.setContext(ctx)
                let res = engine.handle(.character(ch))
                return apply(result: res, client: client)
            }

            // 智能中文标点映射（空闲态）
            if rt.settings.input.smartPunctuation,
               chars.count == 1,
               let mapped = mapChinesePunctuationIfApplicable(chars, client: client)
            {
                let ctx = readContextBeforeCursor(client: client)
                if chars == "." && mapped == "。" && PunctuationMap.canRetroactivelyConvertDot(contextBefore: ctx) {
                    pendingRetroactiveDot = true
                } else {
                    pendingRetroactiveDot = false
                }
                insertCommittedText(mapped, into: client)
                return true
            }

            pendingRetroactiveDot = false
            return false
        }
    }

    @MainActor
    private func handleComposingKeyDown(
        keyCode: UInt16,
        chars: String,
        charsIgnoringMods: String,
        hasCtrl: Bool,
        hasOpt: Bool,
        hasShift: Bool,
        engine: MacRustEngine,
        settings: MacSettings,
        client: (any IMKTextInput & NSObjectProtocol)?
    ) -> Bool {
        // 组合中仅允许 Ctrl/Opt + 左右方向键按音节跳转；其他 Ctrl/Opt 组合放行
        if hasCtrl || hasOpt {
            if keyCode == 123 { // Left
                return apply(result: engine.handle(.cursorLeft), client: client)
            }
            if keyCode == 124 { // Right
                return apply(result: engine.handle(.cursorRightSyllable), client: client)
            }
            return false
        }

        switch keyCode {
        case 49: // Space
            return apply(result: engine.handle(.spaceSelected), client: client)
        case 36, 76: // Return / Keypad Enter
            return apply(result: engine.handle(.enter), client: client)
        case 53: // Escape
            let res = engine.handle(.escape)
            _ = apply(result: res, client: client)
            return true
        case 51: // Backspace
            return apply(result: engine.handle(.backspace), client: client)
        case 117: // Forward Delete
            return apply(result: engine.handle(.deleteForward), client: client)
        case 48: // Tab
            return apply(result: engine.handle(.tab), client: client)
        case 126: // Up
            return apply(result: engine.handle(.up), client: client)
        case 125: // Down
            return apply(result: engine.handle(.down), client: client)
        case 123: // Left
            return apply(result: engine.handle(.cursorLeft), client: client)
        case 124: // Right (桌面端默认逐字右移，便于音节内部改错)
            return apply(result: engine.handle(.cursorRightChar), client: client)
        case 115: // Home
            return apply(result: engine.handle(.home), client: client)
        case 119: // End
            return apply(result: engine.handle(.end), client: client)
        case 116: // PageUp
            return apply(result: engine.handle(.pageUp), client: client)
        case 121: // PageDown
            return apply(result: engine.handle(.pageDown), client: client)
        default:
            break
        }

        // 数字键 1..9 直接选当前页第 N 项（未按 Shift）
        if !hasShift, chars.count == 1, let ch = chars.first, let digit = ch.wholeNumberValue, (1...9).contains(digit) {
            return apply(result: engine.handle(.digit(UInt32(digit))), client: client)
        }

        // - / = 翻页（未按 Shift）
        if !hasShift, settings.input.minusEqualPaging {
            if charsIgnoringMods == "-" {
                return apply(result: engine.handle(.pageUp), client: client)
            }
            if charsIgnoringMods == "=" {
                return apply(result: engine.handle(.pageDown), client: client)
            }
        }

        // , / . 翻页（若用户在偏好设置中开启）
        if !hasShift, settings.input.commaPeriodPaging {
            if chars == "," {
                return apply(result: engine.handle(.pageUp), client: client)
            }
            if chars == "." {
                return apply(result: engine.handle(.pageDown), client: client)
            }
        }

        // 拼音字母（含输入中途的大写字母用于中英混输词边界）与手动分词符 '
        if chars.count == 1, let ch = chars.first,
           ch.isASCII && (ch.isLetter || ch == "'")
        {
            return apply(result: engine.handle(.character(ch)), client: client)
        }

        // 有的双拼方案有韵母在符号键上（微软双拼的 ;）：引擎正等着韵母就会收下，别的时候放行
        if !hasShift, !settings.input.pinyinScheme.isEmpty, chars.count == 1, let ch = chars.first, ch.isASCII, ch.isPunctuation {
            let result = engine.handle(.character(ch))
            if case .passThrough = result {} else { return apply(result: result, client: client) }
        }

        // 组合中途敲标点：先提交当前高亮候选（若为部分前缀则提交完整整句），再紧跟智能标点上屏（如 `nihao,` -> `你好，`）
        if chars.count == 1, let ch = chars.first, ch.isASCII && (ch.isPunctuation || ch.isSymbol) {
            let commitRes = engine.handle(.spaceSelected)
            var committed = ""
            if case .commit(let text, _, _) = commitRes {
                committed = text
                insertCommittedText(text, into: client)
            } else if case .commit(let fullText, _, _) = engine.commitFullSentence() {
                committed = fullText
                insertCommittedText(fullText, into: client)
            } else {
                clearMarkedText(in: client)
            }
            engine.reset()
            IMEAppRuntime.shared.candidatePanel.hide()

            let punct: String
            if settings.input.smartPunctuation {
                let ctx = (readContextBeforeCursor(client: client) ?? "") + committed
                punct = PunctuationMap.output(for: chars, chineseMode: true, contextBefore: ctx)
                if chars == "." && punct == "。" && PunctuationMap.canRetroactivelyConvertDot(contextBefore: ctx) {
                    pendingRetroactiveDot = true
                } else {
                    pendingRetroactiveDot = false
                }
            } else {
                punct = chars
                pendingRetroactiveDot = false
            }
            insertCommittedText(punct, into: client)
            IMEAppRuntime.shared.refreshStats()
            return true
        }

        return false
    }

    @MainActor
    private func toggleChineseEnglish(client: (any IMKTextInput & NSObjectProtocol)?, showHUD: Bool) {
        let rt = IMEAppRuntime.shared
        guard let engine = rt.engine else { return }
        let targetEnglish = !engine.isEnglish
        let res = engine.setEnglish(targetEnglish)
        if case .commit(let text, _, _) = res, !text.isEmpty {
            insertCommittedText(text, into: client)
        } else {
            clearMarkedText(in: client)
        }
        rt.candidatePanel.hide()
        rt.recordEnglishMode(engine.isEnglish, for: effectiveBundleIdentifier(for: client))
        pendingRetroactiveDot = false

        if showHUD && rt.settings.appearance.showModeHUD, let client {
            rt.modeHUD.show(
                isEnglish: engine.isEnglish,
                near: caretRect(for: client),
                theme: rt.settings.appearance.theme
            )
        }
    }

    // MARK: - 状态同步与客户端文本交互

    @MainActor
    @discardableResult
    private func apply(result: MacIMEResult, client: (any IMKTextInput & NSObjectProtocol)?) -> Bool {
        let rt = IMEAppRuntime.shared
        switch result {
        case .passThrough:
            return false
        case .update(let view):
            render(view: view, client: client)
            return true
        case .commit(let text, _, let afterView):
            if !text.isEmpty {
                maybeUpgradeRetroactiveDot(beforeCommitting: text, client: client)
                insertCommittedText(text, into: client)
            } else {
                clearMarkedText(in: client)
            }
            render(view: afterView, client: client)
            rt.refreshStats()
            return true
        }
    }

    @MainActor
    private func render(view: MacIMEView, client: (any IMKTextInput & NSObjectProtocol)?) {
        let rt = IMEAppRuntime.shared
        guard view.visible, (!view.preeditText.isEmpty || !view.visibleCandidates.isEmpty) else {
            clearMarkedText(in: client)
            rt.candidatePanel.hide()
            return
        }

        if let client {
            let marked = PinyinCursorLayout.inlineMarkedTextAndCaretUTF16(for: view)
            let attrs: [NSAttributedString.Key: Any] = [
                .underlineStyle: NSUnderlineStyle.single.rawValue,
                .markedClauseSegment: 0,
            ]
            let attrStr = NSAttributedString(string: marked.text, attributes: attrs)
            let selRange = NSRange(location: marked.caretUTF16, length: 0)
            let notFound = NSRange(location: NSNotFound, length: NSNotFound)
            client.setMarkedText(attrStr, selectionRange: selRange, replacementRange: notFound)
        }

        let rect = client.map { caretRect(for: $0) }
        rt.candidatePanel.update(
            view: view,
            appearance: rt.settings.appearance,
            downloadBanner: rt.downloadBannerText,
            caretRect: rect
        )
    }

    private func insertCommittedText(_ text: String, into client: (any IMKTextInput & NSObjectProtocol)?) {
        guard let client else { return }
        let notFound = NSRange(location: NSNotFound, length: NSNotFound)
        client.insertText(text, replacementRange: notFound)
    }

    private func clearMarkedText(in client: (any IMKTextInput & NSObjectProtocol)?) {
        guard let client else { return }
        let empty = NSRange(location: 0, length: 0)
        let notFound = NSRange(location: NSNotFound, length: NSNotFound)
        client.setMarkedText("", selectionRange: empty, replacementRange: notFound)
    }

    private func effectiveBundleIdentifier(for client: (any IMKTextInput & NSObjectProtocol)?) -> String? {
        if let raw = client?.bundleIdentifier(), !raw.isEmpty {
            return raw
        }
        return NSWorkspace.shared.frontmostApplication?.bundleIdentifier
    }

    private func caretRect(for client: any IMKTextInput & NSObjectProtocol) -> NSRect {
        var rect = NSRect.zero
        _ = client.attributes(forCharacterIndex: 0, lineHeightRectangle: &rect)
        return rect
    }

    /// 尝试读取宿主光标前最多 64 个字符作为语义上文；不支持的客户端（如部分终端/Electron）返回 nil，由 Rust 自动回退上屏历史。
    private func readContextBeforeCursor(client: (any IMKTextInput & NSObjectProtocol)?) -> String? {
        guard let client else { return nil }
        let sel = client.selectedRange()
        guard sel.location != NSNotFound, sel.location > 0 else { return nil }
        let maxLen = 64
        let start = sel.location > maxLen ? sel.location - maxLen : 0
        let range = NSRange(location: start, length: sel.location - start)
        guard let attr = client.attributedSubstring(from: range) else { return nil }
        let str = attr.string
        return str.isEmpty ? nil : str
    }

    private func mapChinesePunctuationIfApplicable(
        _ ascii: String,
        client: (any IMKTextInput & NSObjectProtocol)?
    ) -> String? {
        // 仅拦截中文模式有明确全角映射或智能配对语义的标点，其余符号（如 @ # % & * + - = / |）保持原样直通
        let intercepted: Set<String> = [
            ",", ".", "?", "!", ":", ";", "(", ")", "[", "]", "{", "}", "<", ">", "\\", "^", "_", "~", "$", "`", "\"", "'",
        ]
        guard intercepted.contains(ascii) else { return nil }
        let ctx = readContextBeforeCursor(client: client)
        return PunctuationMap.output(for: ascii, chineseMode: true, contextBefore: ctx)
    }

    private func maybeUpgradeRetroactiveDot(
        beforeCommitting text: String,
        client: (any IMKTextInput & NSObjectProtocol)?
    ) {
        guard pendingRetroactiveDot else { return }
        pendingRetroactiveDot = false
        guard PunctuationMap.shouldRetroactivelyUpgradeDot(followedBy: text),
              let client else { return }
        let sel = client.selectedRange()
        guard sel.location != NSNotFound, sel.location >= 1 else { return }
        let dotRange = NSRange(location: sel.location - 1, length: 1)
        if client.attributedSubstring(from: dotRange)?.string == "。" {
            client.insertText(".", replacementRange: dotRange)
        }
    }
}
