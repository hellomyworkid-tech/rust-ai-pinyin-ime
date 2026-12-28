import AppKit
import Carbon
import Foundation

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
    @Published private(set) var engineError: String?
    @Published private(set) var userDictCount: Int = 0
    @Published private(set) var isEnglishMode: Bool = false

    private(set) var engine: MacRustEngine?
    weak var activeController: AIPinyinInputController?

    /// 记住每个宿主应用上次的中/英状态（Bundle ID -> isEnglish）
    private var perAppEnglishState: [String: Bool] = [:]
    private var currentScene: MacAppScene = .general
    private var preferencesController: PreferencesWindowController?
    private var wakeGuard = WakeInputSourceGuard()
    private var pendingWakeRestoreWorkItems: [DispatchWorkItem] = []

    init(paths: AppPaths = .shared) {
        self.paths = paths
        paths.ensureDirectoriesExist()
        self.settingsStore = MacSettingsStore(url: paths.settingsURL)
        self.downloader = AssetDownloader(paths: paths)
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
        wakeGuard.noteAIPinyinActivated()
        cancelPendingWakeRestore()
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
        switch downloader.lexiconState {
        case .downloading(let received, let total) where total > 0:
            let pct = Int(round(Double(received) * 100.0 / Double(total)))
            return "词库下载 \(pct)%"
        case .verifying(let msg):
            return msg
        default:
            return nil
        }
    }

    func reloadEngineWithBestLexicon() {
        loadBestEngine()
    }

    func clearUserDictionary() {
        let fm = FileManager.default
        try? fm.removeItem(at: paths.userDictURL)
        _ = engine?.reloadUserDict()
        refreshStats()
    }

    private func wireCallbacks() {
        settingsStore.onChange = { [weak self] newSettings in
            guard let self else { return }
            self.engine?.apply(settings: newSettings, scene: self.currentScene)
            self.aiController.apply(settings: newSettings)
            self.activeController?.refreshUIFromCurrentEngine()
        }

        downloader.onLexiconInstalled = { [weak self] _ in
            guard let self else { return }
            // 新版完整词库校验并落盘完成后热切换引擎，无需重启输入法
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

        let distCenter = DistributedNotificationCenter.default()
        distCenter.addObserver(
            forName: Notification.Name("com.apple.screenIsLocked"),
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handleScreenLockedOrSessionResigned()
            }
        }
        distCenter.addObserver(
            forName: Notification.Name("com.apple.screenIsUnlocked"),
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handleScreenUnlockedOrSessionActive()
            }
        }
        distCenter.addObserver(
            forName: Notification.Name(kTISNotifySelectedKeyboardInputSourceChanged as String),
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handleSelectedInputSourceChanged()
            }
        }
    }

    private func handleSelectedInputSourceChanged() {
        let current = InputSourceManager.currentInputSourceID()
        wakeGuard.noteInputSourceChanged(currentSourceID: current)
        if !wakeGuard.shouldRestoreAIPinyinOnWake {
            cancelPendingWakeRestore()
        }
    }

    private func handleDisplayOrSystemSleep() {
        cancelPendingWakeRestore()
        activeController?.resetTransientInputStateForSleepWake()
        wakeGuard.noteDisplayOrSystemSleep(currentSourceID: InputSourceManager.currentInputSourceID())
    }

    private func handleScreenLockedOrSessionResigned() {
        cancelPendingWakeRestore()
        activeController?.resetTransientInputStateForSleepWake()
        wakeGuard.noteScreenLockedOrSessionResigned(currentSourceID: InputSourceManager.currentInputSourceID())
    }

    private func handleDisplayOrSystemWake() {
        activeController?.resetTransientInputStateForSleepWake()
        if wakeGuard.noteDisplayOrSystemWake() {
            scheduleWakeInputSourceRestore()
        }
        syncEnglishStateWithFrontmostAppAfterWake()
    }

    private func handleScreenUnlockedOrSessionActive() {
        activeController?.resetTransientInputStateForSleepWake()
        if wakeGuard.noteScreenUnlockedOrSessionActive() {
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
        let delays: [TimeInterval] = [0.35, 1.2, 2.5]
        for (idx, delay) in delays.enumerated() {
            let isLast = (idx == delays.count - 1)
            let work = DispatchWorkItem { [weak self] in
                guard let self else { return }
                let decision = self.wakeGuard.evaluateRestoreDecision(
                    currentSourceID: InputSourceManager.currentInputSourceID(),
                    isSecureInputEnabled: IsSecureEventInputEnabled()
                )
                switch decision {
                case .none:
                    self.cancelPendingWakeRestore()
                case .deferRetry:
                    if isLast {
                        self.wakeGuard.finishRestoreCycle()
                        self.pendingWakeRestoreWorkItems.removeAll()
                    }
                case .selectAIPinyin:
                    let selected = InputSourceManager.enableAndSelectAIPinyinOnce()
                    if selected {
                        self.wakeGuard.noteRestoreSucceeded()
                        self.cancelPendingWakeRestore()
                    } else if isLast {
                        self.wakeGuard.finishRestoreCycle()
                        self.pendingWakeRestoreWorkItems.removeAll()
                    }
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
        if lexiconSource == resolved, engine != nil {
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
            self.engineError = nil
            self.aiController.attach(engine: newEngine, settings: settings)
            self.refreshStats()
        } catch {
            self.engineError = error.localizedDescription
        }
    }
}
