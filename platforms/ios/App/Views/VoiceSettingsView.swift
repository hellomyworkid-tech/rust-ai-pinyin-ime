import AVFAudio
import Speech
import SwiftUI
import UIKit

/// 语音输入：独立管理键盘语音键、麦克风权限、离线语音识别引擎（Apple / SenseVoice）及 AI 语音整理。
struct VoiceSettingsView: View {
    @EnvironmentObject private var settings: SettingsStore
    @EnvironmentObject private var voice: VoiceModelMonitor
    @EnvironmentObject private var voiceASRDownloads: VoiceASRDownloadManager
    @EnvironmentObject private var apple: AppleModelMonitor
    @EnvironmentObject private var downloads: ModelDownloadManager
    @EnvironmentObject private var network: NetworkMonitor
    @Environment(\.openURL) private var openURL

    var body: some View {
        Form {
            Section {
                Toggle("键盘显示语音键", isOn: settings.binding(\.voiceInput))
                    .accessibilityIdentifier("toggle-voiceInput")

                HStack {
                    Text("麦克风权限")
                    Spacer()
                    microphoneAccessory
                }
            } header: {
                Text("基础开关")
            } footer: {
                Text("点键盘顶部的麦克风即可直接说话，需要打开「允许完全访问」（设置 › 通用 › 键盘 › 键盘 › AI 拼音）。")
            }

            Section {
                Toggle("边说边输（识别即上屏）", isOn: settings.binding(\.voiceDirectInsertEnabled))
                Text("Apple 和 SenseVoice 的中间结果会在输入框中实时更新，完成时定稿。云端和 Qwen3 仅在返回最终结果后上屏。")
                    .font(.footnote).foregroundStyle(.secondary)
                Toggle("词库配对纠错", isOn: settings.binding(\.voiceLexiconMatchEnabled))
                Text("在本机结合个人词典、常用语和系统词库匹配同音字词，再按设置润色。关闭后不使用个人词表或同音纠错。")
                    .font(.footnote).foregroundStyle(.secondary)
            } header: {
                Text("上屏方式")
            }

            Section {
                ForEach(IMESettings.VoiceASRMode.allCases, id: \.self) { mode in
                    voiceASRModeRow(mode)
                }
            } header: {
                Text("语音识别方式")
            } footer: {
                Text("仅云端识别会上传录音。单独开启云端润色后，转写文字也会发送至选词服务。")
            }

            Section {
                switch settings.settings.voiceASRMode {
                case .apple:
                    HStack {
                        Text("系统语音模型（普通话）")
                        Spacer()
                        voiceModelAccessory
                    }
                    if let error = voice.downloadError, !error.isEmpty {
                        Text(error)
                            .font(.footnote)
                            .foregroundStyle(.red)
                    }

                case .qwen3ASR:
                    QwenControls()
                case .cloud:
                    CloudVoiceControls()
                case .senseVoice:
                    if network.isExpensive {
                        Label("现在用的是蜂窝网络或个人热点，下载模型会消耗流量。", systemImage: "antenna.radiowaves.left.and.right")
                            .font(.subheadline)
                            .foregroundStyle(.orange)
                    }
                    VoiceASRModelRow(model: VoiceASRModelCatalog.defaultModel)
                }
            } header: {
                Text(Self.voiceASRModeTitle(settings.settings.voiceASRMode))
            }

            Section {
                Toggle("转写后 AI 润色", isOn: settings.binding(\.voiceAIPolishEnabled))
                Text("开启后，语音转写完成会自动调用「AI 选词」中配置的云端模型去除口癖并补全标点；未配置或超时自动保留原文。开启时取代下方本地整理。")
                    .font(.footnote).foregroundStyle(.secondary)
                Toggle(isOn: settings.binding(\.voicePolish)) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("AI 整理语音结果")
                        Text(apple.status.voicePolishSubtitle(hasLocalModel: !downloads.downloadedIDs.isEmpty))
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                .disabled(settings.settings.voiceAIPolishEnabled)
                .accessibilityIdentifier("toggle-voicePolish")
            } header: {
                Text("语音整理")
            }
        }
        .navigationTitle("语音输入")
        .task {
            voice.refresh()
            voiceASRDownloads.refresh()
            apple.refresh()
        }
    }

