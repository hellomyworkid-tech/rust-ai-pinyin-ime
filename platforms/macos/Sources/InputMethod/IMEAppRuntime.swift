import AppKit
import Carbon
import Foundation
import os

/// 进程级单例运行时：所有 IMKInputController 会话共享同一份 mmap 词库引擎、下载管理器、AI 控制器与悬浮窗。
@MainActor
final class IMEAppRuntime: ObservableObject {
    static let shared = IMEAppRuntime()

    /// 锁屏、屏保、授权弹窗等系统临时覆盖层 Bundle ID：绝不记录其英文状态，也不作为宿主状态污染普通应用。
    static let transientSystemBundleIDs: Set<String> = [
        "com.apple.loginwindow",
        "com.apple.ScreenSaver.Engine",
        "com.apple.SecurityAgent",
        "com.apple.UserNotificationCenter",
        "com.apple.systemuiserver",
    ]

    let paths: AppPaths
    let settingsStore: MacSettingsStore
    let downloader: AssetDownloader
    let aiController: MacAIController
    let candidatePanel: CandidatePanelController
    let modeHUD: ModeHUDPanel

    @Published private(set) var lexiconSource: MacLexiconCatalog.LexiconSource?
    @Published private(set) var trigramSource: MacLexiconCatalog.TrigramSource?
    @Published private(set) var engineError: String?
    @Published private(set) var userDictCount: Int = 0
    @Published private(set) var isEnglishMode: Bool = false

    private(set) var engine: MacRustEngine?
    weak var activeController: AIPinyinInputController?

    private static let wakeLogger = Logger(
        subsystem: "com.zengji.inputmethod.AIPinyin",
        category: "WakeGuard"
    )

    /// 分布式通知桥接对象：支持指定 `.deliverImmediately`，避免输入法在后台/App Nap 期间漏收或延迟收到锁屏/解锁/TIS 切换通知。
    private final class DistributedNotificationBridge: NSObject {
        private let onScreenLocked: () -> Void
        private let onScreenUnlocked: () -> Void
        private let onInputSourceChanged: () -> Void

        init(
            onScreenLocked: @escaping () -> Void,
            onScreenUnlocked: @escaping () -> Void,
            onInputSourceChanged: @escaping () -> Void
        ) {
            self.onScreenLocked = onScreenLocked
            self.onScreenUnlocked = onScreenUnlocked
            self.onInputSourceChanged = onInputSourceChanged
            super.init()

            let center = DistributedNotificationCenter.default()
            let lockNames: [Notification.Name] = [
                Notification.Name("com.apple.screenIsLocked"),
                Notification.Name("com.apple.screenLockUIIsShown"),
            ]
            for name in lockNames {
                center.addObserver(
                    self,
                    selector: #selector(handleScreenLocked(_:)),
                    name: name,
                    object: nil,
                    suspensionBehavior: .deliverImmediately
                )
            }
            let unlockNames: [Notification.Name] = [
                Notification.Name("com.apple.screenIsUnlocked"),
                Notification.Name("com.apple.screenLockUIIsHidden"),
            ]
            for name in unlockNames {
                center.addObserver(
                    self,
                    selector: #selector(handleScreenUnlocked(_:)),
                    name: name,
                    object: nil,
                    suspensionBehavior: .deliverImmediately
                )
            }
            center.addObserver(
                self,
                selector: #selector(handleInputSourceChanged(_:)),
                name: Notification.Name(kTISNotifySelectedKeyboardInputSourceChanged as String),
                object: nil,
                suspensionBehavior: .deliverImmediately
            )
        }

        deinit {
            DistributedNotificationCenter.default().removeObserver(self)
        }

        @objc private func handleScreenLocked(_ note: Notification) {
            DispatchQueue.main.async { [weak self] in self?.onScreenLocked() }
        }

        @objc private func handleScreenUnlocked(_ note: Notification) {
            DispatchQueue.main.async { [weak self] in self?.onScreenUnlocked() }
        }

