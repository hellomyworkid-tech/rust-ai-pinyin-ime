import SwiftUI
import UIKit
import UniformTypeIdentifiers

struct InputSettingsView: View {
    var body: some View {
        List {
            Section("输入体验") {
                NavigationLink { KeyboardInputSettings() } label: { Label("键盘与输入", systemImage: "keyboard") }
                NavigationLink { AppearanceSettings() } label: { Label("外观与反馈", systemImage: "paintpalette") }
            }
            Section("数据管理") {
                NavigationLink { DictionarySettings() } label: { Label("词库与常用语", systemImage: "book.closed") }
                NavigationLink { BackupSettings() } label: { Label("同步与备份", systemImage: "icloud") }
                NavigationLink { FileManagerView() } label: { Label("文件管理与 Wi-Fi 传输", systemImage: "folder") }
            }
        }
        .navigationTitle("设置")
    }
}

private struct KeyboardInputSettings: View {
    @EnvironmentObject private var settings: SettingsStore
    var body: some View {
        Form {
            Section {
                Picker("中文键盘布局", selection: settings.binding(\.keyboardLayout)) {
                    Text("全键盘（26 键）").tag(IMESettings.KeyboardLayoutMode.qwerty)
                    Text("九宫格（T9 拼音）").tag(IMESettings.KeyboardLayoutMode.nineKey)
                }
                .pickerStyle(.segmented)
                .accessibilityIdentifier("picker-keyboardLayout")
            } header: {
                Text("键盘布局")
            } footer: {
                Text("也可随时点击键盘左上角齿轮按钮切换全键盘与九宫格。九宫格模式下切换到英文，或进入网址、邮箱、密码输入框时，会自动切回 26 键英文全键盘。")
            }

            Section {
                if settings.settings.keyboardLayout == .qwerty {
                    Toggle(isOn: settings.binding(\.splitUnfoldedKeyboard)) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("展开屏幕使用分离键盘")
                            Text("iPhone Duo 展开内屏时按键自动分列两侧，配双空格方便双手拇指打字")
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .accessibilityIdentifier("toggle-splitUnfoldedKeyboard")
                    Toggle(isOn: settings.binding(\.splitLandscapeKeyboard)) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("横屏使用分离键盘")
                            Text("直板机横屏时按键分列左右两侧，底排配双空格；也可在横屏工具栏一键切换")
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .accessibilityIdentifier("toggle-splitLandscapeKeyboard")
                } else {
                    Toggle(isOn: settings.binding(\.nineKeyRightHanded)) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("展开屏幕九宫格居右（右手）")
                            Text("关闭后切换为左手居左，另一侧始终铺开多行候选与联想面板")
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .accessibilityIdentifier("toggle-nineKeyRightHanded")
                }
            } header: {
                Text("折叠屏、横屏与大屏")
            } footer: {
                Text("合盖外屏竖屏保持常规单块键盘；展开内屏与横屏都可在键盘顶部工具栏一键切换分离/合并。")
            }

            Section {
                Picker("拼音输入方案", selection: settings.binding(\.shuangpin)) {
                    ForEach(IMESettings.ShuangpinScheme.pickerOrder, id: \.self) { scheme in
                        Text(scheme.title).tag(scheme)
                    }
                }
                .pickerStyle(.navigationLink)
                .accessibilityIdentifier("picker-shuangpin")
                .onChange(of: settings.settings.shuangpin) { _, newValue in
                    // 记住选过的双拼，键盘快捷设置磁贴据此在 全拼 ↔ 上次方案 之间切换
                    guard newValue != .none else { return }
                    settings.update { $0.lastShuangpin = newValue }
                }
            } header: {
                Text("输入方案")
            } footer: {
                Text("也可随时在键盘快捷设置里轮换输入方案。双拼仅支持 26 键全键盘；各方案键位见说明页，默认推荐小鹤（zh=v、ch=i、sh=u）。")
            }

            Section {
                NavigationLink {
                    FuzzyPinyinView()
                } label: {
                    HStack {
                        Text("模糊音")
                        Spacer()
                        Text(fuzzySummary)
                            .foregroundStyle(.secondary)
                    }
                }
                .accessibilityIdentifier("nav-fuzzyPinyin")

                Toggle(isOn: settings.binding(\.fuzzy.typoCorrection)) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("韵母字母打反")
                        Text("打 xign 也当作 xing")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                .accessibilityIdentifier("toggle-韵母字母打反")
            } header: {
                Text("拼音与纠错")
            } footer: {
                Text("韵母字母打反仅用于 26 键全键盘的邻键与字母顺序手误纠正；九宫格模式使用模糊音与音节筛选栏。")
            }

            Section {
                Toggle(isOn: settings.binding(\.emojiCandidates)) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("候选里显示表情")
                        Text("打 mao，「猫」后面跟着 🐈 🐱")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                .accessibilityIdentifier("toggle-emojiCandidates")

                Toggle(isOn: settings.binding(\.portraitIdleNextWordBar)) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("空闲态显示下一词联想")
                        Text("未打字时在键盘顶栏显示下一词预测，方便直接点选")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                .accessibilityIdentifier("toggle-portraitIdleNextWordBar")

                Toggle("成对标点", isOn: settings.binding(\.pairedSymbols))
            } header: { Text("候选与标点") }
            Section("手势") {
                NavigationLink("字母上下滑映射") { SwipeSettings() }
                NavigationLink("空格扇形菜单") { FanSettings() }
            }
        }
        .navigationTitle("键盘与输入")
    }

