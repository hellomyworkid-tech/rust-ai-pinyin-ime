import AppKit
import SwiftUI

/// 原生 macOS 偏好设置窗口控制器（由输入法菜单的「偏好设置…」或 --preferences 唤起）。
@MainActor
final class PreferencesWindowController: NSWindowController {
    init(runtime: IMEAppRuntime) {
        let rootView = PreferencesRootView(
            runtime: runtime,
            settingsStore: runtime.settingsStore,
            downloader: runtime.downloader,
            aiController: runtime.aiController
        )
        let hosting = NSHostingController(rootView: rootView)
        let window = NSWindow(contentViewController: hosting)
        window.title = "AI 拼音偏好设置"
        window.styleMask = [.titled, .closable, .miniaturizable]
        window.setContentSize(NSSize(width: 640, height: 530))
        window.center()
        window.isReleasedWhenClosed = false
        super.init(window: window)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func showAndFocus() {
        showWindow(nil)
        window?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }
}

private struct PreferencesRootView: View {
    @ObservedObject var runtime: IMEAppRuntime
    @ObservedObject var settingsStore: MacSettingsStore
    @ObservedObject var downloader: AssetDownloader
    @ObservedObject var aiController: MacAIController

    var body: some View {
        TabView {
            GeneralSettingsTab(settings: $settingsStore.settings)
                .tabItem { Label("常规与外观", systemImage: "slider.horizontal.3") }

            PinyinSettingsTab(runtime: runtime, settings: $settingsStore.settings)
                .tabItem { Label("拼音与词库记忆", systemImage: "character.textbox") }

            AISettingsTab(
                settings: $settingsStore.settings,
                downloader: downloader,
                aiController: aiController
            )
            .tabItem { Label("AI 选词", systemImage: "sparkles") }

            LexiconAboutTab(runtime: runtime, settings: $settingsStore.settings, downloader: downloader)
                .tabItem { Label("词库与关于", systemImage: "books.vertical") }
        }
        .padding(14)
        .frame(width: 640, height: 530)
        .onAppear {
            runtime.refreshStats()
            downloader.refreshDiskStates()
            aiController.refreshAppleAvailability()
        }
    }
}

// MARK: - 1. 常规与外观

private struct GeneralSettingsTab: View {
    @Binding var settings: MacSettings
    @State private var newBundleID: String = ""

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                GroupBox("候选窗外观") {
                    VStack(alignment: .leading, spacing: 10) {
                        HStack {
                            Text("候选排列方向")
                            Spacer()
                            Picker("", selection: $settings.appearance.orientation) {
                                ForEach(MacSettings.CandidateOrientation.allCases) { item in
                                    Text(item.title).tag(item)
                                }
                            }
                            .pickerStyle(.segmented)
                            .frame(width: 160)
                        }

                        HStack {
                            Text("每页候选数量：\(settings.appearance.pageSize) 个")
                            Spacer()
                            Stepper("", value: $settings.appearance.pageSize, in: 5...9)
                                .labelsHidden()
                        }

                        HStack {
                            Text("候选字体大小：\(Int(settings.appearance.fontSize)) pt")
                            Spacer()
                            Slider(value: $settings.appearance.fontSize, in: 12...20, step: 1)
                                .frame(width: 200)
                        }

                        HStack {
                            Text("主题外观")
                            Spacer()
                            Picker("", selection: $settings.appearance.theme) {
                                ForEach(MacSettings.ThemeMode.allCases) { mode in
                                    Text(mode.title).tag(mode)
                                }
                            }
                            .pickerStyle(.segmented)
                            .frame(width: 220)
                        }

                        Toggle("在候选窗顶部显示音节分词栏（支持鼠标点击改字）", isOn: $settings.appearance.showPinyinInPanel)
                        Toggle("中 / 英切换时在光标旁浮现状态胶囊", isOn: $settings.appearance.showModeHUD)
                    }
                    .padding(8)
                }