        @objc private func handleInputSourceChanged(_ note: Notification) {
            DispatchQueue.main.async { [weak self] in self?.onInputSourceChanged() }
        }
    }

    /// 记住每个宿主应用上次的中/英状态（Bundle ID -> isEnglish）
    private var perAppEnglishState: [String: Bool] = [:]
    private var currentScene: MacAppScene = .general
    private var preferencesController: PreferencesWindowController?
    private var wakeGuard = WakeInputSourceGuard()
    private var pendingWakeRestoreWorkItems: [DispatchWorkItem] = []
    private var distributedBridge: DistributedNotificationBridge?

    init(paths: AppPaths = .shared) {
        self.paths = paths
        paths.ensureDirectoriesExist()
        self.settingsStore = MacSettingsStore(url: paths.settingsURL)
        self.downloader = AssetDownloader(paths: paths, source: settingsStore.settings.downloadSource)
        self.aiController = MacAIController(paths: paths)
        self.candidatePanel = CandidatePanelController()
        self.modeHUD = ModeHUDPanel()

        wakeGuard.noteInitialInputSource(InputSourceManager.currentInputSourceID())
        wireCallbacks()
        installSleepWakeAndInputSourceObservers()
        loadBestEngine()
        downloader.ensureLatestLexiconIfNeeded()
    }

    var settings: MacSettings { settingsStore.settings }

    func showPreferences() {
        if preferencesController == nil {
            preferencesController = PreferencesWindowController(runtime: self)
        }
        preferencesController?.showAndFocus()
    }

    func refreshStats() {
        userDictCount = engine?.userDictCount ?? 0
        isEnglishMode = engine?.isEnglish ?? false
    }

    func resolveEnglishModeForClient(bundleIdentifier: String?) -> Bool {
        // 无法识别宿主 Bundle ID 或处于锁屏/系统授权覆盖层时，绝不继承之前终端/聚焦搜索遗留的英文态，统一回到中文默认
        guard let bundleID = bundleIdentifier,
              !bundleID.isEmpty,
              !Self.transientSystemBundleIDs.contains(bundleID) else {
            return false
        }
        if settings.input.perAppEnglishMemory, let remembered = perAppEnglishState[bundleID] {
            return remembered
        }
        return SceneDetector.shouldAutoEnglish(
            bundleIdentifier: bundleID,
            configuredIDs: settings.input.autoEnglishBundleIDs
        )
    }

    func recordEnglishMode(_ english: Bool, for bundleIdentifier: String?) {
        isEnglishMode = english
        guard settings.input.perAppEnglishMemory,
              let bundleID = bundleIdentifier,
              !bundleID.isEmpty,
              !Self.transientSystemBundleIDs.contains(bundleID) else { return }
        perAppEnglishState[bundleID] = english
    }

    func noteAIPinyinActivated() {
        let current = InputSourceManager.currentInputSourceID()
        wakeGuard.noteAIPinyinActivated(currentSourceID: current)
        // 注意：绝不在此处 cancelPendingWakeRestore()。
        // 实机日志证实：解锁后数毫秒内 TSM 会对旧窗口发出仅持续 <2ms 的幽灵 activateServer → deactivateServer，
        // 此时真实 TIS 仍为 ABC；保留定时复核，由真实 TIS 状态决定是否需要恢复。
    }

    func shouldSuppressShiftTapNow() -> Bool {
        wakeGuard.shouldSuppressShiftTap()
    }

    func updateScene(for bundleIdentifier: String?) {
        let next = SceneDetector.scene(for: bundleIdentifier)
        if next != currentScene {
            currentScene = next
            engine?.setScene(next)
        }
    }

    var downloadBannerText: String? {
        MacLexiconCatalog.candidatePanelBanner(
            lexiconState: downloader.lexiconState,
            lexiconSource: lexiconSource,
            trigramState: downloader.trigramState,
            trigramSource: trigramSource
        )
    }

