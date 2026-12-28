import SwiftUI
import UIKit

/// AI 选词：选方式；Apple 端侧模型显示实时可用状态；本地模型管理下载。
struct AIChoiceView: View {
    @EnvironmentObject private var settings: SettingsStore
    @EnvironmentObject private var apple: AppleModelMonitor
    @EnvironmentObject private var downloads: ModelDownloadManager
    @EnvironmentObject private var network: NetworkMonitor

    var body: some View {
        Form {
            Section {
                Toggle("AI 选词", isOn: settings.binding(\.aiChoiceEnabled))
            } footer: {
                Text("后台异步重排候选词，不阻塞打字。关闭后保留上次选择的引擎。键盘下次出现时生效。")
            }
            Section("App Group") {
                if let id = AppGroup.activeGroupID {
                    Text("✅ 已共享（\(id)）")
                } else {
                    Text("⚠️ 未检测到共享 App Group（键盘无法读取此设置，请在自签工具中为 App 与键盘分配同一 App Group）")
                }
            }
            .font(.footnote)
            if settings.settings.aiChoiceEnabled {
                Section("选词引擎") {
                    ForEach(IMESettings.AIMode.allCases.filter { $0 != .off }, id: \.self) { mode in
                        modeRow(mode)
                    }
                }
            }

            switch settings.settings.aiMode {
            case .cloud:
                CloudSection(draft: settings.settings)
            case .off:
                Section {
                    Text("键盘只按词频和规则排序候选，不调用任何模型。")
                        .font(.subheadline)
                }
            case .apple:
                AppleModelSection()
            case .local:
                LocalModelSection()
            case .nova:
                Section {
                    ForEach(NovaModel.all, id: \.id) { model in
                        novaModelRow(model)
                    }
                } header: {
                    Text("Nova 模型")
                } footer: {
                    Text("Lite 随键盘内置，66 MB。GPT-2 v1 是星语 v1 原始 12 层模型（完整 156 张量，tree_lm 前缀树直读），约 111 MB，内存占用和生成耗时都明显更高，仅用于真机对比测试；没打包 v1 或可用内存不足时自动回退 Lite，Lite 也用不了时才关闭模型。切换模型后重新呼出键盘生效。")
                }
                Section {
                    Text("\(selectedNovaModel.title)：\(selectedNovaModel.note)。与「本地模型」互斥，同一时刻只运行一个。")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                    if !selectedNovaModel.isReady {
                        Label("当前构建没有内置 \(selectedNovaModel.modelFileName)，请用 \(selectedNovaModel.id == NovaModel.gpt2V1.id ? "NOVA_GPT2_MODEL" : "NOVA_LITE_MODEL") 指定模型后重新构建键盘。", systemImage: "exclamationmark.triangle")
                            .font(.footnote)
                            .foregroundStyle(.orange)
                    }
                } header: {
                    Text("星语 Nova")
                }
            }
        }
        .navigationTitle("AI 选词")
    }

    private var selectedNovaModel: NovaModel {
        NovaModel.find(settings.settings.novaModelID) ?? NovaModel.lite
    }