                GroupBox("按键与输入习惯") {
                    VStack(alignment: .leading, spacing: 8) {
                        Toggle("单击左 / 右 Shift 切换中英文", isOn: $settings.input.shiftTogglesEnglish)
                        Toggle("语境感知智能标点（网址 / 代码 / 小数 / 时间自动半角）", isOn: $settings.input.smartPunctuation)
                        Toggle("使用 - / = 键翻页", isOn: $settings.input.minusEqualPaging)
                        Toggle("使用 , / . 键翻页（关闭时输入中按逗号/句号直接上屏标点）", isOn: $settings.input.commaPeriodPaging)
                        Toggle("候选词附带 Emoji 表情", isOn: $settings.input.emojiCandidates)
                        Toggle("按应用记住各自的中英文状态", isOn: $settings.input.perAppEnglishMemory)
                    }
                    .padding(8)
                }

                GroupBox("自动默认英文的应用（Bundle ID）") {
                    VStack(alignment: .leading, spacing: 8) {
                        HStack {
                            TextField("例如 com.apple.Terminal", text: $newBundleID)
                                .textFieldStyle(.roundedBorder)
                            Button("添加") {
                                let trimmed = newBundleID.trimmingCharacters(in: .whitespacesAndNewlines)
                                if !trimmed.isEmpty && !settings.input.autoEnglishBundleIDs.contains(trimmed) {
                                    settings.input.autoEnglishBundleIDs.append(trimmed)
                                }
                                newBundleID = ""
                            }
                            .disabled(newBundleID.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)

                            Button("恢复默认") {
                                settings.input.autoEnglishBundleIDs = MacSettings.InputBehavior.defaultAutoEnglishBundleIDs
                            }
                        }

                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 180), spacing: 6)], alignment: .leading, spacing: 6) {
                            ForEach(settings.input.autoEnglishBundleIDs, id: \.self) { bid in
                                HStack(spacing: 4) {
                                    Text(bid)
                                        .font(.system(size: 11, design: .monospaced))
                                        .lineLimit(1)
                                        .truncationMode(.middle)
                                    Spacer(minLength: 2)
                                    Button {
                                        settings.input.autoEnglishBundleIDs.removeAll { $0 == bid }
                                    } label: {
                                        Image(systemName: "xmark.circle.fill")
                                            .foregroundStyle(.secondary)
                                    }
                                    .buttonStyle(.plain)
                                }
                                .padding(.horizontal, 6)
                                .padding(.vertical, 3)
                                .background(RoundedRectangle(cornerRadius: 5).fill(Color.primary.opacity(0.06)))
                            }
                        }
                    }
                    .padding(8)
                }
            }
            .padding(4)
        }
    }
}

// MARK: - 2. 拼音与词库记忆

private struct PinyinSettingsTab: View {
    @ObservedObject var runtime: IMEAppRuntime
    @Binding var settings: MacSettings
    @State private var confirmClear = false

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                GroupBox("拼音输入") {
                    HStack {
                        Text("拼音方案")
                        Spacer()
                        Picker("", selection: $settings.input.pinyinScheme) {
                            Text("全拼").tag("")
                            ForEach(MacRustEngine.shuangpinSchemes) { scheme in
                                Text(scheme.name).tag(scheme.id)
                            }
                        }
                        .labelsHidden()
                        .fixedSize()
                    }
                    .padding(8)
                }