    func reloadEngineWithBestLexicon() {
        loadBestEngine()
    }

    func clearUserDictionary() {
        if let engine {
            engine.clearUserDict()
        } else {
            // 引擎没起来时自己删：词库的备份、坏掉的旧文件和临时文件都叫「user_dict.json.某某」
            let fm = FileManager.default
            let name = paths.userDictURL.lastPathComponent
            let files = (try? fm.contentsOfDirectory(at: paths.rootDirectory, includingPropertiesForKeys: nil)) ?? []
            for file in files where file.lastPathComponent == name || file.lastPathComponent.hasPrefix(name + ".") {
                try? fm.removeItem(at: file)
            }
        }
        refreshStats()
    }

    private func wireCallbacks() {
        settingsStore.onChange = { [weak self] newSettings in
            guard let self else { return }
            self.engine?.apply(settings: newSettings, scene: self.currentScene)
            self.aiController.apply(settings: newSettings)
            self.downloader.source = newSettings.downloadSource
            self.activeController?.refreshUIFromCurrentEngine()
        }

        downloader.onLexiconInstalled = { [weak self] _ in
            guard let self else { return }
            // 新版完整词库校验并落盘完成后热切换引擎，无需重启输入法
            self.loadBestEngine()
        }

        downloader.onTrigramLMInstalled = { [weak self] _ in
            guard let self else { return }
            // 三元语言模型下载校验完成后热重载引擎，由 ime_engine_new 自动发现同目录 trigram_lm-*.bin
            self.loadBestEngine()
        }

        downloader.onModelInstalled = { [weak self] model, _ in
            guard let self else { return }
            if self.settings.aiMode == .local && (self.settings.localModelID == nil || self.settings.localModelID == model.id) {
                self.aiController.apply(settings: self.settings)
            }
        }

        downloader.onModelRemoved = { [weak self] model in
            self?.aiController.handleLocalModelRemoved(model)
        }

        candidatePanel.callbacks.onSelectCandidate = { [weak self] globalIndex in
            self?.activeController?.handlePanelCandidateClick(globalIndex: globalIndex)
        }
        candidatePanel.callbacks.onTapSyllable = { [weak self] index in
            self?.activeController?.handlePanelSyllableTap(index: index)
        }
        candidatePanel.callbacks.onCommitFullSentence = { [weak self] in
            self?.activeController?.handlePanelCommitFullSentence()
        }
        candidatePanel.callbacks.onPageUp = { [weak self] in
            self?.activeController?.handlePanelPageUp()
        }
        candidatePanel.callbacks.onPageDown = { [weak self] in
            self?.activeController?.handlePanelPageDown()
        }
    }

