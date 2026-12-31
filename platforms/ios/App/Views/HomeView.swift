import SwiftUI
import UIKit

/// 首页：键盘有没有添加、怎么添加、AI 选词路线对比引导、完全访问是什么、试打字。
struct HomeView: View {
    var onOpenAITab: (() -> Void)? = nil

    @EnvironmentObject private var keyboard: KeyboardInstallMonitor
    @State private var sample = ""
    @FocusState private var sampleFocused: Bool
    /// 步骤号的圆圈，跟着系统字号变大
    @ScaledMetric(relativeTo: .subheadline) private var stepCircle: CGFloat = 24

    var body: some View {
        Form {
            Section {
                statusRow
            } footer: {
                Text("检测方式：读取系统「已添加键盘」的列表。iOS 只告诉 App 键盘有没有被添加，看不出你此刻用的是哪个键盘。")
            }

            Section("三步添加键盘") {
                step(1, "点下面的按钮，打开 AI 拼音的设置页，点进「键盘」。")
                step(2, "打开「AI 拼音」右边的开关。")
                step(3, "回到任意输入框，长按键盘左下角的地球键，选「AI 拼音」。")
                Button {
                    openSettings()
                } label: {
                    Label("打开设置", systemImage: "gearshape")
                        // 不写这句，列表会把图标染成强调色，在蓝按钮上看不见
                        .labelStyle(.titleAndIcon)
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .accessibilityIdentifier("openSettingsButton")
            }

            LexiconSection()

            AIRouteSection(onOpenAITab: onOpenAITab)

            Section {
                ZStack(alignment: .topLeading) {
                    TextEditor(text: $sample)
                        .focused($sampleFocused)
                        .frame(minHeight: 120)
                        .scrollContentBackground(.hidden)
                        .accessibilityIdentifier("tryTextField")
                    if sample.isEmpty {
                        Text("点这里，试试 AI 拼音。打 nihao，点「你好」。")
                            .foregroundStyle(.tertiary)
                            .padding(.top, 8)
                            .padding(.leading, 5)
                            .allowsHitTesting(false)
                    }
                }
                if !sample.isEmpty {
                    Button("清空", role: .destructive) { sample = "" }
                }
            } header: {
                Text("试一试")
            } footer: {
                Text("键盘没有出现 AI 拼音时，长按地球键切换。")
            }
            Section {
                Text("中英文输入、完整词库和端侧 AI 选词都在本机运行，无需开启「允许完全访问」即可正常使用。")
                Text("开启后额外支持键盘内离线语音输入、按键音与触感反馈，以及从键盘快捷面板跳转回本应用并同步开关。键盘不联网，无论是否开启，打字与语音内容都只在本机处理。")
            } header: {
                Text("完全访问")
            } footer: {
                Text("可在上面「打开设置 › 键盘」中一并打开，或前往：设置 › 通用 › 键盘 › 键盘 › AI 拼音 › 允许完全访问")
            }

        }
        .navigationTitle("AI 拼音")
        .scrollDismissesKeyboard(.interactively)
    }

    private var statusRow: some View {
        HStack(spacing: 12) {
            Image(systemName: keyboard.isAdded ? "checkmark.circle.fill" : "exclamationmark.circle.fill")
                .font(.title2)
                .foregroundStyle(keyboard.isAdded ? Color.green : Color.orange)
            VStack(alignment: .leading, spacing: 2) {
                Text(keyboard.isAdded ? "键盘已添加" : "键盘还没有添加")
                    .font(.headline)
                Text(keyboard.isAdded ? "在任意输入框里切到 AI 拼音就能用。" : "按下面的三步添加。")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("keyboardStatus")
    }

    private func step(_ number: Int, _ text: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            Text("\(number)")
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(.white)
                .frame(width: stepCircle, height: stepCircle)
                .background(Circle().fill(Color.accentColor))
            Text(text)
        }
    }

    private func openSettings() {
        guard let url = URL(string: UIApplication.openSettingsURLString) else { return }
        UIApplication.shared.open(url)
    }
}

/// 首页的「词库与语言模型」一栏：完整词库和零拷贝三元语言模型下载到哪一步了。
/// 完整词库（雾凇全量词表，GPL-3.0）与三元语言模型（Fcitx5 libime，LGPL-2.1+）都不打进安装包，
/// 连上 Wi‑Fi 后由 App 自动下载并校验（见 AppModel.ensureLexicon）。
private struct LexiconSection: View {
    @EnvironmentObject private var settings: SettingsStore
    @EnvironmentObject private var lexicon: LexiconDownloadManager
    @EnvironmentObject private var network: NetworkMonitor
    /// 点了下载，正在问能不能用现在的网络
    @State private var asking: (release: LexiconRelease, network: MeteredNetwork)?

    private var allDownloaded: Bool {
        !lexicon.catalog.isEmpty && lexicon.catalog.allSatisfy { lexicon.state(of: $0) == .downloaded }
    }

    var body: some View {
        if !lexicon.catalog.isEmpty {
            Section {
                if allDownloaded {
                    Label(
                        lexicon.catalog.count > 1 ? "完整词库与三元语言模型已就绪" : "完整词库已就绪",
                        systemImage: "checkmark.circle.fill"
                    )
                    .foregroundStyle(.green)
                    .accessibilityIdentifier("lexiconStatus")
                } else {
                    ForEach(lexicon.catalog) { release in
                        row(release)
                            .accessibilityIdentifier(release.kind == .lexicon ? "lexiconStatus" : "trigramLMStatus")
                            // 挂在每一行上：挂在 Section 上会给每一行各弹一个
                            .confirmationDialog(
                                asking?.network.promptTitle ?? "",
                                isPresented: Binding(get: { asking?.release == release }, set: { if !$0 { asking = nil } }),
                                titleVisibility: .visible, presenting: asking
                            ) { asking in
                                Button("继续下载（\(ByteFormat.string(remainingBytes(release)))）") {
                                    lexicon.start(release, allowing: asking.network)
                                }
                                Button("取消", role: .cancel) {}
                            } message: { asking in
                                Text(asking.network.promptMessage(name: release.kind.displayName, bytes: remainingBytes(release)))
                            }
                    }
                    DownloadSourcePicker()
                }
            } header: {
                Text("词库与语言模型")
            } footer: {
                footerText
            }
        }
    }

    private func remainingBytes(_ release: LexiconRelease) -> Int64 {
        lexicon.remainingBytes(of: release)
    }

    /// 下载 / 继续 / 重试：蜂窝网络、低数据模式先问。空间不够由 start 报成失败，写在这一行里
    private func begin(_ release: LexiconRelease) {
        if network.metered.isEmpty {
            lexicon.start(release)
        } else {
            asking = (release, network.metered)
        }
    }

    private var footerText: Text {
        let lexBytes = lexicon.catalog.first(where: { $0.kind == .lexicon })?.bytes ?? LexiconCatalog.current.bytes
        let triBytes = lexicon.catalog.first(where: { $0.kind == .trigramLM })?.bytes ?? LexiconCatalog.currentTrigramLM.bytes
        let hint = allDownloaded ? "" : settings.settings.downloadSource.hint ?? ""
        return Text(
            "完整词库（约 \(ByteFormat.string(lexBytes))）和语言模型（约 \(ByteFormat.string(triBytes))）连上 Wi‑Fi 后会自动下载，用于提升全键和九宫格的整句选词准确率。下载完成前先用随 App 安装的基础词库。\(hint)"
        )
    }

    @ViewBuilder
    private func meteredNotice(_ release: LexiconRelease, isUpdate: Bool) -> some View {
        if !network.metered.isEmpty {
            let verb = isUpdate ? "更新" : "下载"
            let name = release.kind.displayName
            Label(network.isExpensive
                  ? "当前是蜂窝网络或个人热点：连上 Wi‑Fi 后会自动\(verb)\(name)，也可以点下面的按钮用流量\(verb)。"
                  : "已打开低数据模式，不会自动\(verb)\(name)，可以点下面的按钮\(verb)。",
                  systemImage: "antenna.radiowaves.left.and.right")
                .font(.footnote)
                .foregroundStyle(.orange)
        }
    }

    @ViewBuilder
    private func row(_ release: LexiconRelease) -> some View {
        let name = release.kind.displayName
        let isUpdate = LexiconCatalog.hasOlderInstalledVersion(current: release)
        switch lexicon.state(of: release) {
        case .downloaded:
            Label("\(name)已就绪", systemImage: "checkmark.circle.fill")
                .foregroundStyle(.green)
        case .downloading(let received, let total):
            let blocked = lexicon.blockedNetworks(of: release)
            VStack(alignment: .leading, spacing: 6) {
                progress(blocked.isEmpty ? (isUpdate ? "正在更新\(name)（\(release.version)）" : "正在下载\(name)")
                         : "\(name)：\(blocked.waitingCaption)",
                         received: received, total: total)
                if !blocked.isEmpty {
                    Button(blocked.proceedTitle) { asking = (release, blocked) }
                        .accessibilityIdentifier(release.kind == .lexicon ? "lexiconProceed" : "trigramLMProceed")
                }
            }
        case .paused(let received, let total):
            VStack(alignment: .leading, spacing: 6) {
                progress(isUpdate ? "新版\(name)更新已暂停" : "\(name)下载已暂停",
                         received: received, total: total)
                meteredNotice(release, isUpdate: isUpdate)
                Button(isUpdate ? "继续更新" : "继续下载") { begin(release) }
            }
        case .finishing:
            HStack(spacing: 10) {
                ProgressView()
                Text(isUpdate ? "正在校验、安装新版\(name)" : "正在校验、解压\(name)")
            }
        case .failed(let failure):
            VStack(alignment: .leading, spacing: 6) {
                Label(isUpdate ? "新版\(name)更新失败" : "\(name)下载失败",
                      systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(.orange)
                Text(lexicon.message(for: failure, of: release))
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                meteredNotice(release, isUpdate: isUpdate)
                Button("重试") { begin(release) }
                    .accessibilityIdentifier(release.kind == .lexicon ? "lexiconRetry" : "trigramLMRetry")
            }
        case .notDownloaded:
            VStack(alignment: .leading, spacing: 6) {
                #if DEBUG
                if release.kind == .lexicon, AppModel.keyboardBundlesFullLexicon {
                    Text("调试构建：键盘自带完整词库，不自动下载")
                }
                #endif
                Text(isUpdate
                     ? "发现新版\(name)（\(release.version)），更新完成前继续使用旧版"
                     : "\(name)还没有下载")
                meteredNotice(release, isUpdate: isUpdate)
                Button(isUpdate
                       ? "更新\(name)（约 \(ByteFormat.string(release.bytes))）"
                       : "下载\(name)（约 \(ByteFormat.string(release.bytes))）") {
                    begin(release)
                }
                .accessibilityIdentifier(release.kind == .lexicon ? "lexiconDownload" : "trigramLMDownload")
            }
        }
    }

    private func progress(_ title: String, received: Int64, total: Int64) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(title)
            ProgressView(value: Double(received), total: Double(max(total, max(received, 1))))
            Text("\(ByteFormat.string(received)) / \(ByteFormat.string(total))")
                .font(.footnote.monospacedDigit())
                .foregroundStyle(.secondary)
        }
    }
}

/// 首页的「AI 选词路线」引导卡片：首次打开即展示本地模型与 Apple 端侧模型的准确度、下载体积、内存与速度差异，
/// 支持一键切换并跳转到「AI 选词」页下载模型（见整体优化建议 4.7）。
private struct AIRouteSection: View {
    var onOpenAITab: (() -> Void)?