    private func voiceASRModeRow(_ mode: IMESettings.VoiceASRMode) -> some View {
        let selected = settings.settings.voiceASRMode == mode
        return Button {
            settings.update { $0.voiceASRMode = mode }
        } label: {
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(selected ? Color.accentColor : Color.secondary)
                    .font(.title3)
                VStack(alignment: .leading, spacing: 3) {
                    Text(Self.voiceASRModeTitle(mode))
                        .font(.headline)
                        .foregroundStyle(.primary)
                    Text(Self.voiceASRModeSummary(mode))
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("voiceASRMode-\(mode.rawValue)")
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    static func voiceASRModeTitle(_ mode: IMESettings.VoiceASRMode) -> String {
        switch mode {
        case .qwen3ASR: return "Qwen3-ASR 0.6B（本地）"
        case .cloud: return "云端模型（API）"
        case .apple: return "Apple 系统离线语音"
        case .senseVoice: return "本地语音模型（SenseVoice）"
        }
    }

    static func voiceASRModeSummary(_ mode: IMESettings.VoiceASRMode) -> String {
        switch mode {
        case .qwen3ASR: return "4-bit · 约 713 MB。键盘录音后在主 App 转写，返回键盘点麦克风上屏。"
        case .cloud: return "录音结束时向指定服务商上传音频。需允许完全访问。"
        case .apple:
            return "系统自带，无需额外下载，几乎不占键盘内存；说话时边说边出字。"
        case .senseVoice:
            return "需下载约 182 MB 模型；普通话口语、轻声和中英混说更准，停顿或说完后出字，运行时会多占键盘内存。"
        }
    }

    @ViewBuilder
    private var voiceModelAccessory: some View {
        if let progress = voice.downloadProgress {
            HStack(spacing: 8) {
                ProgressView(value: progress)
                    .frame(width: 72)
                Text("\(Int((progress * 100).rounded()))%")
                    .font(.footnote.monospacedDigit())
                    .foregroundStyle(.secondary)
            }
        } else {
            switch voice.modelStatus {
            case .installed:
                Label("已就绪", systemImage: "checkmark.circle.fill")
                    .font(.subheadline)
                    .foregroundStyle(.green)
            case .downloading:
                HStack(spacing: 6) {
                    ProgressView()
                    Text("下载中")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            case .supported:
                Button("下载") {
                    voice.download()
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
            case .unsupported:
                Text("这台设备不支持")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            case nil:
                ProgressView()
            @unknown default:
                Text("状态未知")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
        }
    }

    @ViewBuilder
    private var microphoneAccessory: some View {
        switch voice.micPermission {
        case .granted:
            Text("已允许")
                .font(.subheadline)
                .foregroundStyle(.secondary)
        case .undetermined:
            Button("允许麦克风") {
                voice.requestMicrophone()
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
        case .denied:
            Button("去设置") {
                if let url = URL(string: UIApplication.openSettingsURLString) {
                    openURL(url)
                }
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
        @unknown default:
            Text("未允许")
                .font(.footnote)
                .foregroundStyle(.secondary)
        }
    }
}

private struct VoiceASRModelRow: View {
    let model: VoiceASRModel
    @EnvironmentObject private var downloads: VoiceASRDownloadManager

    private enum Prompt { case cellular, delete }
    @State private var prompt: Prompt?
    @State private var spaceAlert: String?

    private var state: ModelDownloadState { downloads.state(of: model) }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            VStack(alignment: .leading, spacing: 2) {
                Text(model.title).font(.headline)
                Text(model.subtitle).font(.footnote).foregroundStyle(.secondary)
            }
            Text("大小 \(ByteFormat.string(model.bytes)) · 仅在语音输入时按需加载，说完自动释放内存")
                .font(.footnote)
                .foregroundStyle(.secondary)
            statusView
        }
        .padding(.vertical, 4)
        .confirmationDialog(
            prompt == .delete ? "删除「\(model.title)」？" : "现在用的是蜂窝网络或个人热点",
            isPresented: Binding(get: { prompt != nil }, set: { if !$0 { prompt = nil } }),
            titleVisibility: .visible
        ) {
            if prompt == .delete {
                Button("删除", role: .destructive) { downloads.delete(model) }
            } else {
                Button("继续下载（\(ByteFormat.string(model.bytes))）") { downloads.start(model) }
            }
            Button("取消", role: .cancel) {}
        } message: {
            if prompt == .delete {
                Text("模型文件会从这台设备上删除，以后想用本地语音模型需要重新下载。")
            } else {
                Text("下载「\(model.title)」大约要用 \(ByteFormat.string(model.bytes)) 流量。建议连上 Wi-Fi 再下。")
            }
        }
        .alert("存储空间不够", isPresented: Binding(get: { spaceAlert != nil }, set: { if !$0 { spaceAlert = nil } })) {
            Button("好") { spaceAlert = nil }
        } message: {
            Text(spaceAlert ?? "")
        }
    }

    @ViewBuilder
    private var statusView: some View {
        switch state {
        case .notDownloaded:
            VStack(alignment: .leading, spacing: 8) {
                Label("下载完成后即可使用；未下载前键盘会提示前往这里下载。", systemImage: "info.circle")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                actionButton("下载模型（\(ByteFormat.string(model.bytes))）", systemImage: "arrow.down.circle", id: "download") {
                    begin()
                }
            }

        case .downloading(let received, let total):
            progressView(received: received, total: total, caption: nil)
            HStack(spacing: 16) {
                actionButton("暂停", systemImage: "pause.circle", id: "pause") { downloads.pause(model) }
                actionButton("取消", systemImage: "xmark.circle", role: .destructive, id: "cancel") { downloads.cancel(model) }
            }

        case .paused(let received, let total):
            progressView(received: received, total: total, caption: "已暂停")
            HStack(spacing: 16) {
                actionButton("继续", systemImage: "play.circle", id: "resume") { begin() }
                actionButton("取消", systemImage: "xmark.circle", role: .destructive, id: "cancel") { downloads.cancel(model) }
            }

        case .finishing:
            HStack(spacing: 8) {
                ProgressView()
                Text("正在校验文件…").font(.subheadline).foregroundStyle(.secondary)
            }

        case .downloaded:
            HStack {
                Label("已就绪", systemImage: "checkmark.circle.fill")
                    .font(.subheadline)
                    .foregroundStyle(.green)
                Spacer()
                actionButton("删除", systemImage: "trash", role: .destructive, id: "delete") { prompt = .delete }
            }

        case .failed(let failure):
            Label(failure.message, systemImage: "exclamationmark.triangle.fill")
                .font(.subheadline)
                .foregroundStyle(.red)
                .accessibilityIdentifier("failure-\(model.id)")
            HStack(spacing: 16) {
                actionButton("重试", systemImage: "arrow.clockwise", id: "retry") { begin() }
                actionButton("放弃", systemImage: "xmark.circle", role: .destructive, id: "cancel") { downloads.cancel(model) }
            }
        }
    }

    private func progressView(received: Int64, total: Int64, caption: String?) -> some View {
        let fraction = total > 0 ? min(1, Double(received) / Double(total)) : 0
        let numbers = received > 0
            ? "\(ByteFormat.string(received)) / \(ByteFormat.string(total))（\(Int(fraction * 100))%）"
            : nil
        return VStack(alignment: .leading, spacing: 4) {
            ProgressView(value: fraction)
                .accessibilityIdentifier("progress-\(model.id)")
            Text([caption, numbers].compactMap { $0 }.joined(separator: " · "))
                .font(.footnote.monospacedDigit())
                .foregroundStyle(.secondary)
        }
    }

    private func actionButton(_ title: String, systemImage: String, role: ButtonRole? = nil, id: String,
                              action: @escaping () -> Void) -> some View {
        Button(role: role, action: action) {
            Label(title, systemImage: systemImage)
        }
        .buttonStyle(.borderless)
        .accessibilityIdentifier("\(id)-\(model.id)")
    }

    private func begin() {
        switch downloads.preflight(model) {
        case .ok:
            downloads.start(model)
        case .cellular:
            prompt = .cellular
        case .insufficientSpace(let needed, let available):
            spaceAlert = "下载「\(model.title)」需要约 \(ByteFormat.string(needed))（含余量），这台设备上只剩 \(ByteFormat.string(available))。清理一些空间后再试。"
        }
    }
}

private struct QwenControls: View {
    @ObservedObject private var model = QwenManager.shared
    @Environment(\.scenePhase) private var scenePhase
    var body: some View {
        Group {
            if QwenBundle.directory == nil {
                Text("当前签名没有可用的 App Group，无法与键盘共享模型。")
            } else if let progress = model.progress {
                ProgressView(value: progress) { Text(progress >= 1 ? "校验中…" : "下载中 · \(Int(progress * 100))%") }
                Button("取消下载") { model.cancel() }
            } else if model.installed {
                Text("已下载 · \(model.size)")
                if model.recognizing {
                    ProgressView("本地转写中，请保持前台…")
                    Button("取消转写") { model.cancel() }
                } else {
                    if model.pending {
                        Button("转写键盘录音") { model.recognize() }
                    }
                    if !model.result.isEmpty {
                        Text(model.result).textSelection(.enabled)
                        Text("回到输入框，点键盘麦克风插入结果。")
                    }
                    if model.pending || !model.result.isEmpty {
                        Button("丢弃暂存语音与结果", role: .destructive) { model.discard() }
                    }
                    Button("删除模型和暂存数据", role: .destructive) { model.delete() }
                }
            } else {
                Button("下载 Qwen3-ASR 4-bit · \(model.size)") { model.download() }
            }
            Text("需共享容器和支持 Metal 的设备。最长录音 30 秒。录音和结果在本机暂存，10 分钟后再访问时清理。")
                .font(.footnote).foregroundStyle(.secondary)
            if !model.message.isEmpty { Text(model.message).foregroundStyle(.red) }
        }
        .onAppear { model.refresh() }
        .onChange(of: scenePhase) { _, phase in if phase == .active { model.refresh() } }
    }
}

private struct CloudVoiceControls: View {
    @EnvironmentObject private var store: SettingsStore
    @State private var testing = false
    @State private var result = ""
    @AppStorage("customVoiceURL") private var customURL = ""
    @AppStorage("customVoiceModel") private var customModel = ""

    private func preset(_ id: String, _ title: String, _ url: String, _ model: String) -> some View {
        Button {
            let previous = store.settings
            if previous.cloudASRProvider == "custom" {
                if id == "custom" { return }
                customURL = previous.cloudASRBaseURL
                customModel = previous.cloudASRModel
            }
            store.update {
                if $0.cloudASRBaseURL != url { $0.cloudASRAPIKey = "" }
                $0.cloudASRProvider = id
                $0.cloudASRBaseURL = url
                $0.cloudASRModel = model
            }
            result = ""
        } label: {
            HStack {
                Text(title)
                Spacer()
                if store.settings.cloudASRProvider == id { Image(systemName: "checkmark") }
            }
        }.buttonStyle(.borderless)
    }

    private func field(_ key: WritableKeyPath<IMESettings, String>) -> Binding<String> {
        Binding(get: { store.settings[keyPath: key] }, set: { value in
            store.update {
                if key == \.cloudASRBaseURL && value != $0.cloudASRBaseURL { $0.cloudASRAPIKey = "" }
                $0[keyPath: key] = value
            }
            result = ""
        })
    }

    var body: some View {
        Group {
            preset("siliconflow", "硅基流动 SiliconFlow", "https://api.siliconflow.cn/v1", "FunAudioLLM/SenseVoiceSmall")
            preset("groq", "Groq", "https://api.groq.com/openai/v1", "whisper-large-v3-turbo")
            preset("zhipu", "智谱 BigModel", "https://open.bigmodel.cn/api/paas/v4", "glm-asr")
            preset("custom", "自建中转", customURL, customModel)
            TextField("Base URL（HTTPS）", text: field(\.cloudASRBaseURL)).keyboardType(.URL)
            SecureField("API Key", text: field(\.cloudASRAPIKey))
            TextField("模型名称", text: field(\.cloudASRModel))
            Button(testing ? "测试中…" : "测试连接") {
                let api = store.settings.voiceAPI
                guard api.valid else { result = "请检查 HTTPS 地址、密钥和模型名称"; return }
                testing = true
                result = ""
                Task {
                    defer { testing = false }
                    let start = ProcessInfo.processInfo.systemUptime
                    do {
                        _ = try await api.transcribe(Data(count: 16000))
                        result = "连接成功 · \(Int((ProcessInfo.processInfo.systemUptime - start) * 1000)) ms"
                    } catch { result = "测试失败：\(error.localizedDescription)" }
                }
            }
            if !result.isEmpty { Text(result).font(.footnote) }
            Text("测试发送 0.5 秒静音，部分服务可能拒绝。密钥存入共享设置，修改地址将清空密钥。请仅使用可信服务。")
                .font(.footnote).foregroundStyle(.secondary)
        }
        .textInputAutocapitalization(.never).autocorrectionDisabled().disabled(testing)
    }
}
