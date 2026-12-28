import SwiftUI

struct AboutView: View {
    @State private var diagnostics: DiagnosticsSnapshot?

    private var version: String {
        let info = Bundle.main.infoDictionary
        let short = info?["CFBundleShortVersionString"] as? String ?? "?"
        let build = info?["CFBundleVersion"] as? String ?? "?"
        return "\(short)（\(build)）"
    }

    var body: some View {
        Form {
            Section {
                LabeledContent("版本", value: version)
            }

            Section {
                Text("默认在本机选词。仅在启用云端选词并允许完全访问后，键盘会把拼音和前 10 个候选发送到指定的服务商。请查看该服务商的隐私政策。")
                Text("云端语音识别发送录音，云端润色发送转写文字。App 下载及测试连接时会联网；测试仅发送固定文字或静音。")
                if let privacyURL = URL(string: "https://hellomyworkid-tech.github.io/rust-ai-pinyin-ime/privacy.html") {
                    Link("查看完整隐私政策", destination: privacyURL)
                }
                if let supportURL = URL(string: "https://hellomyworkid-tech.github.io/rust-ai-pinyin-ime/support.html") {
                    Link("使用指南与技术支持", destination: supportURL)
                }
            } header: {
                Text("隐私")
            }

            Section {
                if let snap = diagnostics {
                    LabeledContent("当前词库", value: snap.lexiconKind)
                    LabeledContent("选词路线", value: snap.aiRoute)
                    if let p50 = snap.decodeP50Ms, let p95 = snap.decodeP95Ms {
                        LabeledContent(
                            "按键首帧解码",
                            value: String(format: "P50 %.1f ms · P95 %.1f ms（%d 次）", p50, p95, snap.totalKeystrokes)
                        )
                    }
                    if let p50 = snap.aiWaitP50Ms, let p95 = snap.aiWaitP95Ms {
                        LabeledContent(
                            "AI 异步重排",
                            value: String(format: "P50 %.0f ms · P95 %.0f ms（%d 次）", p50, p95, snap.totalAIWaits)
                        )
                    }
                    if let pct = snap.spaceHitRatePercent {
                        LabeledContent(
                            "空格命中重排",
                            value: "\(snap.spaceHitRefreshed) / \(snap.spaceCommits)（\(pct)%）"
                        )
                    }
                    Button("清除本地统计", role: .destructive) {
                        DiagnosticsSnapshot.clear()
                        diagnostics = nil
                    }
                } else {
                    Text("使用键盘输入并收起后，这里会显示最近一次会话的匿名耗时与词库 / 模型状态。")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                }
            } header: {
                Text("本地性能诊断")
            } footer: {
                Text("仅在本机记录纯数字耗时与状态（需开启「允许完全访问」供 App 读取），绝不记录任何输入文字、拼音、候选词或上文。")
            }

            Section {
                credit("雾凇拼音 rime-ice", role: "完整词库的词表来源（第一次打开时下载，不在安装包里）", license: "GPL-3.0",
                       url: "https://github.com/iDvel/rime-ice")
                credit("Fcitx5 libime 中文语言模型", role: "完整词库的统计二元语法来源（随完整词库下载，不在安装包里）", license: "LGPL-2.1+",
                       url: "https://github.com/fcitx/libime")
                credit("Android 拼音输入法词库", role: "基础词库（完整词库下完之前用）", license: "Apache-2.0",
                       url: "https://android.googlesource.com/platform/packages/inputmethods/PinyinIME")
                credit("Unicode CLDR", role: "候选里的表情和它们的中文名", license: "Unicode-3.0",
                       url: "https://cldr.unicode.org")
                credit("llama.cpp", role: "本地模型的推理引擎", license: "MIT",
                       url: "https://github.com/ggml-org/llama.cpp")
                credit("通义千问 Qwen", role: "本地模型（Qwen2.5、Qwen3）", license: "Apache-2.0",
                       url: "https://huggingface.co/Qwen")
                credit("SenseVoice.cpp", role: "本地离线语音模型的推理引擎", license: "MIT",
                       url: "https://github.com/lovemefan/SenseVoice.cpp")
                credit("FunAudioLLM SenseVoiceSmall", role: "本地离线语音识别模型（按需下载）", license: "FunASR Model License v1.1",
                       url: "https://huggingface.co/FunAudioLLM/SenseVoiceSmall")
            } header: {
                Text("开源致谢")
            }

            Section("协议全文") {
                ForEach(LicenseText.bundled) { license in
                    NavigationLink(license.title) {
                        LicenseTextView(license: license)
                    }
                }
            }
        }
        .navigationTitle("关于")
        .onAppear {
            diagnostics = DiagnosticsSnapshot.load()
        }
    }

    private func credit(_ name: String, role: String, license: String, url: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(name).font(.headline)
                Spacer()
                Text(license)
                    .font(.footnote.monospaced())
                    .foregroundStyle(.secondary)
            }
            Text(role).font(.subheadline)
            if let link = URL(string: url) {
                Link(url.replacingOccurrences(of: "https://", with: ""), destination: link)
                    .font(.footnote)
            }
        }
        .padding(.vertical, 2)
    }
}

/// 打进安装包的第三方内容的协议全文（App/Licenses 下的文本文件）
struct LicenseText: Identifiable {
    let title: String
    let resource: String
    var id: String { resource }

    static let bundled = [
        LicenseText(title: "Android 拼音输入法词库（Apache-2.0）", resource: "AOSP-PinyinIME-NOTICE"),
        LicenseText(title: "Unicode CLDR（Unicode License v3）", resource: "Unicode-CLDR-LICENSE"),
        LicenseText(title: "llama.cpp（MIT）", resource: "llama.cpp-LICENSE"),
        LicenseText(title: "Qwen2.5 语音整理适配器（Apache-2.0）", resource: "Qwen2.5-LICENSE"),
        LicenseText(title: "SenseVoice 离线语音（MIT / FunASR v1.1）", resource: "SenseVoice-LICENSE"),
    ]

    var text: String {
        guard let url = Bundle.main.url(forResource: resource, withExtension: "txt"),
              let text = try? String(contentsOf: url, encoding: .utf8) else { return "（没有找到协议文本）" }
        return text
    }
}

private struct LicenseTextView: View {
    let license: LicenseText

    var body: some View {
        ScrollView {
            Text(license.text)
                .font(.footnote.monospaced())
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding()
        }
        .navigationTitle(license.title)
        .navigationBarTitleDisplayMode(.inline)
    }
}
