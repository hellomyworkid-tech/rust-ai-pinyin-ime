# Rust AI 拼音输入法（AI 拼音）

[English](#english) · 简体中文

一个基于共享 Rust 核心、面向 **iOS**、**macOS** 与 **Windows** 的跨端智能拼音输入法：约 190 万词级零拷贝整句解码、中英文免切换混输、音节级原位改错、端侧大模型上下文选词，以及 iOS 键盘内双引擎离线语音输入与口语整理。

## ✨ 核心特性

- **高速共享 Rust 核心与大词库**：基于词图（Lattice）+ Beam Search 整句解码，采用 `AIMELX03` 只读 `mmap` 紧凑二进制格式，融合雾凇拼音全量词表（约 190 万词条）与 Fcitx5 `libime` 百万级统计二元语法；单字按常用字频排序，长句按「整句 → 前缀词 → 单字」逐级切分。
- **中英文免切换混输**：`wozaiyongrustxieapi` → `我在用 Rust 写 API`，并自动规范英文大小写（GitHub、NVIDIA、API…）。
- **全拼与双拼**：26 键上可在全拼和小鹤双拼之间切换（iOS 与 macOS）。双拼按键先换成全拼音节再解码，整句、AI 选词、模糊音和个人词库都与全拼共用，换了方案学过的词照样认得；每种方案是一张键位表，便于继续添加。
- **音节级原位编辑与模糊音纠错**：支持平翘舌、前后鼻音、n/l、f/h 与常见拼写手误纠错（精确拼写始终优先）；桌面端支持 `←/→` 逐音节/逐字母定位改错，触屏端支持点选音节就地改写与空格键触控板移光标。
- **端侧大模型上下文选词**：先即时返回规则首选，再异步以精确全词表对数似然（`llama.cpp` 进程内打分，支持 KV 缓存复用与实时取消）或 Apple 端侧 `FoundationModels` 做语境同音消歧，并与个人词频记忆自然融合。
- **iOS 双引擎离线语音与口语整理**：键盘内免跳转直接说话，自由选择 **Apple 系统离线语音**（免下载、边说边出字）或 **本地 SenseVoice-Small 模型**（按需下载约 182 MB，普通话口语与中英混说更准）；结合个人词库做同音专名纠错，并通过「Apple 端侧模型 → 本地 Qwen2.5 LoRA → 离线口语规则」三层回退链自动清理口头禅、结巴重复与中途改口，说话时就在后台逐句整理，3 分钟的长口述说完也不用久等。

## 📱 各平台概览

| 平台 | 形态与系统要求 | AI 选词与默认模式 | 特色能力 | 详细文档 |
| --- | --- | --- | --- | --- |
| **iOS** | App + 键盘扩展（iOS 26.0+，iPhone） | 默认 Apple 端侧模型；可选本地 GGUF（推荐 Qwen2.5-0.5B）或关闭 | 双引擎离线语音（Apple / SenseVoice）、全机型离线语音整理、快捷面板就地切换、iPhone Duo 展开态分离键盘 | [platforms/ios/README.md](platforms/ios/README.md) |
| **macOS** | 原生 `InputMethodKit` 输入法（macOS 14+，Apple Silicon） | 默认仅规则；可选本地 GGUF、Apple 端侧模型或 Ollama / OpenAI 兼容接口 | 原生候选窗、单/双引号智能标点、Shift 轻点切中英、原生偏好设置与离线资产下载器 | [platforms/macos/](platforms/macos/) |
| **Windows** | TSF 系统输入法 + 全局键盘钩子（Windows 10/11） | 默认关闭；可选本地 `llama.cpp` / Ollama / OpenAI 兼容接口 | Win11 风格横排候选条、可拖动悬浮状态栏、免管理员钩子模式 | 见下文 Windows 说明 |

## 🔒 各平台隐私边界

各平台的联网与隐私策略分开说明，避免混淆：

- **iOS（键盘扩展 100% 离线）**：
  - 键盘扩展进程**绝不联网**，无任何统计、广告或崩溃上报 SDK。无论是否开启「允许完全访问」，打字内容、个人词库与语音录音都只在设备本地处理，绝不上传。
  - **无需开启「允许完全访问」即可正常使用**：中英文输入、完整离线词库（只读 `mmap`）、端侧 AI 选词（Apple 端侧模型与已下载的本地 GGUF）及个人词频记忆。
  - **开启「允许完全访问」仅在本地解锁**：键盘内离线语音输入、按键音与触感反馈、从快捷面板跳转回主应用及双向同步开关。
  - 仅主应用发起只读 HTTPS 下载，并在本机校验 SHA-256：完整词库和语言模型在 Wi‑Fi 下自动下载和更新（GitHub Release），本地模型在你点击「下载」或「更新」后下载（默认的从 GitHub Release，其余从 Hugging Face）；访问原站较慢时可把「下载源」改为镜像站。使用蜂窝网络、个人热点或低数据模式时先征得你同意。系统语音模型在你点击「下载」后由 iOS 从 Apple 下载。
- **macOS**：
  - 默认仅规则模式以及本地 GGUF / Apple 端侧模式下全程离线运行；个人词频与配置保存在本机应用支持目录。
  - 若你在偏好设置中**主动配置了远程 Ollama 或云端 OpenAI 兼容 API**，选词所需的上文、拼音与候选文本会发送至你填写的服务地址。
- **Windows**：
  - 个人词频、配置与 API Key 仅保存在本机 `%LOCALAPPDATA%\RustAiPinyinIME`；密码框中自动放行不拦截、不记忆。
  - 大模型选词默认关闭；主动启用云端接口时，候选与上文会发送至你配置的服务商。

## 🗂️ 仓库结构

| 路径 | 说明 |
| --- | --- |
| `crates/ime-lexicon` | 多源词库融合、`AIMELX03` 零拷贝二进制格式（mmap 加载）、音节 / 简拼 / 英文 Trie、`lexicon-builder` 工具 |
| `crates/ime-core` | 拼音切分、双拼键位表、模糊音与手误纠错、词图构建、Beam Search 整句解码、个人词频与语音同音纠错 |
| `crates/ime-session` | 跨端输入状态机（组合串、音节锁定、撤销、翻页、Emoji 候选、中英切换） |
| `crates/ime-ai` | 规则重排、候选池筛选、进程内打分 / 宿主选词调度器、个人记忆先验融合与 OpenAI 兼容客户端 |
| `crates/ime-llm` | 进程内 `llama.cpp` C++ 垫片与 Rust 后端（精确对数似然打分 + 可选 LoRA 文本生成，支持 KV 缓存复用与取消） |
| `crates/ime-ffi` | 面向 iOS / macOS 的 C ABI 静态库与跨语言封装（`ImeFFI.xcframework`） |
| `crates/ime-tsf-win` | Windows TSF COM 组件（`ime_tsf_win.dll`）、全局服务、候选窗、设置窗口与安装程序 |
| `crates/ime-playground` | 命令行调试与体验工具 |
| `platforms/ios` | iOS 宿主 App、键盘扩展、`AIPinyinAux` 按需动态库（含 `SenseVoice.cpp` 与 `llama` 垫片）、单测 / UI 测试 / 真机评测 |
| `platforms/macos` | macOS 原生 `InputMethodKit` 工程、偏好设置窗、单测及安装/DMG 打包脚本 |
| `tools/eval` | 选词准确率、延迟、内存及多版本 A/B 对照评测工具（配合 `data/eval/*.tsv`） |
| `tools/voice_polish` | 中文离线语音整理 LoRA 数据构造、训练、GGUF 导出、护栏评测与发布门槛校验管线 |

## 🛠️ 构建与测试

### 1. Rust 共享核心（macOS / Linux / Windows）

```sh
# macOS / Linux（排除 Windows 专用 TSF 模块）
cargo test --workspace --exclude ime-tsf-win --features ime-llm/llama

# Windows（含 TSF 模块）
cargo test --workspace
```

### 2. iOS 端（macOS + Xcode + XcodeGen）

详见 [platforms/ios/README.md](platforms/ios/README.md)：

```sh
cd platforms/ios
./scripts/build-rust.sh        # 编译 ImeFFI.xcframework 与基础/完整词库
xcodegen generate              # 生成 AIPinyin.xcodeproj
```

### 3. macOS 端（Apple Silicon + Xcode + XcodeGen）

```sh
cd platforms/macos
./scripts/build-rust.sh        # 编译 macOS arm64 Rust 静态库与基础词库
xcodegen generate              # 生成 AIPinyin.xcodeproj
./scripts/install.sh           # 编译并安装到 ~/Library/Input Methods/
```

### 4. Windows 端（安装与源码构建）

- **普通用户**：在 [Releases](../../releases) 下载 `RustAI-Pinyin-IME-vX.Y.Z-windows-x64.zip` 解压，运行 `RustAI拼音输入法_安装程序.exe` 一键安装；可选在状态栏「⚙ 设置 → 输入法模式」注册为 TSF 系统输入法。
- **开发者**（Windows 10/11 + Rust `x86_64-pc-windows-gnu`）：

```powershell
powershell -ExecutionPolicy Bypass -File scripts\sync_open_lexicons.ps1
cargo build --release -p ime-tsf-win
cargo test --workspace
powershell -ExecutionPolicy Bypass -File scripts\package_release.ps1 -Version 0.1.0
```

Windows 常用快捷键：`Shift`（单击）/`Ctrl+Space` 切中英，`空格`/`1`–`5` 选词，`↑`/`↓` 移动高亮，`←`/`→` 按音节移动光标，`-`/`=` 翻页，`Enter` 上屏原字母，`Esc` 取消，`，。？！；：` 整句上屏并附中文标点。

> [!TIP]
> Windows 端若使用 ESET 等安全软件并开启了「保护所有浏览器」，可能会拦截未加盖商业 EV 签名的 TSF DLL 注入浏览器；若仓库路径含中文导致 MinGW 链接报错，可参考 `.cargo/config.toml.example` 设置英文构建目录。

## 📚 开源致谢与第三方数据

- [雾凇拼音 rime-ice](https://github.com/iDvel/rime-ice)（GPL-3.0）：完整词库的中文与英文词表来源；
- [Fcitx5 libime](https://github.com/fcitx/libime)（LGPL-2.1+）：完整词库的百万级统计二元语法与三元语言模型来源；
- [Android PinyinIME](https://android.googlesource.com/platform/packages/inputmethods/PinyinIME)（Apache-2.0）：iOS/macOS 随包内置的基础离线词库（约 6.5 万词）；
- [Unicode CLDR](https://cldr.unicode.org)（Unicode-3.0）：Emoji 候选及中文关键词注释、汉字声调表；
- [llama.cpp](https://github.com/ggml-org/llama.cpp)（MIT）与 [通义千问 Qwen](https://huggingface.co/Qwen)（Apache-2.0）：端侧本地模型推理与轻量级语音整理 LoRA 底座；
- [SenseVoice.cpp](https://github.com/lovemefan/SenseVoice.cpp)（MIT）与 [FunAudioLLM SenseVoiceSmall](https://huggingface.co/FunAudioLLM/SenseVoiceSmall)（FunASR Model License v1.1）：iOS 可选本地离线语音识别引擎与模型；
- [万象拼音 rime-wanxiang](https://github.com/amzxyz/rime-wanxiang)：二元语法种子设计参考。

## 📄 许可证

本项目以 [GNU General Public License v3.0 or later](LICENSE) 发布。iOS 版随包第三方词库、模型与推理引擎的独立许可证见应用「关于 › 协议全文」及 `platforms/ios/App/Licenses`。

---

## English

**Rust AI Pinyin IME (AI 拼音)** is a cross-platform Chinese Pinyin input method powered by a shared Rust core for **iOS**, **macOS**, and **Windows**:

- **Shared Rust Lattice + Beam Search Core**: zero-copy `AIMELX03` memory-mapped lexicon (~1.9M entries from [rime-ice](https://github.com/iDvel/rime-ice) + ~1M statistical bigrams from [Fcitx5 libime](https://github.com/fcitx/libime)), seamless Chinese/English mixed input, fuzzy-pinyin & typo correction, syllable-level in-place editing, and on-device personal frequency memory.
- **Full and Double Pinyin (Shuangpin)**: switch between full pinyin and the Xiaohe (小鹤) double-pinyin layout on iOS and macOS. Double-pinyin keys are converted to full-pinyin syllables before decoding, so sentence decoding, AI reranking, fuzzy pinyin, and the personal dictionary are shared; each layout is a single key table.
- **On-Device AI Context Disambiguation**: instant rule-based candidates refined asynchronously via in-process `llama.cpp` exact log-likelihood scoring (Qwen2.5 / Qwen3 GGUF with KV-cache reuse and cooperative cancellation) or Apple's on-device `FoundationModels`.
- **iOS Keyboard & Dual-Engine Offline Voice** ([platforms/ios/README.md](platforms/ios/README.md)): 100% offline keyboard extension (zero network requests even with Full Access enabled), selectable on-device voice recognition (**Apple offline Speech** or optional local **SenseVoice-Small** GGUF), local voice transcript polishing (Apple / Qwen2.5 LoRA / rule fallback), and adaptive split layout for foldable displays. Core typing, the full lexicon, and on-device AI reranking work without Full Access; Full Access is only used locally for in-keyboard offline voice input, key click sounds/haptics, quick-settings deep links, and bidirectional toggle sync.
- **macOS Native Input Method** ([platforms/macos/](platforms/macos/)): native `InputMethodKit` client for macOS 14+ (Apple Silicon), rule-only by default with optional local GGUF, Apple on-device model, or user-configured Ollama / OpenAI-compatible endpoints.
- **Windows Client** (`crates/ime-tsf-win`): native TSF text service and no-admin global-hook mode with optional local or OpenAI-compatible LLM reranking.

Licensed under GPL-3.0-or-later.