    private var fuzzySummary: String {
        let count = settings.settings.fuzzy.enabledPhoneticCount
        return count > 0 ? "已开启 \(count) 项" : "关闭"
    }
}

/// 模糊音二级设置页：平翘舌、前后鼻音与方言声母共 8 组开关。
struct FuzzyPinyinView: View {
    @EnvironmentObject private var settings: SettingsStore

    var body: some View {
        Form {
            Section {
                fuzzyToggle("z / zh", example: "打 zi 也能出「知」（zhi）", \.fuzzy.zZh)
                fuzzyToggle("c / ch", example: "打 ci 也能出「吃」（chi）", \.fuzzy.cCh)
                fuzzyToggle("s / sh", example: "打 si 也能出「是」（shi）", \.fuzzy.sSh)
            } header: {
                Text("平舌 / 翘舌")
            } footer: {
                Text("打开后，两边的读音互相算数，反过来也一样。")
            }

            Section("前后鼻音") {
                fuzzyToggle("in / ing", example: "打 xin 也能出「星」（xing）", \.fuzzy.inIng)
                fuzzyToggle("en / eng", example: "打 fen 也能出「风」（feng）", \.fuzzy.enEng)
                fuzzyToggle("an / ang", example: "打 fan 也能出「房」（fang）", \.fuzzy.anAng)
            }

            Section("方言") {
                fuzzyToggle("n / l", example: "打 lan 也能出「难」（nan）", \.fuzzy.nL)
                fuzzyToggle("f / h", example: "打 hu 也能出「福」（fu）", \.fuzzy.fH)
            }
        }
        .navigationTitle("模糊音")
        .navigationBarTitleDisplayMode(.inline)
    }

    private func fuzzyToggle(_ title: String, example: String, _ keyPath: WritableKeyPath<IMESettings, Bool>) -> some View {
        Toggle(isOn: settings.binding(keyPath)) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                Text(example)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
        }
        .accessibilityIdentifier("toggle-\(title)")
    }
}

private struct ICloudSyncSection: View {
    @ObservedObject var sync: ICloudSyncManager

    var body: some View {
        Section {
            Toggle("iCloud 自动同步", isOn: Binding(get: { sync.iCloudSyncEnabled }, set: sync.setEnabled))
                .disabled(!sync.available && !sync.iCloudSyncEnabled)
            Text(sync.available ? "当前签名支持 iCloud" : "当前签名未包含 iCloud 权限，需使用支持 iCloud 的证书签名")
                .font(.footnote)
            LabeledContent("上次同步", value: sync.lastSync?.formatted(date: .abbreviated, time: .standard) ?? "尚未同步")
            Button("立即上传到 iCloud") { sync.upload() }.disabled(!sync.available)
            Button("从 iCloud 拉取") { sync.download() }.disabled(!sync.available)
            if !sync.message.isEmpty { Text(sync.message).font(.footnote) }
        } header: {
            Text("iCloud 同步")
        } footer: {
            Text("自动同步所有输入法设置及云端 API Key（含语音密钥）。密钥随设置保存到 iCloud，不使用钥匙串。首次开启优先拉取已有设置；手动上传或拉取将覆盖对应端设置。键盘修改在主 App 再次打开时同步。")
        }
    }
}