    private func novaModelRow(_ model: NovaModel) -> some View {
        let selectedID = settings.settings.novaModelID ?? NovaModel.lite.id
        let selected = selectedID == model.id
        let ready = model.isReady
        return Button {
            settings.update { $0.novaModelID = model.id }
        } label: {
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(selected ? Color.accentColor : Color.secondary)
                    .font(.title3)
                VStack(alignment: .leading, spacing: 3) {
                    Text(model.title).font(.headline).foregroundStyle(.primary)
                    Text(model.note).font(.footnote).foregroundStyle(.secondary)
                    if !ready {
                        Text("当前构建未内置 \(model.modelFileName)")
                            .font(.caption)
                            .foregroundStyle(.orange)
                    }
                }
                Spacer(minLength: 0)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(!ready)
        .accessibilityIdentifier("nova-model-\(model.id)")
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private func modeRow(_ mode: IMESettings.AIMode) -> some View {
        let selected = settings.settings.aiMode == mode
        return Button {
            settings.update { $0.aiMode = mode }
        } label: {
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(selected ? Color.accentColor : Color.secondary)
                    .font(.title3)
                VStack(alignment: .leading, spacing: 3) {
                    Text(Self.title(mode)).font(.headline).foregroundStyle(.primary)
                    Text(Self.summary(mode)).font(.footnote).foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("mode-\(mode.rawValue)")
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    static func title(_ mode: IMESettings.AIMode) -> String {
        switch mode {
        case .cloud: return "云端模型（OpenAI 兼容 API）"
        case .off: return "关闭"
        case .apple: return "Apple 端侧模型"
        case .local: return "本地模型"
        case .nova: return "星语 Nova（内置）"
        }
    }

    static func summary(_ mode: IMESettings.AIMode) -> String {
        switch mode {
        case .cloud: return "需允许完全访问。会将拼音和前 10 个候选发送至所选服务商，不发送上文。"
        case .off: return "只按规则选词，不使用任何模型。"
        case .apple: return "用系统自带的 Apple 智能模型。不用下载，几乎不占键盘内存；需要支持 Apple 智能的设备。实测选词不如本地模型准，每次约等半秒。"
        case .local: return "下载一个开源小模型，在键盘里运行。要下载约 400–500 MB，键盘运行时多占 50–80 MB 内存；实测选词更准，约 0.1 秒出结果。"
        case .nova: return "星语 Nova Lite 直接内置在键盘里，无需下载和联网，自签也能用。逐字 beam 整句生成，准确率比本地 Qwen 更高。"
        }
    }
}

// MARK: - Apple 端侧模型

private struct AppleModelSection: View {
    @EnvironmentObject private var apple: AppleModelMonitor

    var body: some View {
        Section {
            HStack(spacing: 12) {
                Image(systemName: apple.status.isAvailable ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                    .font(.title2)
                    .foregroundStyle(apple.status.isAvailable ? Color.green : Color.orange)
                Text(apple.status.title).font(.headline)
            }
            Text(apple.status.explanation).font(.subheadline)
            if apple.status == .appleIntelligenceNotEnabled {
                Button("打开设置") {
                    if let url = URL(string: UIApplication.openSettingsURLString) { UIApplication.shared.open(url) }
                }
            }
        } header: {
            Text("Apple 端侧模型状态")
        } footer: {
            Text("状态每隔几秒自动刷新。")
        }
        .accessibilityIdentifier("appleStatus")
        // 页面可见期间轮询：用户去系统设置里打开 Apple 智能、模型下载好，都会自己变
        .task {
            while !Task.isCancelled {
                apple.refresh()
                try? await Task.sleep(for: .seconds(3))
            }
        }
    }
}

// MARK: - 本地模型

private struct LocalModelSection: View {
    @EnvironmentObject private var settings: SettingsStore
    @EnvironmentObject private var downloads: ModelDownloadManager
    @EnvironmentObject private var network: NetworkMonitor

    var body: some View {
        Section {
            if network.isExpensive {
                Label("现在用的是蜂窝网络或个人热点，下载模型会消耗流量。", systemImage: "antenna.radiowaves.left.and.right")
                    .font(.subheadline)
                    .foregroundStyle(.orange)
            }
            if !hasUsableModel {
                Label("还没有可用的模型。下载并选中一个之前，键盘按规则选词。", systemImage: "info.circle")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
            ForEach(downloads.catalog) { model in
                ModelRow(model: model)
            }
        } header: {
            Text("可下载的模型")
        } footer: {
            Text("模型存在 App 和键盘共用的位置，不会进备份。iOS 对键盘的内存限制很严，剩余内存不够时键盘会暂时不加载模型，改按规则选词，不影响打字。")
        }
    }

    private var hasUsableModel: Bool {
        guard let id = settings.settings.localModelID else { return false }
        return downloads.downloadedIDs.contains(id)
    }
}

private struct ModelRow: View {
    let model: LocalModel
    @EnvironmentObject private var settings: SettingsStore
    @EnvironmentObject private var downloads: ModelDownloadManager

    /// 同一个视图上叠多个 confirmationDialog 只有最后一个会弹出，所以合成一个，按内容切换
    private enum Prompt { case cellular, delete }
    @State private var prompt: Prompt?
    @State private var spaceAlert: String?

    private var state: ModelDownloadState { downloads.state(of: model) }
    private var selected: Bool { settings.settings.localModelID == model.id }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            header
            Text("大小 \(ByteFormat.string(model.bytes)) · 键盘运行时约占 \(model.residentMiB) MB 内存")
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
                Text("文件会从这台设备上删除，以后想用要重新下载。")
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

    private var header: some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: 2) {
                Text(model.title).font(.headline)
                Text(model.note).font(.footnote).foregroundStyle(.secondary)
            }
            Spacer()
            if state == .downloaded {
                Button {
                    settings.update { $0.localModelID = model.id }
                } label: {
                    Label(selected ? "使用中" : "使用", systemImage: selected ? "checkmark.circle.fill" : "circle")
                        .labelStyle(.titleAndIcon)
                }
                .buttonStyle(.borderless)
                .disabled(selected)
                .accessibilityIdentifier("use-\(model.id)")
            }
        }
    }

    @ViewBuilder
    private var statusView: some View {
        switch state {
        case .notDownloaded:
            button("下载", systemImage: "arrow.down.circle", id: "download") { begin() }

        case .downloading(let received, let total):
            progress(received: received, total: total, caption: nil)
            HStack(spacing: 16) {
                button("暂停", systemImage: "pause.circle", id: "pause") { downloads.pause(model) }
                button("取消", systemImage: "xmark.circle", role: .destructive, id: "cancel") { downloads.cancel(model) }
            }

        case .paused(let received, let total):
            progress(received: received, total: total, caption: "已暂停")
            HStack(spacing: 16) {
                button("继续", systemImage: "play.circle", id: "resume") { begin() }
                button("取消", systemImage: "xmark.circle", role: .destructive, id: "cancel") { downloads.cancel(model) }
            }

        case .finishing:
            HStack(spacing: 8) {
                ProgressView()
                Text("正在校验文件…").font(.subheadline).foregroundStyle(.secondary)
            }

        case .downloaded:
            HStack {
                Label("已下载", systemImage: "checkmark.seal").font(.subheadline).foregroundStyle(.green)
                Spacer()
                button("删除", systemImage: "trash", role: .destructive, id: "delete") { prompt = .delete }
            }

        case .failed(let failure):
            Label(failure.message, systemImage: "exclamationmark.triangle.fill")
                .font(.subheadline)
                .foregroundStyle(.red)
                .accessibilityIdentifier("failure-\(model.id)")
            HStack(spacing: 16) {
                button("重试", systemImage: "arrow.clockwise", id: "retry") { begin() }
                button("放弃", systemImage: "xmark.circle", role: .destructive, id: "cancel") { downloads.cancel(model) }
            }
        }
    }

    private func progress(received: Int64, total: Int64, caption: String?) -> some View {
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

    private func button(_ title: String, systemImage: String, role: ButtonRole? = nil, id: String,
                        action: @escaping () -> Void) -> some View {
        Button(role: role, action: action) {
            Label(title, systemImage: systemImage)
        }
        .buttonStyle(.borderless)
        .accessibilityIdentifier("\(id)-\(model.id)")
    }

    /// 下载 / 继续 / 重试都先过检查：空间不够就说，蜂窝网络先问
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

private struct CloudSection: View {
    @EnvironmentObject private var store: SettingsStore
    @State var draft: IMESettings
    @State private var testing = false
    @State private var result = ""
    @AppStorage("customCloudBaseURL") private var customURL = ""
    @AppStorage("customCloudModel") private var customModel = ""

    private func field(_ path: WritableKeyPath<IMESettings, String>) -> Binding<String> {
        Binding(get: { draft[keyPath: path] }, set: { value in
            if path == \.cloudBaseURL && value != draft.cloudBaseURL { draft.cloudAPIKey = "" }
            if path != \.cloudAPIKey { draft.cloudProvider = "custom" }
            draft[keyPath: path] = value
            result = ""
        })
    }

    private func preset(_ id: String, _ title: String, _ url: String, _ model: String) -> some View {
        Button {
            let old = draft
            if old.cloudProvider == "custom" {
                if id == "custom" { return }
                customURL = old.cloudBaseURL
                customModel = old.cloudModel
            }
            if draft.cloudBaseURL != url { draft.cloudAPIKey = "" }
            draft.cloudProvider = id
            draft.cloudBaseURL = url
            draft.cloudModel = model
            result = ""
        } label: {
            HStack {
                Text(title)
                Spacer()
                if draft.cloudProvider == id { Image(systemName: "checkmark") }
            }
        }
    }

    var body: some View {
        Section("服务商") {
            preset("zhipu", "智谱免费", "https://open.bigmodel.cn/api/paas/v4", "glm-4-flash")
            preset("siliconflow", "硅基流动 SiliconFlow", "https://api.siliconflow.cn/v1", "Qwen/Qwen2.5-7B-Instruct")
            preset("gemini", "Gemini", "https://generativelanguage.googleapis.com/v1beta/openai", "gemini-2.5-flash-lite")
            preset("custom", "自建中转", customURL, customModel)
        }
        .disabled(testing)
        Section {
            TextField("Base URL（HTTPS）", text: field(\.cloudBaseURL)).keyboardType(.URL)
            SecureField("API Key", text: field(\.cloudAPIKey))
            TextField("Model", text: field(\.cloudModel))
            Picker("云端超时", selection: $draft.cloudTimeoutMs) {
                ForEach(IMESettings.cloudTimeoutOptions, id: \.self) { ms in
                    Text("\(String(ms)) ms").tag(ms)
                }
            }
            .onChange(of: draft.cloudTimeoutMs) { result = "" }
            Button("保存") {
                guard draft.cloudAPIKey.isEmpty || CloudChat(draft) != nil else {
                    result = "请检查 HTTPS 地址、密钥和模型名称"
                    return
                }
                store.update {
                    $0.cloudProvider = draft.cloudProvider
                    $0.cloudBaseURL = draft.cloudBaseURL
                    $0.cloudAPIKey = draft.cloudAPIKey
                    $0.cloudModel = draft.cloudModel
                    $0.cloudTimeoutMs = draft.cloudTimeoutMs
                }
                result = store.saveError ?? "已保存"
            }
            Button(testing ? "测试中…" : "测试连接") {
                testing = true
                result = ""
                Task {
                    defer { testing = false }
                    do {
                        let ms = try await CloudReranker.testConnection(settings: draft)
                        result = "连接成功 · \(ms) ms"
                    } catch {
                        result = "连接失败：\(error.localizedDescription)"
                    }
                }
            }
            if !result.isEmpty { Text(result).font(.footnote) }
        } footer: {
            Text("请在系统设置中为键盘开启「允许完全访问」才可联网。密钥保存在共享设置文件中，修改地址会清空密钥。仅使用可信服务。")
        }
        .textInputAutocapitalization(.never)
        .autocorrectionDisabled()
        .disabled(testing)
    }
}