    @EnvironmentObject private var settings: SettingsStore
    @EnvironmentObject private var downloads: ModelDownloadManager
    @EnvironmentObject private var apple: AppleModelMonitor

    private var hasDownloadedLocalModel: Bool {
        downloads.catalog.contains { downloads.downloadedIDs.contains($0.id) }
    }

    private var selectedLocalReady: Bool {
        guard let id = settings.settings.localModelID else { return false }
        return downloads.downloadedIDs.contains(id)
    }

    private var selectedLocalHasUpdate: Bool {
        guard let id = settings.settings.localModelID else { return false }
        return downloads.updatableIDs.contains(id)
    }

    /// 选了 Apple 端侧模型、它却用不上时的提醒，见 `AppleModelStatus.routeNotice`
    private var appleNotice: (title: String, detail: String)? {
        guard settings.settings.aiMode == .apple else { return nil }
        // 和键盘的回退规则一致：选过本地模型就只用那一个，没选过才用任意一个下载好的
        let hasFallback = settings.settings.localModelID == nil ? hasDownloadedLocalModel : selectedLocalReady
        return apple.status.routeNotice(hasLocalModel: hasFallback)
    }

    private var currentRouteLabel: String {
        switch settings.settings.aiMode {
        case .local:
            guard selectedLocalReady else { return "本地模型（待下载）" }
            return selectedLocalHasUpdate ? "本地模型（已就绪，有新版）" : "本地模型（已就绪）"
        case .apple:
            if let appleNotice { return appleNotice.title }
            return apple.status.isAvailable ? "Apple 端侧模型（可用）" : "Apple 端侧模型"
        case .off:
            return "已关闭（仅词库与规则）"
        }
    }

