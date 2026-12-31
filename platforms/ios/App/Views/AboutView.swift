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
                if let repoURL = URL(string: "https://github.com/hellomyworkid-tech/rust-ai-pinyin-ime") {
                    Link(destination: repoURL) {
                        HStack {
                            VStack(alignment: .leading, spacing: 2) {
                                Text("GitHub 开源仓库")
                                    .foregroundStyle(.primary)
                                Text("github.com/hellomyworkid-tech/rust-ai-pinyin-ime")
                                    .font(.footnote)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Image(systemName: "arrow.up.right.square")
                                .foregroundStyle(.secondary)
                        }
                    }
                    .accessibilityIdentifier("aboutGitHubLink")
                }
            }

            Section {
                Text("你打的字和说的话都只在这台设备上处理。键盘不使用网络，不收集、不上传任何文字或语音内容；就算你打开了「允许完全访问」，也一样。")
                Text("AI 选词、离线语音识别和语音整理使用 Apple 自带的端侧模型，或者你自己下载到手机里的本地模型，全部在设备上离线运行。")
                Text("这个 App 只在下载文件时联网，不会发送你打的任何内容：完整词库和语言模型在连上 Wi‑Fi 时自动从 GitHub 下载和更新；本地选词模型、本地语音模型在你点「下载」或「更新」后从 GitHub 或 Hugging Face 下载。下载源设为镜像站时，改从魔搭社区（modelscope.cn）和 GitHub 加速站（gh-proxy.org、ghproxy.net）下载同样的文件。系统语音模型在你点「下载」后由 iOS 从 Apple 下载。")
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
                    if let used = snap.memoryUsedMB {
                        LabeledContent("键盘内存", value: "已用 \(used) MB" + (snap.memoryAvailableMB.map { " · 剩余 \($0) MB" } ?? ""))
                    }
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
                    if let notRequested = snap.spaceAINotRequested, snap.spaceCommits > 0 {
                        let eligible = max(0, snap.spaceCommits - notRequested)
                        if let pct = snap.spaceHitRatePercent {
                            LabeledContent(
                                "空格上屏已用 AI 结果",
                                value: "\(snap.spaceHitRefreshed) / \(eligible)（\(pct)%）"
                            )
                        }
                        LabeledContent(
                            "空格 AI 明细",
                            value: "未请求 \(notRequested) · 未返回 \(snap.spaceAIPending ?? 0) · 未展示 \(snap.spaceAIHeld ?? 0) · 失败或取消 \(snap.spaceAINotApplied ?? 0)"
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
                Text("仅在本机记录耗时、内存和状态（需开启「允许完全访问」供 App 读取），绝不记录任何输入文字、拼音、候选词或上文。")
            }

            Section {
                credit("雾凇拼音 rime-ice", role: "完整词库的词表来源（由 App 下载，不在安装包里）", license: "GPL-3.0",
                       url: "https://github.com/iDvel/rime-ice")
                credit("Fcitx5 libime 中文语言模型", role: "完整词库的统计二元语法与三元语言模型来源（随词库下载，不在安装包里）", license: "LGPL-2.1+",
                       url: "https://github.com/fcitx/libime")
                credit("Android 拼音输入法词库", role: "基础词库（完整词库下完之前用）", license: "Apache-2.0",
                       url: "https://android.googlesource.com/platform/packages/inputmethods/PinyinIME")
                credit("Unicode CLDR", role: "候选里的表情和它们的中文名，语音纠正人名用的声调", license: "Unicode-3.0",
                       url: "https://cldr.unicode.org")
                credit("llama.cpp", role: "本地模型的推理引擎", license: "MIT",
                       url: "https://github.com/ggml-org/llama.cpp")
                credit("通义千问 Qwen", role: "本地模型（Qwen2.5、Qwen3），其中 Qwen2.5 的文件由本项目重新量化并裁小词表", license: "Apache-2.0",
                       url: "https://huggingface.co/Qwen")
                credit("SenseVoice.cpp", role: "本地离线语音模型的推理引擎，内含 Ooura FFT", license: "MIT",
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
        LicenseText(title: "Rust 标准库与依赖库（MIT）", resource: "Rust-LICENSES"),
        LicenseText(title: "Qwen2.5 模型与语音整理适配器（Apache-2.0）", resource: "Qwen2.5-LICENSE"),
        LicenseText(title: "SenseVoice 离线语音与 Ooura FFT（MIT / FunASR v1.1）", resource: "SenseVoice-LICENSE"),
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
