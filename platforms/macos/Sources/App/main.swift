import AppKit
import Carbon
import InputMethodKit

private let openPreferencesNotificationName = Notification.Name("com.zengji.aipinyin.openPreferences")

@MainActor
final class AIPinyinAppDelegate: NSObject, NSApplicationDelegate {
    private var server: IMKServer?

    func applicationDidFinishLaunching(_ notification: Notification) {
        let bundleID = Bundle.main.bundleIdentifier ?? "com.zengji.inputmethod.AIPinyin"
        let connectionName = (Bundle.main.infoDictionary?["InputMethodConnectionName"] as? String)
            ?? "\(bundleID)_Connection"

        // 初始化全局运行时（加载词库、启动后台完整词库检查与 AI 控制器）
        _ = IMEAppRuntime.shared
        // 注册 InputMethodKit 服务端（必须在主进程保持强引用）
        self.server = IMKServer(name: connectionName, bundleIdentifier: bundleID)

        DistributedNotificationCenter.default().addObserver(
            self,
            selector: #selector(handleOpenPreferencesNotification(_:)),
            name: openPreferencesNotificationName,
            object: nil
        )
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        IMEAppRuntime.shared.showPreferences()
        return true
    }

    @objc private func handleOpenPreferencesNotification(_ note: Notification) {
        IMEAppRuntime.shared.showPreferences()
    }
}

// MARK: - 命令行辅助入口（--register / --select / --preferences）与标准 IMKServer 主循环

private func selectAIPinyinInputSource(delaySeconds: Double) -> Bool {
    if delaySeconds > 0 {
        Thread.sleep(forTimeInterval: delaySeconds)
    }

    let bundleID = InputSourceManager.defaultBundleID
    let modeID = InputSourceManager.defaultModeID

    for attempt in 1...6 {
        _ = InputSourceManager.enableAndSelectAIPinyinOnce(bundleID: bundleID, modeID: modeID)

        // 稍微驱动 RunLoop，确保 Carbon/HIToolbox 异步通知刷新到 TextInputSwitcher
        RunLoop.current.run(until: Date().addingTimeInterval(0.35))

        if InputSourceManager.currentInputSourceID() == modeID {
            // 登录阶段若系统在稍晚时间才完成初始化并把输入法拉回 ABC，再复核一次确保稳稳停留在 AI 拼音
            if delaySeconds > 0 {
                Thread.sleep(forTimeInterval: 2.5)
                if InputSourceManager.currentInputSourceID() != modeID {
                    _ = InputSourceManager.enableAndSelectAIPinyinOnce(bundleID: bundleID, modeID: modeID)
                    RunLoop.current.run(until: Date().addingTimeInterval(0.35))
                }
            }
            return true
        }
        if attempt < 6 {
            Thread.sleep(forTimeInterval: 1.5)
        }
    }
    return false
}

let args = CommandLine.arguments

if args.contains("--register") {
    let url = Bundle.main.bundleURL as CFURL
    let status = TISRegisterInputSource(url)
    if status == noErr {
        print("TISRegisterInputSource succeeded for \(Bundle.main.bundleURL.path)")
        exit(0)
    } else {
        fputs("TISRegisterInputSource failed with OSStatus \(status)\n", stderr)
        exit(1)
    }
}

if args.contains("--select") {
    var delay = 0.0
    if let idx = args.firstIndex(of: "--delay"), idx + 1 < args.count,
       let parsed = Double(args[idx + 1]) {
        delay = max(0.0, parsed)
    }
    let ok = selectAIPinyinInputSource(delaySeconds: delay)
    if ok {
        print("TISSelectInputSource succeeded for AI 拼音")
        exit(0)
    } else {
        fputs("TISSelectInputSource failed for AI 拼音\n", stderr)
        exit(1)
    }
}

if args.contains("--preferences") {
    DistributedNotificationCenter.default().post(
        name: openPreferencesNotificationName,
        object: nil
    )
    exit(0)
}

MainActor.assumeIsolated {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let delegate = AIPinyinAppDelegate()
    app.delegate = delegate
    app.run()
}
