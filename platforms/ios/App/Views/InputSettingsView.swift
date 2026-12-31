import SwiftUI

/// 输入设置：键盘布局与拼音方案、折叠屏适配、拼音与纠错（模糊音收进二级页）、表情候选及按键反馈。
struct InputSettingsView: View {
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

                Picker("拼音方案", selection: settings.binding(\.pinyinScheme)) {
                    Text("全拼").tag(IMESettings.ShuangpinScheme?.none)
                    ForEach(IMESettings.ShuangpinScheme.allCases, id: \.self) { scheme in
                        Text(scheme.title).tag(IMESettings.ShuangpinScheme?.some(scheme))
                    }
                }
                .disabled(settings.settings.keyboardLayout == .nineKey)
                .accessibilityIdentifier("picker-pinyinScheme")

                if settings.settings.activeShuangpinScheme != nil {
                    Toggle(isOn: settings.binding(\.shuangpinHints)) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("双拼键位提示")
                            Text("在键帽上标出每个键对应的声母和韵母")
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .accessibilityIdentifier("toggle-shuangpinHints")
                }

                Toggle(isOn: settings.binding(\.swipeUpSymbols)) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("上划输入数字和符号")
                        Text("关闭后字母键上不再显示数字和符号")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                .accessibilityIdentifier("toggle-swipeUpSymbols")
            } header: {
                Text("键盘布局")
            } footer: {
                Text("双拼仅用于全键盘。也可随时点击键盘左上角齿轮按钮切换全拼、双拼与九宫格。九宫格模式下切换到英文，或进入网址、邮箱、密码输入框时，会自动切回 26 键英文全键盘。")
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
                Text("折叠屏与大屏")
            } footer: {
                Text("合盖使用外屏时保持常规单块键盘；展开内屏后也可直接在键盘顶部工具栏一键切换分离/合并或左右手镜像。")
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
                Text("韵母字母打反仅用于全拼，纠正邻键与字母顺序的手误；双拼和九宫格使用模糊音。")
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

                Toggle(isOn: settings.binding(\.deleteKeyGestures)) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("删除键手势")
                        Text("左滑逐字删除，滑回恢复；上滑清空，下滑撤销")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                .accessibilityIdentifier("toggle-deleteKeyGestures")

                Toggle("按键音", isOn: settings.binding(\.keyClickSound))
                    .accessibilityIdentifier("toggle-keyClickSound")
                Toggle("触感反馈", isOn: settings.binding(\.haptics))
                    .accessibilityIdentifier("toggle-haptics")
            } header: {
                Text("候选与按键")
            } footer: {
                Text("表情来自 Unicode CLDR，选中只上屏表情，不记进个人词库。第三方键盘的按键音和触感反馈都需要打开「允许完全访问」才生效（设置 › 通用 › 键盘 › 键盘 › AI 拼音）。按键音还要看手机静音开关与系统「声音与触感」设置。改动立即保存，键盘下次出现时生效。")
            }
        }
        .navigationTitle("输入设置")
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