                GroupBox("模糊音与容错纠错") {
                    VStack(alignment: .leading, spacing: 10) {
                        LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible()), GridItem(.flexible())], alignment: .leading, spacing: 10) {
                            Toggle("z ↔ zh", isOn: $settings.fuzzy.zZh)
                            Toggle("c ↔ ch", isOn: $settings.fuzzy.cCh)
                            Toggle("s ↔ sh", isOn: $settings.fuzzy.sSh)
                            Toggle("in ↔ ing", isOn: $settings.fuzzy.inIng)
                            Toggle("en ↔ eng", isOn: $settings.fuzzy.enEng)
                            Toggle("an ↔ ang", isOn: $settings.fuzzy.anAng)
                            Toggle("n ↔ l", isOn: $settings.fuzzy.nL)
                            Toggle("f ↔ h", isOn: $settings.fuzzy.fH)
                        }
                        Divider()
                        Toggle("键盘相邻键误触容错（仅用于全拼，保持精确输入绝对优先）", isOn: $settings.fuzzy.typoCorrection)
                            .disabled(!settings.input.pinyinScheme.isEmpty)
                    }
                    .padding(8)
                }

                GroupBox("个人记忆与自学习") {
                    VStack(alignment: .leading, spacing: 10) {
                        Toggle("纠错记忆（记住您改选过的词和整句）", isOn: $settings.input.contextMemory)
                        HStack {
                            Text("已学习个人词条：\(runtime.userDictCount) 条")
                                .foregroundStyle(.secondary)
                            Spacer()
                            Button("在访达中打开数据目录") {
                                NSWorkspace.shared.open(runtime.paths.rootDirectory)
                            }
                            Button("清空个人词库", role: .destructive) {
                                confirmClear = true
                            }
                        }
                    }
                    .padding(8)
                }

                GroupBox("桌面常用快捷键速查") {
                    VStack(alignment: .leading, spacing: 5) {
                        Text("• 空格：提交当前高亮候选（按 ↑ 移到顶部「整句」行后按空格整句上屏）")
                        Text("• 回车：已锁定词块 + 剩余原始英文字母直接上屏")
                        Text("• 数字 1–9：直接选当前页对应候选；- / = 或 PageUp / PageDown 翻页")
                        Text("• ← / →：拼音内移动光标原地改错；⌥← / ⌥→ 或 ⌃← / ⌃→ 按音节跳转")
                        Text("• Tab：输入中途一键选首个英文候选；Esc：取消当前输入")
                    }
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                    .padding(8)
                }
            }
            .padding(4)
        }
        .alert("确认清空个人词库？", isPresented: $confirmClear) {
            Button("取消", role: .cancel) {}
            Button("清空", role: .destructive) {
                runtime.clearUserDictionary()
            }
        } message: {
            Text("清空后将移除所有已学习的个人词频与改选记忆，无法恢复。")
        }
    }
}

// MARK: - 3. AI 选词

private struct AISettingsTab: View {
    @Binding var settings: MacSettings
    @ObservedObject var downloader: AssetDownloader
    @ObservedObject var aiController: MacAIController

    @State private var showAPIKey = false
    @State private var testingConnection = false
    @State private var testResultText: String?
    @State private var testSucceeded = false

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                GroupBox("AI 选词引擎") {
                    VStack(alignment: .leading, spacing: 10) {
                        Picker("后端路线", selection: $settings.aiMode) {
                            ForEach(MacSettings.AIMode.allCases) { mode in
                                Text(mode.title).tag(mode)
                            }
                        }
                        .pickerStyle(.radioGroup)

                        HStack(spacing: 6) {
                            Image(systemName: "info.circle")
                                .foregroundStyle(.secondary)
                            Text("当前状态：\(aiController.statusText)")
                                .font(.system(size: 12))
                                .foregroundStyle(.secondary)
                        }
                    }
                    .padding(8)
                }

