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
                ForEach(IMESettings.VoiceASRMode.allCases, id: \.self) { mode in
                    voiceASRModeRow(mode)
                }
            } header: {
                Text("语音识别方式")
            } footer: {
                Text("两种方式都在这台 iPhone 本地离线识别，录音绝不上传，并会自动结合个人词库纠正同音人名与专有名词。")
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

                case .senseVoice:
                    if let notice = network.metered.notice {
                        Label(notice, systemImage: "antenna.radiowaves.left.and.right")
                            .font(.subheadline)
                            .foregroundStyle(.orange)
                    }
                    VoiceASRModelRow(model: VoiceASRModelCatalog.defaultModel)
                    DownloadSourcePicker()
                }
            } header: {
                Text(settings.settings.voiceASRMode == .apple ? "系统语音模型" : "本地语音模型")
            } footer: {
                if settings.settings.voiceASRMode == .senseVoice, let hint = settings.settings.downloadSource.hint {
                    Text(hint)
                }
            }

            Section {
                Toggle(isOn: settings.binding(\.voicePolish)) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("AI 整理语音结果")
                        Text(apple.status.voicePolishSubtitle(hasLocalModel: !downloads.downloadedIDs.isEmpty))
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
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
        case .apple: return "Apple 系统离线语音"
        case .senseVoice: return "本地语音模型（SenseVoice）"
        }
    }

    static func voiceASRModeSummary(_ mode: IMESettings.VoiceASRMode) -> String {
        switch mode {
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
    /// 换了网络，「等待 Wi‑Fi」要跟着变
    @EnvironmentObject private var network: NetworkMonitor

    private enum Prompt: Equatable { case metered(MeteredNetwork), delete }
    @State private var prompt: Prompt?
    @State private var spaceAlert: String?

    private var state: ModelDownloadState { downloads.state(of: model) }
    private var remainingBytes: Int64 { downloads.remainingBytes(of: model) }

    private var promptTitle: String {
        if case .metered(let network) = prompt { return network.promptTitle }
        return "删除「\(model.title)」？"
    }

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
            promptTitle,
            isPresented: Binding(get: { prompt != nil }, set: { if !$0 { prompt = nil } }),
            titleVisibility: .visible
        ) {
            switch prompt {
            case .delete:
                Button("删除", role: .destructive) { downloads.delete(model) }
            case .metered(let network):
                Button("继续下载（\(ByteFormat.string(remainingBytes))）") { downloads.start(model, allowing: network) }
            case nil:
                EmptyView()
            }
            Button("取消", role: .cancel) {}
        } message: {
            switch prompt {
            case .delete:
                Text("模型文件会从这台设备上删除，以后想用本地语音模型需要重新下载。")
            case .metered(let network):
                Text(network.promptMessage(name: model.title, bytes: remainingBytes))
            case nil:
                EmptyView()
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
                    // 字号大时列表会把它截成一行
                    .fixedSize(horizontal: false, vertical: true)
                actionButton("下载模型（\(ByteFormat.string(model.bytes))）", systemImage: "arrow.down.circle", id: "download") {
                    begin()
                }
            }

        case .downloading(let received, let total):
            let blocked = downloads.blockedNetworks(of: model)
            progressView(received: received, total: total,
                     caption: blocked.isEmpty ? nil : blocked.waitingCaption)
            // 单独一行：三个按钮挤在一行，字号大时文字会被切掉
            if !blocked.isEmpty {
                actionButton(blocked.proceedTitle, systemImage: "arrow.down.circle", id: "proceed") { prompt = .metered(blocked) }
            }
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
            Label(downloads.message(for: failure, of: model), systemImage: "exclamationmark.triangle.fill")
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
            Label {
                Text(title)
            } icon: {
                // 列表里的图标不跟着按钮的 role 变色，不写就是「红字蓝图标」
                Image(systemName: systemImage)
                    .foregroundStyle(role == .destructive ? Color.red : Color.accentColor)
            }
        }
        .buttonStyle(.borderless)
        .accessibilityIdentifier("\(id)-\(model.id)")
    }

    private func begin() {
        switch downloads.preflight(model) {
        case .ok:
            downloads.start(model)
        case .metered(let network):
            prompt = .metered(network)
        case .insufficientSpace(let needed, let available):
            spaceAlert = "下载「\(model.title)」需要约 \(ByteFormat.string(needed))（含余量），这台设备上只剩 \(ByteFormat.string(available))。清理一些空间后再试。"
        }
    }
}
