import SwiftUI

struct SwipeSettings: View {
    @EnvironmentObject private var store: SettingsStore
    @State private var letter = "a"
    var body: some View {
        Form {
            Picker("字母", selection: $letter) {
                ForEach(Array("abcdefghijklmnopqrstuvwxyz"), id: \.self) { Text(String($0)).tag(String($0)) }
            }
            direction("上滑", \.up)
            direction("下滑", \.down)
            Button("恢复此键默认值") { store.update { $0.letterSwipeMap[letter] = nil } }
        }
        .navigationTitle("字母上下滑映射")
    }

    private func direction(_ title: String, _ path: WritableKeyPath<IMESettings.LetterSwipe, IMESettings.LetterSwipeAction?>) -> some View {
        let action = store.settings.letterSwipeMap[letter]?[keyPath: path]
        let set: (IMESettings.LetterSwipeAction?) -> Void = { value in
            store.update {
                var mapping = $0.letterSwipeMap[letter] ?? .init()
                mapping[keyPath: path] = value
                $0.letterSwipeMap[letter] = mapping == .init() ? nil : mapping
            }
        }
        return Section(title) {
            Menu {
                Button("默认") { set(nil) }
                ForEach(IMESettings.SwipeAction.allCases, id: \.self) { item in
                    Button(item.title) { set(.action(item)) }
                }
            } label: { LabeledContent("动作", value: action?.title ?? "默认") }
            TextField("或输入自定义字符", text: Binding(get: {
                if case .character(let value) = action { return value }
                return ""
            }, set: { value in set(value.isEmpty ? nil : .character(String(value.prefix(1)))) }))
            .textInputAutocapitalization(.never).autocorrectionDisabled()
        }
    }
}

struct FanSettings: View {
    @EnvironmentObject private var settings: SettingsStore
    var body: some View {
        Form {
            Toggle("启用空格扇形菜单", isOn: settings.binding(\.spaceArcFanEnabled))
            Stepper("底色不透明度 \(settings.settings.spaceArcFanBackgroundPercent)%",
                    value: settings.binding(\.spaceArcFanBackgroundPercent), in: 0...100, step: 5)
            ForEach(0..<10, id: \.self) { i in
                Picker("\(i < 5 ? "内圈" : "外圈") \(i % 5 + 1)", selection: settings.binding(\.spaceArcFanActions[i])) {
                    ForEach(IMESettings.SwipeAction.fanOptions, id: \.self) { Text($0.title).tag($0) }
                }
            }
            Button("恢复默认动作") { settings.update { $0.spaceArcFanActions = IMESettings.SwipeAction.defaultFanActions } }
        }
        .navigationTitle("空格扇形菜单")
    }
}

struct WebDAVSettings: View {
    @State private var config = SyncConfig.load()
    @State private var message = ""
    var body: some View {
        Form {
            Section("服务器") {
                TextField("HTTPS 地址", text: $config.url).keyboardType(.URL)
                TextField("用户名", text: $config.username)
                SecureField("WebDAV 密码", text: $config.password)
                SecureField("同步加密口令（各设备一致）", text: $config.encryptionPassphrase)
            }.autocorrectionDisabled().textInputAutocapitalization(.never)
            Section("键盘同步") {
                Toggle("自动同步", isOn: $config.autoSync)
                Toggle("设置（含 API Key）", isOn: $config.syncSettings)
                Toggle("常用语", isOn: $config.syncPhrases)
                Toggle("剪贴板", isOn: $config.syncClipboard)
                Toggle("用户词条", isOn: $config.syncUserWords)
            }
            Button("保存配置") {
                guard AppGroup.hasSharedContainer, let url = SyncConfig.sharedURL else { message = "请先配置共享 App Group"; return }
                guard config.isValid && config.hasAnyCategorySelected else { message = "请检查地址、用户名、加密口令及同步项目"; return }
                do {
                    try config.save(to: url)
                    message = "已保存，在键盘中执行同步"
                } catch { message = error.localizedDescription }
            }
            Text(message.isEmpty ? config.lastResult : message)
        }.navigationTitle("WebDAV 同步配置")
    }
}

struct PersonalWordsView: View {
    @State private var words: [String] = []
    @State private var error = ""
    @State private var confirming = false
    @Environment(\.scenePhase) private var scenePhase
    @State private var count = 0
    private var url: URL? { UserDictionary.sharedURL }
    var body: some View {
        List {
            if !AppGroup.hasSharedContainer { Text("请为主 App 与键盘分配相同的 App Group。") }
            if !error.isEmpty { Text(error).foregroundStyle(.red) }
            if AppGroup.hasSharedContainer, let url {
                Section("共享词库") {
                    Text(url.path).font(.caption.monospaced()).textSelection(.enabled)
                    Text("共 \(count) 条 · 自造词 \(words.count) 条")
                    Button("刷新词库") { edit() }
                }
            }
            Section("个人自造词") {
                if words.isEmpty { Text("暂无共享词条，请开启完全访问并使用一次键盘。") }
                ForEach(words, id: \.self) { key in
                    Text(key.replacingOccurrences(of: "\t", with: " · "))
                        .swipeActions { Button("删除", role: .destructive) { edit(removing: key) } }
                }
            }
            Section {
                Button("清空学习记忆", role: .destructive) { confirming = true }
                    .disabled(!AppGroup.hasSharedContainer)
            } footer: { Text("仅修改本机共享词库。文件夹双向合并可能恢复其他设备保留的词条。") }
        }
        .navigationTitle("个人自造词")
        .onAppear { edit() }
        .onChange(of: scenePhase) { _, phase in if phase == .active { edit() } }
        .confirmationDialog("清除全部词频、自造词和上下文记忆？", isPresented: $confirming) {
            Button("确认清空", role: .destructive) { edit(clear: true) }
        }
    }

    private func edit(removing key: String? = nil, clear: Bool = false) {
        guard AppGroup.hasSharedContainer, let url else { return }
        do {
            let original = try UserDictionary.readIfPresent(url)
            var dict = try original.map { try JSONDecoder().decode(UserDictionary.self, from: $0) } ?? UserDictionary()
            if clear { dict = UserDictionary() }
            if let key { dict.forgetManual(key) }
            if clear || key != nil {
                let data = try JSONEncoder().encode(dict)
                guard try UserDictionary.readIfPresent(url) == original else { throw CocoaError(.fileWriteFileExists) }
                try data.write(to: url, options: .atomic)
            }
            count = dict.records.count
            words = dict.records.compactMap { $0.value.manual == true ? $0.key : nil }.sorted()
            error = ""
        } catch { self.error = error.localizedDescription }
    }
}