                switch settings.aiMode {
                case .off:
                    GroupBox("说明") {
                        Text("规则引擎与 100 万统计 Bigram 始终在本地同步运行（单键 < 0.5 ms），关闭大模型仅停止后台异步语境仲裁。")
                            .font(.system(size: 12.5))
                            .foregroundStyle(.secondary)
                            .padding(8)
                    }

                case .local:
                    localModelsSection

                case .apple:
                    GroupBox("Apple 端侧智能状态") {
                        HStack {
                            VStack(alignment: .leading, spacing: 4) {
                                Text(aiController.appleAvailability.description)
                                    .font(.system(size: 13, weight: .medium))
                                Text("需要支持 Apple 智能的 Mac（macOS 26+，且地区与系统设置已启用）。不可用时自动退回规则引擎。")
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Button("重新检测") {
                                aiController.apply(settings: settings)
                            }
                        }
                        .padding(8)
                    }

                case .remote:
                    remoteAPISection
                }
            }
            .padding(4)
        }
    }

    private var localModelsSection: some View {
        GroupBox("本地 GGUF 模型管理（进程内 llama.cpp，零联网、隐私完全离线）") {
            VStack(alignment: .leading, spacing: 12) {
                ForEach(MacModelCatalog.all) { model in
                    let state = downloader.modelStates[model.id] ?? .notDownloaded
                    let isSelected = (settings.localModelID ?? MacModelCatalog.defaultModelID) == model.id
                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Button {
                                settings.localModelID = model.id
                            } label: {
                                HStack(spacing: 6) {
                                    Image(systemName: isSelected ? "largecircle.fill.circle" : "circle")
                                        .foregroundStyle(isSelected ? Color.accentColor : Color.secondary)
                                    Text(model.title)
                                        .font(.system(size: 13, weight: .semibold))
                                }
                            }
                            .buttonStyle(.plain)

                            Text(ByteCountFormatter.string(fromByteCount: model.bytes, countStyle: .file))
                                .font(.system(size: 11.5))
                                .foregroundStyle(.secondary)

                            Spacer()

                            modelActionButtons(model: model, state: state)
                        }

                        Text(model.note)
                            .font(.system(size: 11.5))
                            .foregroundStyle(.secondary)

                        modelProgressView(state: state)
                    }
                    Divider()
                }
                DownloadSourceRow(source: $settings.downloadSource)
            }
            .padding(8)
        }
    }

    @ViewBuilder
    private func modelActionButtons(model: MacLocalModel, state: AssetTransferState) -> some View {
        switch state {
        case .notDownloaded, .failed:
            Button("下载模型") {
                downloader.startModelDownload(model)
            }
        case .downloading, .verifying:
            Button("取消") {
                downloader.cancelModelDownload(model)
            }
        case .downloaded:
            HStack(spacing: 8) {
                if aiController.loadedLocalModelID == model.id {
                    Text("运行中")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(.green)
                }
                Button("删除", role: .destructive) {
                    downloader.deleteModel(model)
                }
            }
        }
    }

    @ViewBuilder
    private func modelProgressView(state: AssetTransferState) -> some View {
        switch state {
        case .downloading(let received, let total):
            VStack(alignment: .leading, spacing: 3) {
                ProgressView(value: state.fraction)
                Text("已下载 \(ByteCountFormatter.string(fromByteCount: received, countStyle: .file)) / \(ByteCountFormatter.string(fromByteCount: total, countStyle: .file))")
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
            }
        case .verifying(let msg):
            HStack(spacing: 6) {
                ProgressView().controlSize(.small)
                Text(msg).font(.system(size: 11.5)).foregroundStyle(.secondary)
            }
        case .failed(let err):
            Text(err).font(.system(size: 11.5)).foregroundStyle(.red)
        default:
            EmptyView()
        }
    }

    private var remoteAPISection: some View {
        let profileBinding = Binding<MacSettings.RemoteProviderProfile>(
            get: { settings.remoteAI.activeProfile },
            set: { settings.remoteAI.activeProfile = $0 }
        )
        return GroupBox("Ollama / 云端大模型 API 配置（自动遵循 macOS 系统代理）") {
            VStack(alignment: .leading, spacing: 10) {
                HStack {
                    Text("服务商")
                        .frame(width: 82, alignment: .trailing)
                    Picker("", selection: $settings.remoteAI.provider) {
                        ForEach(MacSettings.RemoteProvider.allCases) { p in
                            Text(p.displayName).tag(p)
                        }
                    }
                    .labelsHidden()
                }

                HStack {
                    Text("接口地址")
                        .frame(width: 82, alignment: .trailing)
                    TextField(settings.remoteAI.provider.defaultBaseURL, text: profileBinding.baseURL)
                        .textFieldStyle(.roundedBorder)
                }

                HStack {
                    Text("模型名称")
                        .frame(width: 82, alignment: .trailing)
                    TextField(settings.remoteAI.provider.defaultModel, text: profileBinding.model)
                        .textFieldStyle(.roundedBorder)
                }

                HStack {
                    Text("API Key")
                        .frame(width: 82, alignment: .trailing)
                    if showAPIKey {
                        TextField(settings.remoteAI.provider.requiresAPIKey ? "必填" : "本地 Ollama 可留空", text: profileBinding.apiKey)
                            .textFieldStyle(.roundedBorder)
                    } else {
                        SecureField(settings.remoteAI.provider.requiresAPIKey ? "必填" : "本地 Ollama 可留空", text: profileBinding.apiKey)
                            .textFieldStyle(.roundedBorder)
                    }
                    Button(showAPIKey ? "隐藏" : "显示") {
                        showAPIKey.toggle()
                    }
                }

                HStack {
                    Text("请求超时")
                        .frame(width: 82, alignment: .trailing)
                    Slider(
                        value: Binding(
                            get: { Double(settings.remoteAI.timeoutMs) },
                            set: { settings.remoteAI.timeoutMs = Int($0) }
                        ),
                        in: 600...5000,
                        step: 100
                    )
                    Text("\(settings.remoteAI.timeoutMs) ms")
                        .font(.system(size: 12, design: .monospaced))
                        .frame(width: 62, alignment: .trailing)
                }

                HStack {
                    Spacer().frame(width: 90)
                    Button(testingConnection ? "测试中…" : "测试连接") {
                        runConnectionTest()
                    }
                    .disabled(testingConnection)

                    if let msg = testResultText {
                        Text(msg)
                            .font(.system(size: 11.5))
                            .foregroundStyle(testSucceeded ? .green : .red)
                            .lineLimit(2)
                    }
                }
            }
            .padding(8)
        }
    }

    private func runConnectionTest() {
        testingConnection = true
        testResultText = nil
        let cfg = settings.remoteAI
        Task {
            let client = RemoteChoiceModel(config: cfg)
            let result = await client.testConnection()
            await MainActor.run {
                testingConnection = false
                switch result {
                case .success(let summary):
                    testSucceeded = true
                    testResultText = summary
                case .failure(let err):
                    testSucceeded = false
                    testResultText = err.localizedDescription
                }
            }
        }
    }
}