private struct FolderSyncSection: View {
    @ObservedObject var sync: FolderSyncManager
    let choose: () -> Void

    var body: some View {
        Section {
            LabeledContent("文件夹", value: sync.name ?? "未绑定")
            if sync.running { ProgressView("正在合并设置、词库和常用语…") }
            if !AppGroup.hasSharedContainer {
                Text("未共享 App Group，键盘私有词库无法同步。")
                    .font(.footnote).foregroundStyle(.orange)
            }
            LabeledContent("上次同步", value: sync.lastSync?.formatted(date: .abbreviated, time: .standard) ?? "尚未同步")
            Button(sync.name == nil ? "选择同步文件夹" : "更换文件夹") {
                choose()
            }
            if sync.name != nil {
                Button("取消绑定", role: .destructive) { sync.unbind() }
                Button("立即双向同步") { sync.sync() }
            }
            if !sync.message.isEmpty { Text(sync.message).font(.footnote) }
        } header: {
            Text("iCloud 云盘文件夹同步（免证书权限）")
        } footer: {
            Text("请选择仅自己可访问的专用文件夹。绑定后立即双向同步，设置（含明文 API Key）以较新者为准；词库和常用语合并去重，删除可能被另一端恢复。系统导入的常用语不上传。键盘需共享 App Group 并允许完全访问。")
        }
        .disabled(sync.running)
    }
}

private struct AppearanceSettings: View {
    @EnvironmentObject private var settings: SettingsStore
    var body: some View {
        Form {
            Section("候选与编码") {
                Picker("候选样式", selection: settings.binding(\.candidateStyle)) {
                    ForEach(IMESettings.CandidateStyle.allCases, id: \.self) { Text($0.title).tag($0) }
                }
                size("候选字号", \.candidateFontSize, IMESettings.candidateFontSizeRange)
                size("编码字号", \.syllableFontSize, IMESettings.syllableFontSizeRange)
                Picker("双拼编码", selection: settings.binding(\.syllableDisplay)) {
                    ForEach(IMESettings.SyllableDisplay.pickerOrder, id: \.self) { Text($0.title).tag($0) }
                }
                Toggle("常显短词备选", isOn: settings.binding(\.inlineAlternatives))
                Toggle("显示候选概率", isOn: settings.binding(\.showCandidateProbability))
                Toggle("显示键盘内存占用", isOn: settings.binding(\.showsMemoryUsage))
                DisclosureGroup("星语备选数量（含首选）") {
                    size("单字", \.novaInlineSingleTotal)
                    size("双字", \.novaInlineDoubleTotal)
                    size("三字", \.novaInlineTripleTotal)
                    size("四字", \.novaInlineQuadTotal)
                }
            }
            Section {
                Toggle("按键气泡", isOn: settings.binding(\.keyPreview))
                Toggle("按键音", isOn: settings.binding(\.keyClickSound))
                    .accessibilityIdentifier("toggle-keyClickSound")
                Toggle("触感反馈", isOn: settings.binding(\.haptics))
                    .accessibilityIdentifier("toggle-haptics")
                if settings.settings.haptics {
                    Picker("震动强度", selection: settings.binding(\.hapticStyle)) {
                        Text("系统键盘").tag(IMESettings.HapticStyle.system)
                        Text("轻").tag(IMESettings.HapticStyle.light)
                        Text("中").tag(IMESettings.HapticStyle.medium)
                        Text("强").tag(IMESettings.HapticStyle.heavy)
                    }
                }
            } header: {
                Text("候选与按键")
            } footer: {
                Text("第三方键盘的按键音和触感反馈都需要打开「允许完全访问」才生效（设置 › 通用 › 键盘 › 键盘 › AI 拼音）。按键音还要看手机静音开关与系统「声音与触感」设置。")
            }

            Section {
                Toggle("显示快捷设置键", isOn: settings.binding(\.toolbarQuickSettings))
                    .accessibilityIdentifier("toggle-toolbarQuickSettings")
                Toggle("显示语音输入键", isOn: settings.binding(\.voiceInput))
                    .accessibilityIdentifier("toggle-voiceInput")
                Toggle("显示剪贴板键", isOn: settings.binding(\.toolbarClipboard))
                    .accessibilityIdentifier("toggle-toolbarClipboard")
                Toggle("显示常用语键", isOn: settings.binding(\.toolbarPhrase))
                    .accessibilityIdentifier("toggle-toolbarPhrase")
            } header: {
                Text("工具栏按钮")
            } footer: {
                Text("关掉快捷设置键后键盘里就没有入口了，只能回到这里重新打开。")
            }
        }
        .navigationTitle("外观与反馈")
    }
    private func size(_ title: String, _ key: WritableKeyPath<IMESettings, Int>,
                      _ range: ClosedRange<Int> = IMESettings.novaInlineTotalRange) -> some View {
        Stepper("\(title)：\(settings.settings[keyPath: key])", value: settings.binding(key), in: range)
    }
}

