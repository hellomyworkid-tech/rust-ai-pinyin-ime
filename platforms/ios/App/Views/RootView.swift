import SwiftUI

struct RootView: View {
    enum SectionTab: Hashable {
        case home, ai, input, about
    }

    @EnvironmentObject private var settings: SettingsStore
    @EnvironmentObject private var downloads: ModelDownloadManager
    @EnvironmentObject private var voiceASRDownloads: VoiceASRDownloadManager
    @EnvironmentObject private var apple: AppleModelMonitor
    @EnvironmentObject private var voice: VoiceModelMonitor
    @EnvironmentObject private var keyboard: KeyboardInstallMonitor
    @Environment(\.scenePhase) private var scenePhase
    @State private var selectedTab: SectionTab = .home

    @State private var voiceOpen = false
    @State private var watcher: SettingsWatcher?

    var body: some View {
        TabView(selection: $selectedTab) {
            Tab("首页", systemImage: "keyboard", value: .home) {
                NavigationStack { HomeView() }
            }
            Tab("AI 与语音", systemImage: "sparkles", value: .ai) {
                NavigationStack {
                    AIChoiceView()
                        .navigationDestination(isPresented: $voiceOpen) { VoiceSettingsView() }
                }
            }
            Tab("设置", systemImage: "slider.horizontal.3", value: .input) {
                NavigationStack { InputSettingsView() }
            }
            Tab("关于", systemImage: "info.circle", value: .about) {
                NavigationStack { AboutView() }
            }
        }
        .onAppear {
            if watcher == nil {
                watcher = SettingsWatcher { [weak settings] in
                    guard let settings, settings.saveError == nil else { return }
                    let previous = settings.settings
                    settings.reload()
                    if previous != settings.settings {
                        settings.iCloud.localSaved()
                        settings.folderSync.schedule()
                    }
                }
            }
            settings.iCloud.start(settings)
            settings.folderSync.start(settings)
        }
        .onOpenURL { url in
            guard url.scheme?.lowercased() == "aipinyin" else { return }
            switch url.host?.lowercased() {
            case "ai":
                voiceOpen = false
                selectedTab = .ai
            case "voice":
                selectedTab = .ai
                voiceOpen = true
            case "settings", "input":
                selectedTab = .input
            case "about":
                selectedTab = .about
            default:
                selectedTab = .home
            }
        }
        .onChange(of: scenePhase) { _, phase in
            guard phase == .active else { return }
            // 从系统设置、Apple 智能设置或键盘快捷面板回来：重新检查各种状态
            settings.reload()
            settings.iCloud.refresh()
            settings.folderSync.schedule()
            keyboard.refresh()
            apple.refresh()
            voice.refresh()
            downloads.refresh()
            voiceASRDownloads.refresh()
        }
        .alert("设置没有保存", isPresented: Binding(
            get: { settings.saveError != nil },
            set: { if !$0 { settings.saveError = nil } })
        ) {
            Button("好") { settings.saveError = nil }
        } message: {
            Text(settings.saveError ?? "")
        }
    }
}

extension SettingsStore {
    /// 给开关、选择器用的绑定：改一下就存一次
    func binding<Value>(_ keyPath: WritableKeyPath<IMESettings, Value>) -> Binding<Value> {
        Binding(
            get: { self.settings[keyPath: keyPath] },
            set: { newValue in self.update { $0[keyPath: keyPath] = newValue } })
    }
}