    private var openAITabTitle: String {
        if settings.settings.aiMode == .local {
            if !selectedLocalReady { return "前往「AI 选词」下载本地模型" }
            if selectedLocalHasUpdate { return "前往「AI 选词」更新本地模型" }
        }
        return "前往「AI 选词」查看详情或关闭"
    }

    var body: some View {
        Section {
            HStack(spacing: 10) {
                Image(systemName: appleNotice == nil ? "sparkles" : "exclamationmark.triangle.fill")
                    .foregroundStyle(appleNotice == nil ? Color.accentColor : apple.status.tint)
                VStack(alignment: .leading, spacing: 2) {
                    Text("当前：\(currentRouteLabel)")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(appleNotice == nil ? Color.primary : apple.status.tint)
                    Text(appleNotice?.detail ?? "选词更准优先选本地模型，想省内存免下载可选 Apple 模型。")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            }
            .accessibilityElement(children: .combine)
            .accessibilityIdentifier("homeAIRouteStatus")

            routeOption(
                title: "本地模型（推荐 · 选词最准）",
                detail: "需下载约 330 MB，键盘运行约占 47 MB 内存；同机实测选词明显更准，多数在 1 秒内出结果。",
                selected: settings.settings.aiMode == .local,
                accessibilityID: "homeSelectLocalAI"
            ) {
                settings.update {
                    $0.aiMode = .local
                    if $0.localModelID == nil,
                       let ready = downloads.catalog.first(where: { downloads.downloadedIDs.contains($0.id) }) {
                        $0.localModelID = ready.id
                    }
                }
                if !hasDownloadedLocalModel || !selectedLocalReady {
                    onOpenAITab?()
                }
            }

            routeOption(
                title: "Apple 端侧模型（免下载 · 省内存）",
                detail: "系统自带，不下载、几乎不占键盘内存；实测准确度低于本地模型，每次约 0.45 秒（需支持 Apple 智能）。",
                selected: settings.settings.aiMode == .apple,
                accessibilityID: "homeSelectAppleAI"
            ) {
                settings.update { $0.aiMode = .apple }
            }

            if let onOpenAITab {
                Button {
                    onOpenAITab()
                } label: {
                    Label(openAITabTitle, systemImage: "arrow.right.circle")
                }
                .accessibilityIdentifier("homeOpenAITabButton")
            }
        } header: {
            Text("AI 选词路线")
        } footer: {
            Text("两种方式都在本机离线运行，随时可在底部「AI 选词」页切换或关闭。")
        }
    }

    private func routeOption(
        title: String,
        detail: String,
        selected: Bool,
        accessibilityID: String,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(selected ? Color.accentColor : Color.secondary)
                    .font(.title3)
                VStack(alignment: .leading, spacing: 3) {
                    Text(title)
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(.primary)
                    Text(detail)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier(accessibilityID)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}