private struct DictionarySettings: View {
    @State private var phraseCount = 0
    var body: some View {
        Form {
            Section {
                NavigationLink {
                    PhraseListView()
                } label: {
                    HStack {
                        Text("常用语")
                        Spacer()
                        Text(phraseCount == 0 ? "未设置" : "\(phraseCount) 条")
                            .foregroundStyle(.secondary)
                    }
                }
                .accessibilityIdentifier("nav-phrases")
            } header: {
                Text("内容与词库")
            } footer: {
                Text("常用语在键盘面板里点选上屏。设了「隐私别名」的条目在键盘里只显示别名、不显示正文，旁边有人也读不出内容。")
            }

            NavigationLink("个人自造词与学习记忆") { PersonalWordsView() }
        }
        .navigationTitle("词库与常用语")
        .onAppear { phraseCount = PhraseStore.load().count }
    }
}

private struct BackupSettings: View {
    @EnvironmentObject private var settings: SettingsStore
    @StateObject private var picker = FolderPickerPresenter()
    var body: some View {
        Form {
            FolderSyncSection(sync: settings.folderSync) { picker.present(sync: settings.folderSync) }
            ICloudSyncSection(sync: settings.iCloud)
            NavigationLink("WebDAV 同步配置") { WebDAVSettings() }
        }
        .navigationTitle("同步与备份")
        .background(PickerAnchor(presenter: picker))
    }
}

// 使用当前页面的窗口，不从可能包含多个场景的 connectedScenes 猜测宿主。
private struct PickerAnchor: UIViewRepresentable {
    let presenter: FolderPickerPresenter
    func makeUIView(context: Context) -> UIView {
        let view = UIView()
        presenter.anchor = view
        return view
    }
    func updateUIView(_ view: UIView, context: Context) { presenter.anchor = view }
}

@MainActor
private final class FolderPickerPresenter: NSObject, ObservableObject, UIDocumentPickerDelegate {
    weak var anchor: UIView?
    private weak var sync: FolderSyncManager?
    func present(sync: FolderSyncManager) {
        guard var host = anchor?.window?.rootViewController else { sync.pickerFailed(); return }
        while let top = host.presentedViewController { host = top }
        guard !host.isBeingDismissed, !(host is UIDocumentPickerViewController) else { return }
        self.sync = sync
        let picker = UIDocumentPickerViewController(forOpeningContentTypes: [.folder], asCopy: false)
        picker.delegate = self
        picker.allowsMultipleSelection = false
        host.present(picker, animated: true)
    }
    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
        guard let url = urls.first else { sync?.pickerFailed(); return }
        sync?.bind(url)
    }
    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) { sync = nil }
}