    private func installSleepWakeAndInputSourceObservers() {
        let wsCenter = NSWorkspace.shared.notificationCenter
        wsCenter.addObserver(
            forName: NSWorkspace.screensDidSleepNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handleDisplayOrSystemSleep()
            }
        }
        wsCenter.addObserver(
            forName: NSWorkspace.willSleepNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handleDisplayOrSystemSleep()
            }
        }
        wsCenter.addObserver(
            forName: NSWorkspace.screensDidWakeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handleDisplayOrSystemWake()
            }
        }
        wsCenter.addObserver(
            forName: NSWorkspace.didWakeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handleDisplayOrSystemWake()
            }
        }
        wsCenter.addObserver(
            forName: NSWorkspace.sessionDidResignActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handleScreenLockedOrSessionResigned()
            }
        }
        wsCenter.addObserver(
            forName: NSWorkspace.sessionDidBecomeActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handleScreenUnlockedOrSessionActive()
            }
        }

        distributedBridge = DistributedNotificationBridge(
            onScreenLocked: { [weak self] in
                Task { @MainActor [weak self] in
                    self?.handleScreenLockedOrSessionResigned()
                }
            },
            onScreenUnlocked: { [weak self] in
                Task { @MainActor [weak self] in
                    self?.handleScreenUnlockedOrSessionActive()
                }
            },
            onInputSourceChanged: { [weak self] in
                Task { @MainActor [weak self] in
                    self?.handleSelectedInputSourceChanged()
                }
            }
        )
    }

    private func handleSelectedInputSourceChanged() {
        let current = InputSourceManager.currentInputSourceID()
        let sessionLocked = InputSourceManager.isSessionScreenLocked()
        wakeGuard.noteInputSourceChanged(currentSourceID: current, isSessionScreenLocked: sessionLocked)
        Self.wakeLogger.info(
            "tisChanged current=\(current ?? "nil", privacy: .public) locked=\(sessionLocked, privacy: .public) restoreArmed=\(self.wakeGuard.shouldRestoreAIPinyinOnWake, privacy: .public)"
        )
        if !wakeGuard.shouldRestoreAIPinyinOnWake {
            cancelPendingWakeRestore()
        }
    }

    private func handleDisplayOrSystemSleep() {
        cancelPendingWakeRestore()
        activeController?.resetTransientInputStateForSleepWake()
        let current = InputSourceManager.currentInputSourceID()
        wakeGuard.noteDisplayOrSystemSleep(currentSourceID: current)
        Self.wakeLogger.info(
            "sleep current=\(current ?? "nil", privacy: .public) restoreArmed=\(self.wakeGuard.shouldRestoreAIPinyinOnWake, privacy: .public)"
        )
    }

    private func handleScreenLockedOrSessionResigned() {
        cancelPendingWakeRestore()
        activeController?.resetTransientInputStateForSleepWake()
        let current = InputSourceManager.currentInputSourceID()
        wakeGuard.noteScreenLockedOrSessionResigned(currentSourceID: current)
        Self.wakeLogger.info(
            "locked current=\(current ?? "nil", privacy: .public) restoreArmed=\(self.wakeGuard.shouldRestoreAIPinyinOnWake, privacy: .public)"
        )
    }

    private func handleDisplayOrSystemWake() {
        activeController?.resetTransientInputStateForSleepWake()
        let sessionLocked = InputSourceManager.isSessionScreenLocked()
        let shouldSchedule = wakeGuard.noteDisplayOrSystemWake(isSessionScreenLocked: sessionLocked)
        Self.wakeLogger.info(
            "wake locked=\(sessionLocked, privacy: .public) restoreArmed=\(self.wakeGuard.shouldRestoreAIPinyinOnWake, privacy: .public) schedule=\(shouldSchedule, privacy: .public)"
        )
        if shouldSchedule {
            scheduleWakeInputSourceRestore()
        }
        syncEnglishStateWithFrontmostAppAfterWake()
    }

    private func handleScreenUnlockedOrSessionActive() {
        activeController?.resetTransientInputStateForSleepWake()
        let shouldSchedule = wakeGuard.noteScreenUnlockedOrSessionActive()
        Self.wakeLogger.info(
            "unlocked restoreArmed=\(self.wakeGuard.shouldRestoreAIPinyinOnWake, privacy: .public) schedule=\(shouldSchedule, privacy: .public)"
        )
        if shouldSchedule {
            scheduleWakeInputSourceRestore()
        }
        syncEnglishStateWithFrontmostAppAfterWake()
    }

    private func cancelPendingWakeRestore() {
        for item in pendingWakeRestoreWorkItems {
            item.cancel()
        }
        pendingWakeRestoreWorkItems.removeAll()
    }

    private func scheduleWakeInputSourceRestore() {
        cancelPendingWakeRestore()
        let delays: [TimeInterval] = [0.45, 1.2, 2.5, 4.5]
        for (idx, delay) in delays.enumerated() {
            let isLast = (idx == delays.count - 1)
            let work = DispatchWorkItem { [weak self] in
                guard let self else { return }
                let current = InputSourceManager.currentInputSourceID()
                let secure = IsSecureEventInputEnabled()
                let sessionLocked = InputSourceManager.isSessionScreenLocked()
                let decision = self.wakeGuard.evaluateRestoreDecision(
                    currentSourceID: current,
                    isSecureInputEnabled: secure,
                    isSessionScreenLocked: sessionLocked
                )
                Self.wakeLogger.info(
                    "restoreTick idx=\(idx, privacy: .public) current=\(current ?? "nil", privacy: .public) secure=\(secure, privacy: .public) locked=\(sessionLocked, privacy: .public) decision=\(String(describing: decision), privacy: .public)"
                )
                switch decision {
                case .none:
                    self.cancelPendingWakeRestore()
                case .deferRetry:
                    if isLast {
                        self.wakeGuard.finishRestoreCycle(isSessionScreenLocked: sessionLocked)
                        self.pendingWakeRestoreWorkItems.removeAll()
                    }
                case .selectAIPinyin:
                    let selected = InputSourceManager.enableAndSelectAIPinyinOnce()
                    let after = InputSourceManager.currentInputSourceID()
                    Self.wakeLogger.info(
                        "restoreSelect ok=\(selected, privacy: .public) after=\(after ?? "nil", privacy: .public)"
                    )
                    if isLast {
                        if selected {
                            self.wakeGuard.noteRestoreSucceeded()
                        } else {
                            self.wakeGuard.finishRestoreCycle(
                                isSessionScreenLocked: InputSourceManager.isSessionScreenLocked()
                            )
                        }
                        self.pendingWakeRestoreWorkItems.removeAll()
                    }
                    // 非末次尝试不立刻 cancelPendingWakeRestore()：
                    // - 若切换成功且收到 kTISNotifySelectedKeyboardInputSourceChanged(AIPinyin)，会立即确认并取消后续重试；
                    // - 若解锁收尾/显示器重配再次拉回 ABC，下一轮定时复核会兜底再切回。
                }
            }
            pendingWakeRestoreWorkItems.append(work)
            DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
        }
    }

    /// 唤醒后若宿主应用未触发新的 `activateServer`（例如仅显示器休眠未锁屏），同步一次前台应用的预期中英状态，
    /// 防止引擎残留在英文模式。
    private func syncEnglishStateWithFrontmostAppAfterWake() {
        guard let engine, !engine.isComposing else { return }
        let frontBundle = NSWorkspace.shared.frontmostApplication?.bundleIdentifier
        let desired = resolveEnglishModeForClient(bundleIdentifier: frontBundle)
        if engine.isEnglish != desired {
            _ = engine.setEnglish(desired)
            refreshStats()
        }
    }

    private func loadBestEngine() {
        guard let resolved = MacLexiconCatalog.resolveBestLexicon(in: paths.lexiconDirectory) else {
            engineError = "未找到可用词库文件（fallback_lexicon.bin 缺失）"
            return
        }
        let resolvedTrigram = MacLexiconCatalog.installedTrigramLM(in: paths.lexiconDirectory)
        if lexiconSource == resolved, trigramSource == resolvedTrigram, engine != nil {
            return
        }
        let wasEnglish = engine?.isEnglish ?? false
        do {
            let newEngine = try MacRustEngine(lexiconURL: resolved.url, userDictionaryURL: paths.userDictURL)
            newEngine.apply(settings: settings, scene: currentScene)
            if wasEnglish {
                _ = newEngine.setEnglish(true)
            }
            newEngine.onAINotify = { [weak self] in
                Task { @MainActor [weak self] in
                    self?.activeController?.handleAsyncAIRefresh()
                }
            }
            self.engine = newEngine
            self.lexiconSource = resolved
            self.trigramSource = resolvedTrigram
            self.engineError = nil
            self.aiController.attach(engine: newEngine, settings: settings)
            self.refreshStats()
        } catch {
            self.engineError = error.localizedDescription
        }
    }
}