/// 「下载源」一行：AI 选词的模型列表和词库页各放一个，改的是同一个设置
private struct DownloadSourceRow: View {
    @Binding var source: DownloadSource

    var body: some View {
        HStack(spacing: 10) {
            Picker("下载源", selection: $source) {
                ForEach(DownloadSource.allCases) { source in
                    Text(source.title).tag(source)
                }
            }
            .pickerStyle(.segmented)
            .fixedSize()
            if let hint = source.hint {
                Text(hint)
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
            }
            Spacer(minLength: 0)
        }
    }
}

// MARK: - 4. 词库与关于

private struct LexiconAboutTab: View {
    @ObservedObject var runtime: IMEAppRuntime
    @Binding var settings: MacSettings
    @ObservedObject var downloader: AssetDownloader

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                GroupBox("完整词库与语言模型（自动校验与热更新）") {
                    VStack(alignment: .leading, spacing: 10) {
                        HStack {
                            VStack(alignment: .leading, spacing: 4) {
                                Text(runtime.lexiconSource?.summary ?? "词库未就绪")
                                    .font(.system(size: 13, weight: .semibold))
                                Text(MacLexiconCatalog.current.sources)
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            lexiconActionButton
                        }

                        switch downloader.lexiconState {
                        case .downloading(let received, let total):
                            VStack(alignment: .leading, spacing: 3) {
                                ProgressView(value: downloader.lexiconState.fraction)
                                Text("正在下载压缩包：\(ByteCountFormatter.string(fromByteCount: received, countStyle: .file)) / \(ByteCountFormatter.string(fromByteCount: total, countStyle: .file))")
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(.secondary)
                            }
                        case .verifying(let msg):
                            HStack(spacing: 6) {
                                ProgressView().controlSize(.small)
                                Text(msg).font(.system(size: 11.5)).foregroundStyle(.secondary)
                            }
                        case .failed(let err):
                            Text(err).font(.system(size: 11.5)).foregroundStyle(.red)
                        case .downloaded:
                            Text("已安装最新完整词库 v\(MacLexiconCatalog.current.version)（SHA-256 校验通过）。")
                                .font(.system(size: 11.5))
                                .foregroundStyle(.green)
                        case .notDownloaded:
                            Text("完整词库尚未下载完成，当前正使用内置 AOSP 基础词库兜底。")
                                .font(.system(size: 11.5))
                                .foregroundStyle(.secondary)
                        }

                        Divider()

                        HStack {
                            VStack(alignment: .leading, spacing: 4) {
                                Text(runtime.trigramSource?.summary ?? "三元语言模型尚未下载")
                                    .font(.system(size: 13, weight: .semibold))
                                Text(MacLexiconCatalog.currentTrigramLM.sources)
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            trigramActionButton
                        }

                        switch downloader.trigramState {
                        case .downloading(let received, let total):
                            VStack(alignment: .leading, spacing: 3) {
                                ProgressView(value: downloader.trigramState.fraction)
                                Text("正在下载语言模型：\(ByteCountFormatter.string(fromByteCount: received, countStyle: .file)) / \(ByteCountFormatter.string(fromByteCount: total, countStyle: .file))")
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(.secondary)
                            }
                        case .verifying(let msg):
                            HStack(spacing: 6) {
                                ProgressView().controlSize(.small)
                                Text(msg).font(.system(size: 11.5)).foregroundStyle(.secondary)
                            }
                        case .failed(let err):
                            Text(err).font(.system(size: 11.5)).foregroundStyle(.red)
                        case .downloaded:
                            Text("已安装最新三元语言模型 v\(MacLexiconCatalog.currentTrigramLM.version)（SHA-256 校验通过，与完整词库协同提准）。")
                                .font(.system(size: 11.5))
                                .foregroundStyle(.green)
                        case .notDownloaded:
                            Text("三元语言模型尚未下载，连网后将自动后台下载（约 \(ByteCountFormatter.string(fromByteCount: MacLexiconCatalog.currentTrigramLM.bytes, countStyle: .file))）。")
                                .font(.system(size: 11.5))
                                .foregroundStyle(.secondary)
                        }

                        Divider()

                        DownloadSourceRow(source: $settings.downloadSource)

                        HStack {
                            Button("打开词库目录") {
                                NSWorkspace.shared.open(runtime.paths.lexiconDirectory)
                            }
                            Spacer()
                        }
                    }
                    .padding(8)
                }

                GroupBox("关于 AI 拼音 macOS 版") {
                    VStack(alignment: .leading, spacing: 6) {
                        let ver = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "1.1.2"
                        let bld = Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "1"
                        let rssMiB = Double(MacRustEngine.residentFootprintBytes) / (1024 * 1024)
                        Text("版本：v\(ver) (\(bld)) · Apple Silicon 原生")
                            .font(.system(size: 13, weight: .medium))
                        Text(String(format: "当前进程物理内存占用：%.1f MiB", rssMiB))
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                        Text("引擎核心基于 Rust + 雾凇拼音 rime-ice（GPL-3.0）+ Fcitx5 libime（LGPL-2.1+）+ llama.cpp（MIT）。所有输入与学习均在本地完成，除非您主动启用云端 API。")
                            .font(.system(size: 11.5))
                            .foregroundStyle(.secondary)
                        Link("开源仓库：github.com/hellomyworkid-tech/rust-ai-pinyin-ime", destination: URL(string: "https://github.com/hellomyworkid-tech/rust-ai-pinyin-ime")!)
                            .font(.system(size: 12))
                    }
                    .padding(8)
                }
            }
            .padding(4)
        }
    }

    @ViewBuilder
    private var lexiconActionButton: some View {
        switch downloader.lexiconState {
        case .downloading, .verifying:
            Button("取消") {
                downloader.cancelLexiconDownload()
            }
        case .downloaded:
            Button("重新检查") {
                downloader.refreshDiskStates()
                runtime.reloadEngineWithBestLexicon()
            }
        case .notDownloaded, .failed:
            Button("立即下载") {
                downloader.startLexiconDownload()
            }
        }
    }

    @ViewBuilder
    private var trigramActionButton: some View {
        switch downloader.trigramState {
        case .downloading, .verifying:
            Button("取消") {
                downloader.cancelTrigramLMDownload()
            }
        case .downloaded:
            Button("重新检查") {
                downloader.refreshDiskStates()
                runtime.reloadEngineWithBestLexicon()
            }
        case .notDownloaded, .failed:
            Button("立即下载") {
                downloader.startTrigramLMDownload()
            }
        }
    }
}
