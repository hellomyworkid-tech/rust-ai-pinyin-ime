# AGENTS.md — 架构、引擎与 tree_lm 共享边界

本文档面向在本仓库工作的开发者与 AI 代理，规定**输入法整体架构**、**共享引擎（含 tree_lm / Nova）的实现归属**，以及**各客户端（iOS / Windows / macOS）可以各自实现、禁止越界的部分**。

目标：同一条能力只在一个地方实现，避免各端重复修改、互相覆盖、合流冲突。

---

## 1. 分层与依赖方向

```
                    ┌──────────────────────────────────────────┐
   客户端层          │ platforms/ios (Swift)   platforms/macos  │
   （各自实现）      │ crates/ime-tsf-win (Windows TSF/服务/UI) │
                    └───────────────┬──────────────────────────┘
                                    │ 只能通过 ime-ffi（iOS/macOS）或 ime-session/ime-ai/ime-llm 公开 API（Windows）
                    ┌───────────────▼──────────────────────────┐
   会话 / 编排层      │ ime-session（状态机、配置、视图模型）      │
                    │ ime-ai（AI 编排、Nova 生成、策略）         │
                    └───────┬───────────────────┬──────────────┘
                            │                   │
   核心引擎层          ┌────▼─────┐        ┌────▼─────┐
   （共享）            │ ime-core │        │ ime-llm  │  ← ime-llm 依赖 ime-ai（方向不可反转）
                    │ 解码/词图 │        │ llama /  │
                    │ 拼音/双拼 │        │ tree_lm  │
                    └────┬─────┘        └──────────┘
                         │
                    ┌────▼────────┐
                    │ ime-lexicon │（二进制词库格式与构建）
                    └─────────────┘
```

- **依赖方向**：`ime-lexicon` → `ime-core` → `ime-session` → 客户端；`ime-ai` → `ime-session` / `ime-llm`（`ime-llm` 依赖 `ime-ai` 的 `NovaScorer`/`CandidateScorer` trait 与 `lm_text`，**不能**反向让 `ime-ai` 依赖 `ime-llm` 的 C++/llama 符号）。
- **C ABI**：`ime-ffi` 暴露 `ime_engine_*`，iOS 键盘扩展与 macOS 客户端只通过它访问 Rust；Windows 直接链接 Rust crate（`ime-tsf-win`）。

---

## 2. 共享 crate（必须共享，禁止客户端复制）

| crate | 职责 | 关键符号 |
|---|---|---|
| `crates/ime-lexicon` | 词库二进制格式、构建与校验 | `CompiledLexicon` |
| `crates/ime-core` | 平台无关核心：解码器、词图、拼音/模糊音、双拼、T9、纠错、个人词库、语音、补全 | `ImeCoreEngine`、`decoder::*`、`BilingualLattice`、`FuzzyPinyinConfig`、`ShuangpinScheme`、`UserDict`、`SegmentSpan`、`Candidate` |
| `crates/ime-session` | 输入法状态机、配置结构、候选视图模型、标点/智能标点、Emoji | `KeySession`、`ImePersistentConfig`、`CandidateWindowViewModel`、`LocalModelMode`、`CandidateLayout`/`CandidateMode`/`CandidateAppearance`/`PreeditMode`、`set_nova_generator`、`apply_persistent_config`、`smart_chinese_punctuation`、`win32_vk_to_ascii` |
| `crates/ime-ai` | AI 层：端侧微模型、LLM 编排、策略、进程内打分器/宿主选词器、Nova 整句生成、模型档位管理 | `DualModeAiOrchestrator`、`AiPolicy`、`inprocess::{CandidateScorer, HostChooser, NovaScorer, ...}`、`nova::{NovaGenerator, NovaScheduler, NovaConfig, NovaEngine}`、`managed_llm::{ManagedLocalLlm, NovaModelTier, BuiltinModelTier}`、`OpenAiCompatibleClient` |
| `crates/ime-llm` | 进程内大模型后端：llama.cpp shim 与 tree_lm 前缀树后端 | `LlmScorer`、`NovaLlmScorer`、`NovaTreeScorer`（feature `nova-tree`）、`shim/nova_tree_shim.*`、`shim/vendor/tree_lm.h`、`shim/ime_llm_shim.*` |
| `crates/ime-ffi` | iOS/macOS 用 C ABI | `ime_engine_*`、`ime_engine_load_nova`、`ime_engine_unload_nova`、`ime_engine_reset_nova_tree`、`ime_engine_pick_nova_choice` |
| `crates/ime-playground` | 引擎调试/评测 CLI | — |

**规则**：
- 拼音规则、双拼映射、模糊音、T9、纠错、词图/解码排序、用户词记忆、标点与智能标点、配置字段、候选视图模型、AI 编排与策略、Nova 生成与打分、tree_lm/llama 后端 —— 全部属于共享层。客户端只做展示与交互，**不得**在 Swift/Win32 代码里复制一份核心逻辑或常量表。
- 需要新的核心能力时：先在对应共享 crate 增加公开 API，再由客户端调用。
- **`Candidate.segment_spans` 有两套偏移语义**：词库候选是**输入串字节偏移**；星语/Nova 候选（`build_nova_candidate_spans` 生成）是**候选文本字节偏移**（汉字 3 字节）。`syllable_spans` 始终是输入串字节偏移且与候选字符一一对应。任何把 `segment_spans.start/end` 当输入串偏移用的地方（提交、锁定、按音节定位），必须先经 `ime-session::candidate_input_segment_spans()` 换算，否则双拼下会把尾部字截掉（8 字节输入 / 12 字节候选 → 「移植功能」上屏成「移植功」）。
- **整串 `EnglishRaw` 兜底边与尾部未成型编码**：`crates/ime-core/src/lattice.rs` 4.3 段给「整串未知英文/变量名」补一条覆盖 `[0..n]` 的 `EnglishRaw` 边，防止被硬拆成简拼乱码。但打字时若已有可靠中文/中英混输前缀、仅尾部剩 1~4 字节未成型编码（如 `telegramdeappfwi` 的 `i`），不能让整串兜底边把已识别的前缀推翻成裸字母。守卫 `has_reliable_chinese_prefix_with_short_tail()` 用「可靠边」（中文词、合法全拼音节单字、词典英文词、≥2 字节词库简拼词）从 0 做最小代价 DP，要求存在含中文、尾部残留 1~4 字节纯小写、且单位字节代价 ≤3.4 的前缀路径才抑制整串 `EnglishRaw` 边——真实词库句子 ≈1.5~2.5，而 `asdfghjkl`/`qwertyuiop` 靠简拼硬凑 ≈4.6~5.2，借此区分「前缀已识别 + 尾部未成型」与「纯未知英文串」。回归测试 `test_unformed_tail_keeps_chinese_prefix_instead_of_raw_letters` 与 `test_unknown_english_strings_not_misread_as_chinese_prefix`。

---

## 3. 客户端实现边界（各自实现）

### 3.1 iOS（`platforms/ios`）
- Swift 键盘扩展、按键布局/手势/候选栏/预编辑栏/快捷设置/滑动与扇形菜单/同步页面、主 App 设置页、语音辅助（`Auxiliary/`）。
- 通过 `ime-ffi` 的 C ABI 访问引擎（`Keyboard/Engine/RustEngine.swift`、`EngineFactory.swift`）。
- 资源与沙盒约束：**自签名安装的键盘扩展没有 App Group 共享目录权限**，键盘运行所需的模型（gguf）、charmap、词库、动态框架必须内置在 `AIPinyinKeyboard.appex` 自己的 bundle 中；只有主 App 设置页可以依赖主 App 沙盒。
- **破坏性操作的统一交互约定**（剪贴板 / 常用语 / 词条管理，后续类似操作照此实现）：
  - 左滑**一次**露出按钮，按钮常驻，不再要求二次左滑；
  - 点「删除」后按钮原地变「确认删除」，**再点一次**才真正执行；
  - 点卡片、右滑或别处左滑会收起按钮并作废待确认态；
  - 复用 `Keyboard/UI/SwipeRevealHelper.swift` 与 `RevealAction`，不要各面板各写一套；VoiceOver 自定义动作仍可直接执行（读屏本身已是两步）。
- **短词常显备选**：候选为 1–4 字、且候选数/备选数为 2–3 时，候选栏一屏放得下，直接常显备选并用分隔符 `｜` 隔开；点备选一次上屏（`InputController.pickNovaChoiceAndCommit`）。首选文字用 `keyText`，分隔符号用 `secondaryText`，备选文字用 `keyText` 配浅色卡片底，和电脑端「正文主色、编号/背景灰」一致。快捷设置「短词备选」磁贴（`IMESettings.inlineAlternatives`，默认开）可整体关闭，关闭后回到原候选栏。
- **星语词块宽度**：词块与备选按钮统一走 `NovaChipMetrics.width`，宽度由文字/百分比的实际宽度 + 左右各 5pt 决定，最小宽只用于防空文本塌缩。不要给单字再套一个大的最小宽度，否则单字会比两字词组显出明显更宽的左右留白。
- **星语整句候选的短词备选**：候选样式为「星语整句」时，短词备选也走内联常显，但样式与经典候选栏不同，按 `NovaChipMetrics.showsInlineAlternatives(block:blockCount:settings:)` 判定（整句只有一个词块、1–4 字、该词长合计数量 > 1、**至少 1 个备选**）；显示数量按词长可调（`IMESettings.novaInlineSingleTotal / novaInlineDoubleTotal / novaInlineTripleTotal / novaInlineQuadTotal`，默认首选 + 备选合计 8 / 7 / 5 / 4 个，即 `inlineAlternativeLimit` 备选上限 7 / 6 / 4 / 3；范围 `novaInlineTotalRange = 1...10`，设为 1 表示仅首选、该词长不内联），在快捷设置「内联数量」磁贴进入 `NovaInlineSettingsView` 子页面手动调节。引擎 `CandidateWindowViewModel.nova_inline_alts` 为单块短词额外提供未按页切片的完整内联池（浮层/焦点备选仍按 6 个/页切片），iOS 优先用它按设置数量截断，旧引擎或多词块时回退词块自带的 `alternatives`；点内联备选上屏（`didPickInlineAlternative`）按同一份截断后的列表取 `alt.from`，不能用词块自带的 6 个备选下标。经典候选栏的 `CandidateCell.showsInlineAlternatives` 仍是「候选数/备选数 2–3」口径，不随星语放宽：
  - 首选词块保留语义色（普通蓝底白字），内联时**隐藏百分比**（`shareVisible = false`），宽度只按文字算；
  - 首选与备选之间是 3pt 宽的**灰色竖条**（`novaShareText`，非全角字符）；
  - 备选是**灰底白字圆角块**（`novaAltFill` + `novaChipText`，cornerRadius 6），与首选同高、字号一致；点一下走 `novaPanel(_:didPickInlineAlternative:)` → `pickNovaChoiceAndCommit` 一次上屏；
  - 内联态**首选块仍按音节栅格对齐**（`alignedMode = isSentenceBlocks && !syllableWidths.isEmpty`，与编码行逐列对齐），只把「竖条 + 备选排」排在栅格外、不参与编码行宽度回写；这样三字短词内联时编码与候选不错位（`shareVisible` 仍为 false，仅隐藏百分比）；
  - **不要自动弹备选浮层**：旧实现短词自动 `openNovaAlternatives` 会盖住编码行、导致无法接着打字，已删除。浮层只在用户**手动点词块**时展开；收起/扇形菜单打断后要恢复内联备选（各处 `show(...)` 都要传 `inlineAlts`）。
- **候选字号设置**：`IMESettings.candidateFontSize`（16–24pt，默认 20）与 `syllableFontSize`（10–17pt，默认 14）由快捷设置「候选设置」磁贴进入子页面调节（`CandidateSettingsView`，在 `QuickSettingsPanelView` 内原位切换，键盘高度不变）。经典候选字号竖屏=设置值、横屏 ×0.85；星语词块按 `NovaCandidatePanelView.fontScale(forCandidateFontSize:)`（设置值/20）等比缩放基准 17/15pt，百分比、正音提示、常显备选同步缩放；编码字号作用于 `CompositionStripView`（横屏 ×0.85，九宫格展开态保持放大比例）。字号变大时 `KeyboardRootView.topHeight/stripHeight/candidateRowHeight/preferredHeight` 自动增高（调小不低于基准），键盘整体向上长高、不压缩按键高度；新增字号相关换算请走这些静态函数，不要在视图里另写常量。
- **候选概率显示开关**：`IMESettings.showCandidateProbability`（默认开）控制星语词块与展开备选浮层是否显示置信度百分比。概率固定画在词块**下方第二行**，词块宽度**只按文字算**（`NovaChip.preferredWidth` / `NovaChoiceButton.preferredWidth` 传 `share: ""`），绝不为百分比预留横向空间——否则单字块被撑到 30pt+、同一词块内几个双拼编码跟着被撑宽。开启概率时 `KeyboardRootView.candidateRowHeight/topHeight/preferredHeight` 的 `showsProbability` 传 true 加高约 13/12pt（字号等比缩放），`setShowsCandidateProbability` 要 `updateHeightIfNeeded()` 让键盘整体长高、按键区不压缩；关闭后 `shareLabel.isHidden`、宽度不变、无障碍文案不再报置信度。词块行栅格对齐只看 `isSentenceBlocks`（`localCandidateTexts == nil`），不受概率开关与内联态影响。快捷设置「候选概率」磁贴一键切换，`KeyboardRootView.setShowsCandidateProbability` 下发到面板与浮层，候选设置页预览同步。
- **编码行与词块行对齐/联动**：两行在星语整句模式是一个整体——共用一套栅格、共用一次滚动。候选行按覆盖关系把词块宽度摊回音节栅格，`onSyllableWidthsChanged` 回写编码行；编码行用 `SyllableChip.compactWidth`（文字 + 4pt，不是 `preferredWidth` 的 +8pt）作为栅格起点，回写列宽直接采用、不再 `max(natural:+8)`，避免同一词块内 `ds / bu / ds` 被撑宽。两行的 `scrollViewDidScroll` **不能只认 `isDragging`**：抬手后的惯性滚动同样改 `contentOffset`，必须同步给另一行（`isSyncingOffset` 挡回环），否则快滑后错位。`panel.onScroll → strip.setScrollOffset`、`panel.onSyllableWidthsChanged → strip.applySyllableWidths` 在 `bindNovaScrollSyncIfNeeded` 里只绑一次。**编码高亮不定宽铺满 chip**：`SyllableChip` 把底色/描边画在独立的 `highlightView` 上，宽度恒为 `ceil(文字宽) + 2 × highlightPadding(4pt)` 并夹在 chip 宽内、居中摆放；`isActive` / `alignedHighlight` / `isHighlighted` 三种高亮都走它，避免栅格列宽不等时不同位置的编码高亮左右包裹边距忽宽忽窄。`configure` 改文字/字号后要 `setNeedsLayout()` 让高亮宽度重算。
- **扇形菜单设置页**：快捷设置「扇形设置」磁贴进入 `SpaceArcFanSettingsView`（与候选设置 / 内联数量共用 `QuickSettingsPanelView.activeSubpage` 原位切换，不改键盘高度）。上排五格是内圈、下排五格是外圈，点格子从 `SwipeAction.fanOptions` 选动作，即时写回 `IMESettings.spaceArcFanActions`（必须满十格且都在 `fanOptions` 里，坏表回退出厂值；左右手共用同一份表）。同页可调 `spaceArcFanBackgroundPercent`（`spaceArcFanBackgroundRange = 0...100`，默认 80），经 `KeyboardView.Config.arcFanBackgroundPercent` 下发到 `SpaceArcFanMenuView.configure(backgroundAlpha:)`，不要再写死 0.8。改动走 `QuickSettingsPanelDelegate.quickSettingsPanel(_:didChangeSpaceArcFanActions:backgroundPercent:)` 一次保存 + `render()`，面板每次 render 都会同步子页面。

- **Nova 资源要跨 bundle 找、角标要报失败、收起要真放**（三条都别回退）：
  - `NovaModel.bundleURL` 按 `searchableBundles`（当前 `Bundle.main` → 同 App 的 `PlugIns/*.appex` → 上层 `.app` 的 PlugIns）逐个找，因为 gguf 只打进 `AIPinyinKeyboard.appex`：只用 `Bundle.main` 会让 App 设置页永远判 `isReady == false`，模型行被 `.disabled(!ready)` 置灰并误导用户「构建没内置」。与 `AuxBridgeLoader.loadFrameworkIfNeeded` 的多路径探测同一思路。
  - `AIController.activeModelBadge` 在 Nova **没加载成功时也要有内容**（`Lite…` / `Lite⚠内存` / `Lite⚠加载` / `Lite⚠缺文件` / `Lite⚠掉线` / `Lite⚠恢复中`）。以前只有 `novaState == .loaded && engine.isNovaLoaded` 才画，失败时空格左上角一片空白，和「AI 关闭」无法区分，而状态行 2 秒就消失。
  - **Nova 收起的释放路径必须真跑到**：`AIController.keyboardWillHide` 不再用 `engine.isNovaLoaded` 挡着调 `unloadNovaModel()`（Swift 与 Rust 状态可能不同步：加载残帧、引擎被换过、上一次显示期里后端被 Jetsam 收走），一律走一遍卸载。`ime-ffi` 的 `unload_llm` / `unload_nova` 在本引擎没装模型时也会调 `release_orphan_shared_caches()`，在 `ACTIVE_LLM_ENGINES == 0` 时清掉上一个（已销毁的）控制器留下的 `SHARED_LLM` / `SHARED_NOVA` 并归还堆页。tree_lm 后端的 `NovaScorerHandle.release` 现在真的会放 KV、掩码与计算缓冲（`nova_tree_release_context` → `TreeLM::release_kv()`，见 §4.2 第 8 条，权重仍常驻 mmap），所以 `ime_trim_local_model_context` 对 Nova 也生效；`LocalModelCoordinator.controllerDidDisappear` 的 `trim()` 保持只服务 llama.cpp（本地 Qwen 模型本体常驻、亚毫秒复用是有意设计，`testHidingAllKeyboardsTrimsContextImmediatelyButKeepsModel` 守着它），别在那里加 `release()`。
- **双拼方案清单两端一致、iOS 磁贴是开关不是轮换**：方案表唯一来源是 `crates/ime-core/src/shuangpin.rs` 的 `SCHEMES`（小鹤 / 自然码 / 微软 / 搜狗 / 紫光 / 智能ABC / 拼音加加 / 国标，顺序即设置界面顺序），`ShuangpinScheme::ALL` 必须与它同长同序（`scheme()`/`label()` 靠下标对齐）。iOS `IMESettings.ShuangpinScheme` 的 `rawValue` 必须等于 `Scheme::id()`（引擎侧 `ShuangpinScheme::parse` 认这些串），新增方案要同步：Rust `SCHEMES` + `ALL` + `parse` 别名、Windows `sync.rs` 的 `shuangpin_key`/`shuangpin_from_key`/`common_supports`（按钮个数走 `SCHEME_BTN_COUNT = ShuangpinScheme::ALL.len()`，4 列自动换行）、iOS `pickerOrder`/`title`/`badgeTitle`。键盘快捷设置的「输入方案」磁贴在**全拼 ↔ `lastShuangpin`（上次选的双拼）**之间切换，不是逐个轮换九个方案。

### 3.2 Windows（`crates/ime-tsf-win`）
- TSF COM 外壳（`tsf_com.rs`）、overlay 协议（`inproc_ui.rs`、`WM_APP_TSF_OVERLAY_*`、`UI_PROTOCOL_VERSION`）。
- 候选窗/整句面板绘制与交互（`cand_ui.rs`、`cand_theme.rs`：`CandTheme`、`NOVA_COLOR_FIELDS`、`NOVA_STYLE_FIELDS`、GDI/GDI+ 视图模型渲染）。
- 全局钩子服务与设置窗口（`src/bin/ime_global_service.rs`：`WH_KEYBOARD_LL`、无焦点悬浮候选框、状态栏、设置页、剪贴板/常用语悬浮面板 `wnd_proc_clip_panel` 与常用语编辑框 `wnd_proc_phrase_editor`）。
- 体验台（`src/bin/ime_desktop_ui.rs`）、安装器（`src/bin/ime_installer.rs`）、Windows 打包脚本（`scripts/build_installer.ps1`、`scripts/build_nova_tree_shim.ps1`、`scripts/build_windows_nova_shim.ps1` 等）。
- 通过 `ime-session` / `ime-ai` / `ime-llm` 的公开 Rust API 使用共享能力；`tsf_com.rs` 与 `lib.rs` 负责 re-export 共享类型（如 `TsfKeySession = KeySession`、`CandidateMode` 等）。
- **整句快速定位与 Shift 单击切中英**：Tab / Shift+Tab 分别走 `nova_focus_next_block()` / `nova_focus_next_syllable()`，到末块 / 末音节后**循环回第一个**（不是停在原地）。Windows 单独的 Shift 键绝不能当输入交给 `session.process_key`——`from_win32_vk_ex(0x10, ...)` 会映射成 `VirtualKey::Shift`，拼写中按下就立即提交原码并切英文，Shift+Tab 组合根本来不及生效。TSF DLL 的 `sink_on_key_down` 对 0x10 / 0xA0 / 0xA1 直接放行且保留 `LOCAL_SHIFT_TAP_ARMED`，服务的 `handle_tsf_ipc_request` 另有带 guard 的 `"key_down"` 分支兜底拦住旧版 DLL。中英切换只在 `key_up` 经 `take_valid_shift_tap()` 判定（短按、按住期间没有其它按键）；macOS 侧对应 `ShiftTapDetector.noteKeyDown()` 取消组合键的单击判定。
- **候选窗 DPI 采样顺序**：服务进程清单是 `DPI_UNAWARE`，`GetDpiForSystem()` 在线程未切到 `PER_MONITOR_AWARE_V2` 前固定返回 96。启动创建候选窗时必须**先 `set_thread_dpi_context(PER_MONITOR_AWARE_V2)`、再读 DPI 存 `CAND_DPI`、再创建窗口**，与设置窗 / 剪贴板面板的 `SETTINGS_DPI` 采样方式一致；否则高 DPI 下候选栏按 100% 绘制、面板按 150%/200% 绘制，在面板输入框里打字时候选字号、行距、锚点会整体错位。`cand_scale()`、`cand_logical_to_physical()`、`CandFonts::build()`、`cand_ui::paint_cand()` 必须共用同一个 `CAND_DPI`。

### 3.3 macOS（`platforms/macos`）
- InputMethodKit 客户端外壳、菜单与设置界面；引擎通过 `ime-ffi` 调用。

### 3.4 边界速查

| 能力 | 归属 | 说明 |
|---|---|---|
| 拼音/双拼/模糊音/纠错/T9/解码/词图 | `ime-core` | 两端共用同一份 |
| 状态机、配置、候选视图模型、标点/智能标点 | `ime-session` | 配置字段两端完全一致 |
| AI 编排、策略、打分器、Nova 生成、模型档位 | `ime-ai` | 平台差异只走 `AiPolicy` 与 feature |
| tree_lm / llama 后端与 C++ shim | `ime-llm` | `NovaTreeScorer` 唯一实现 |
| C ABI | `ime-ffi` | iOS/macOS 唯一入口 |
| 键盘 UI / 候选窗 / 设置页 / 安装器 | 各客户端 | 不要求两端代码一致 |
| WebDAV 同步 | 两端各自实现，**协议共享** | 见 §7 |

---

## 4. tree_lm / Nova 共享链路

### 4.1 组件与数据流

```
ime-ai/src/nova.rs            NovaGenerator::new(config, lexicon)
   │                            ├─ 词库整句候选
   │                            └─ charmap 约束逐字 beam（Gpt2Charmap）
   │  set_scorer(Arc<dyn NovaScorer>)
   ▼
ime-ai/src/inprocess.rs       trait NovaScorer（model_id / short_tag / cancel / reset /
   │                          supports_persistent_nodes / node_epoch / 前缀树会话接口）
   │
   ├── ime-llm/src/nova_tree_scorer.rs   NovaTreeScorer（feature = "nova-tree"）
   │       └─ libloading dlopen: nova_tree_shim.dll / libnova_tree_shim.dylib
   │             └─ shim/nova_tree_shim.cpp + shim/vendor/tree_lm.h
   │                （GGUF 直读，支持 156 张量含 ent/seg 辅助头）
   │
   └── ime-llm/src/nova_scorer.rs        NovaLlmScorer（llama.cpp C ABI 垫片）
           └─ shim/ime_llm_shim.cpp（iOS dlopen 动态框架）
              shim/ime_llm_shim_win.cpp + ime_llm_shim.def（Windows dlopen ime_llm_shim.dll，
              内部再 LoadLibraryA 加载 llama.dll / ggml.dll）

ime-ai/src/managed_llm.rs     ManagedLocalLlm / NovaModelTier（Gpt2V1 / Gpt2Lite /
   │                          Qwen3Large / Qwen3Ultra）、nova_tier_for_config、
   │                          apply_nova_tier_config、nova_model_path
   │                          （feature = "managed-llm"，仅桌面端编译）
   ▼
ime-session/src/lib.rs        KeySession::set_nova_generator(Some(generator))
                              ImePersistentConfig.nova_config / local_model_mode
                              apply_persistent_config 按 LocalModelMode 切换
   ▼
各端入口（只负责「谁加载 / 路径从哪来 / 是否启用」）
   ├─ iOS:     RustEngine.swift → ime_engine_load_nova(modelPath, charmapPath, beamWidth, treeCap)
   │           → ime-ffi::load_nova_backend（优先 NovaTreeScorer::load，回退 NovaLlmScorer）
   └─ Windows: ime_global_service.rs::build_nova_generator
               → NovaTreeScorer::load(&model_path, nova_worker_threads(), 4096)（物理核，上限 8；失败回退 HTTP）
               → sync_nova_generator(st) → st.session.set_nova_generator(...)
```

### 4.2 硬性约定（tree_lm 相关）

1. **单一实现**：`NovaScorer` trait、`NovaGenerator`/`NovaScheduler`、`NovaTreeScorer`、`NovaLlmScorer`、`nova_tree_shim.*`、`tree_lm.h`、`ManagedLocalLlm::nova_*` 只在共享 crate 中维护。Windows / iOS 不得各写一份 scorer、logprob 缓存或 beam 逻辑。
2. **Gpt2Charmap 主路径是 charmap 约束逐字 beam**，词库整句候选只是补充；把 beam 降级为「词库覆盖不到时的兜底」会显著掉准确率（历史评测 v1 从 66.83% → 77.77%、Lite 从 65.51% → 74.63%）。
3. **前缀树状态复用**：`NovaTreeScorer` 支持跨击键复用 beam 节点（`supports_persistent_nodes()`、`node_epoch()`、`reset()`）；上屏/取消后由会话调用 `reset`（iOS 侧 `ime_engine_reset_nova_tree`）。修改缓存或树状态时必须同时维护 `node_epoch` 失效语义。
4. **ABI 对齐**：`nova_tree_shim.h/.def` 与 Rust 侧 `libloading` 符号表一一对应（`NOVA_TREE_ABI_VERSION` 当前 4，v4 新增 `nova_tree_release_context`）；`ime_llm_shim.h` 的 `IME_LLM_ABI_VERSION`（当前 v3）与 `llama.rs` 的 `SHIM_ABI_VERSION` 必须一致。改 ABI 必须同步改两端打包脚本与 DLL 文件名。
   - Windows 的 `ime_llm_shim_win.cpp` 只实现打分路径，不导出 ABI v3 新增的 `ime_llm_generate`（LoRA 文本生成）；`llama.rs` 的 Windows `sys` 模块把 `generate_fn` 作为可选符号（缺失时 `generate()` 返回参数错误），并在 Windows 上兼容旧版 v2 DLL（v2→v3 差异只有 LoRA 生成）。打分（Nova / Qwen 选词）所需符号两端完全一致。
5. **平台差异只在入口**：iOS 用 `cfg(feature = "nova-tree")` + 运行时 dlopen 动态框架（键盘扩展冷启动不映射 C++）；Windows 开 `nova-tree` + `llama-dlopen`（运行时 dlopen `nova_tree_shim.dll` / `ime_llm_shim.dll`，由 `scripts/build_nova_tree_shim.ps1`、`scripts/build_windows_nova_shim.ps1` 构建），模型路径由 `ManagedLocalLlm::nova_model_path` 与 `%LOCALAPPDATA%\RustAiPinyinIME` 决定。
6. **短词无上文不让模型抢首选**（对齐星语原版 `nova-lm.cc` 的 `can_repick` / `repick_min_syllables = 3`）：少于 3 个音节、且没有左侧上文（`host_context` / 已上屏历史为空）时，正确写法由「词库 + 用户词频」决定，模型整句只作为补充候选提供词块/备选，**不提权为首选**（`nova_can_repick()` 判定，`ime-session` 候选合并处同时控制 `insert_at` / `nova_takes_priority` / `nova_promoted`）。原因：短输入无上下文时模型并不可靠，星语实测单字 68.0%→73.6%（跳过 repick 更好）；否则表现为「先显示词库首选『是』，模型回来又被改成别的」的跳变。3 音节及以上、或有上文时照常让模型 repick。改动此处必须保持 `nova_can_repick_matches_xingyu_short_input_rule` 测试通过。
   - **中英混输分段混合解码**：混输输入（全拼/双拼 + 英文词）由 `ime-session::mixed_nova_input()` 把规则首选的 `syllable_spans` 拆成逐字符对齐的 `(steps, literal_mask, aligned_spans, has_pinyin)`：中文 span 用全拼作拼音步（`literal_mask=false`），英文/数字 span 逐字符展开为**字面步**（`literal_mask=true`，保留规范大小写如 `Rust`/`API`）。`NovaGenerator::generate_mixed_with_cancel` / `NovaScheduler::request_mixed` 把字面步作为**固定单候选步**注入 charmap beam（beam 主循环不变，每步仍输出 1 字符，与 `aligned_spans` 一一对应），英文字符 token 用**小写**查 `char_tokens`（中文 BERT 词表 `nova-1-gpt2.gguf` 只有小写 ASCII 单字符 token，无大写；查不到会让字面步 `opts` 为空、整条 beam 失败并触发 20s 超时），输出字符仍保留原大小写；混输时词库整句候选跳过（`has_literal`），旧 HTTP 后端直接返回空交由规则兜底。纯英文（`has_pinyin=false`）不请求 Nova，保留规则规范大小写；纯中文传空 mask 与原路径完全等价。关键：**混输句不让 Nova 抢规则首选**（`nova_can_repick` 额外要求 `!has_literal`）——规则引擎的英文词库 + 音系学 + 中文词图联合解码比纯中文 GPT-2 更可靠，否则会把「我在用Rust写API」改错成「我在咏Rust谢API」；Nova 仍照常出混输候选、标词块置信度与备选。回归测试 `mixed_nova_input_splits_pinyin_and_literal_chars` 与 `scripts/gen_mixed20.py`（20 句全拼混输回放，expected 20/20、p50≈135ms、p95≈900ms）。正式混输基准见 `data/eval/mixed_bench.tsv`（441 条，列 `id/split/domain/sentence/zrm/pinyin/context`，gold 先定稿、全拼用 pypinyin、双拼按 `ZIRANMA` 表逐音节编码，两列严格等价；171 个唯一音节经引擎 `ZIRANMA.encode` 复核零差异），由 `scripts/gen_mixed_bench.py` 生成、`scripts/score_mixed_bench.py` 打分；回放工具用 `pinyin` 模式取 `pinyin` 列、`zrm` 模式取 `zrm` 列。规则基线：全拼 75.3% / 双拼 75.5%，首选一致 90.0%（其余 10% 是双拼下英文段边界的真实切分歧义，非编码错误）。
   - **词块切分对齐星语（词组/成语/用户词整块显示，且不过度合并）**：星语 `split_blocks` 是两级——`MAX_WORD_SYLLABLES=6` 词库/用户词整词贪心最长匹配 + `MAX_BLOCK_SYLLABLES=3` 兜底。本引擎 `ime-ai::segment_nova_sentence()`（已 `pub`）用「词库最低代价 DP + 单字惩罚 4.0」，`MAX_BLOCK_SYLLABLES=3`，仅 4~6 音节真实整词额外放行：命中词库且经 `is_real_long_word()` 校验——`raw_weight` 落在 `[200, 200000]`（下限滤掉雾凇 rime-ice 以最低占位权重 50 收录的合成短语「你在干吗」「服务人民」「显示画面」，上限滤掉项目 seed 手工塞入的超高频演示词「中英文混输」82000），且尾字不是结构助词/语气词 `PHRASE_TAIL_PARTICLES`（滤掉「开开心心的」= 真词 + 的）。真成语「胸有成竹」「不上不下」「开开心心」整块，合成短语退回 1~3 音节；连续 ASCII 字面步（混输英文段）先合并成原子段整段成块（`literal_run_end`），不逐字母打散，得到「使用 / Google / 输入法」「我再 / 使用 / Rust / 的 / 语言」。用户词（如专名「星语」）不在编译词库里，`NovaGenerator` 又不含 `UserDict`，故 `ime-session::merge_user_word_blocks()` 在 `to_candidate_block_views` 前按 `user_dict` 把相邻 Nova 块贪心合并（文本 + `syllable_code`/`code_key` 双命中，合并块置信度取块内最小、备选去重合并），只改展示、不改整句文本与 beam/准确率。混输候选文本带显示用空格（「我再使用 Rust 的语言」）而 Nova 文本不带，故取块统一走 `KeySession::nova_blocks_for_text()`（精确 key 未命中时用 `strip_whitespace` 再查一次），否则退回「整句一整块」的兜底块、看起来像没分词。锁词刷新：`apply_pins_to_nova_candidate()` 不再沿用 Nova 原块边界，而是按 pin 边界 + `segment_nova_sentence` 重切，未 pin 音节优先取规则引擎 `decode_with_pins` 冻结 pin 后的重解文本（对齐星语 `nova_pins` + `nova_open_from` 选词后重新解码一遍），使光标移到 xl 选「像」后 xl 收缩成独立单字块、后续 xk yu 刷新成「星语」，置信度/备选仍从重叠的原 Nova 块继承。回归测试 `segment_nova_sentence_keeps_four_char_idioms_as_one_block`、`segment_nova_sentence_avoids_synthetic_long_blocks`、`segment_nova_sentence_keeps_ascii_literal_runs_as_one_block`、`merge_user_word_blocks_keeps_user_word_as_one_block`、`apply_pins_shrinks_picked_syllable_to_single_char_block_and_refreshes_tail`；同题对比 `xingyu_compare.py 20` 稳定 15/20、仅星语对 0 句（文本准确率零回退）。**词块坐标统一为音节下标**：Nova / `fallback_blocks_from_candidate` 产出的块 `start/end` 是去空白文本的字符下标，而编码行 `syllable_spans`、Tab/Shift+Tab 焦点、备选 `from`、方向键焦点、PC 面板按键区间映射（`map_word_range_to_keys`）、iOS 栅格对齐都按音节下标索引；混输英文词占多字符却只算一个音节，不换算会整体错位（切到 `google` 显示别的音节候选）。故所有取块点（`nova_focus_blocks`、`recompute_candidates` 的 `first_blocks` / 总览块、`build_view_model` 的 `candidate_blocks`）在取块/兜底之后统一调用 `remap_blocks_to_syllable_spans()`（按 `syllable_spans[].text` 字数展开字符→音节映射；纯中文为恒等变换）。`fallback_blocks_from_candidate` 按去空白文本比较 `segment_spans`/`segments`，使无 Nova 时混输也有逐词块（使用 / Google / 输入法）；多字词兜底备选与 `append_block_first_char_alts` 取当前字也按去空白字数 / 块首音节文本。备选替换 `replace_nova_block` / `pick_nova_choice` 改为按音节数校验与定位（`alt_syllable_len()`：连续 ASCII 段算一个音节），不再用候选文本字数校验（带空格混输候选会被误拒）。回归测试 `mixed_input_tab_focus_uses_syllable_coordinates`、`mixed_input_pick_alternative_uses_syllable_coordinates`。
7. **星语备选池统一在 `ime-session` 构建**（两端共享，客户端只展示 `candidate_blocks[].alternatives` 与 `nova_alt_page/nova_alt_pages`）：
   - 焦点态（光标在音节上）：**顺序严格照星语手动选字**——光标落在多字词块**中间**（非块尾）时，先列**光标音节的全部同音单字**（只取 `segment_spans` 精确覆盖该音节的 1 字候选，`de` → 的/地/得/德/嘚/…，不截断到 4 个，翻页继续是单字），单字全部排完后才是该音节起的组词（同长/更短/更长）；此时**不得**把焦点词块自带的整词备选（`focus_block.alternatives`，如「得了」带的「的了/德勒/干」）整列塞进候选列——「干」是 gan 的字，会混进 de 的备选且把单字挤到组词后，只按文本把模型置信度回填到已在池中的条目。光标停在**块尾**（`whole`，选整词）时反过来：整词块备选照旧进池，之后补块首单字。当前字必须从**焦点块文本**取（`focus_block.text`），不能用整句首选 `first_text` 按 `syl_idx - block_start` 索引——`block_start` 是音节下标，多词块时会错取成整句首字（de 位置取成「干」）并当「当前字」补进备选。句尾总览态（无焦点）：单块短词取该块，多块取第一个未固定且不确定/被纠错带备选的块，单字用同音字补到 `NOVA_ALT_POOL_MAX=24`，多字词无模型备选时用词库同长同音词兜底（补齐备选，便于星语面板展示）。
   - 池只归属首选整句候选（`nova_alt_target_text`），同页其它候选不得套用；每页 `NOVA_ALT_PAGE_SIZE=6` 由 `build_view_model` 切片，PageUp/PageDown 在整句模式一律翻备选页（不再翻经典候选页），PC 浮窗箭头按 `nova_alt_pages` 判定。
   - 页码重置用锚点 `(input_buffer, Option<focus_syl>)`：只有输入或焦点变化才回到第 1 页，AI 结果到达后的重算不打断用户正在看的页。
8. **PC 端 Nova 延迟与刷新体感（线程数 + 队列折叠）**：
   - **ggml 线程数按物理核（上限 8），绝不传 0**：`NovaTreeScorer::load` 的 `threads=0` 在 shim 里被解析成 `hardware_concurrency()`（8 核 16 线程机器 = 16 线程），每次 `flush` 严重过订阅。实测 lite：16 线程冷启动 p50=982ms / p95=12238ms、逐键 p50=415ms / p95=588ms；8 线程冷启动 p50=277ms / p95=366ms、逐键 p50=52ms / p95=419ms（gpt2 v1 同样 16 线程 p95 5167ms → 8 线程 p95 559ms）。Windows 入口 `ime_global_service.rs::nova_worker_threads()` 用 `GetLogicalProcessorInformationEx(RelationProcessorCore)` 取物理核并 `clamp(1, 8)`，`IME_NOVA_THREADS` 可覆盖；iOS 入口 `ime-ffi` 固定 1 线程（不受影响）。
   - **worker 启动前折叠排队消息到最新帧**：`NovaScheduler` 的 worker 取到 job 后先 `try_recv` 排空队列，保留最新 `Job`、按顺序执行 `Reset`（重置前缀树）并丢弃 `Cancel`；合并后 `generation != job.gen_id` 的过期帧直接跳过。此前 streaming 模式下每键都投递 job 且 tree_lm 后端不中途取消，worker 落后时旧帧逐帧算完才轮到末键，体感就是「打完编码 1~2 秒后才被模型修正替换」；队列空闲时仍逐键计算以预热前缀树，不损失增量复用。
   - **模型备选过滤冷僻读音**：`attach_nova_blocks` 收集 `alt_writings` 时，若写法用到了读音先验份额低于 `NOVA_ALT_RARE_SHARE=0.02` 的冷僻读音（如「宁」的 zhù 读音份额 0.00516，lite 模型会拼出「安宁」当作 `an'zhu` 的同音写法），且词库在该音节跨度下没有这个整词条目（例外：「目的」这类含多音字但词库确有的词保留），则不进备选。回归测试 `attach_nova_blocks_skips_rare_reading_alternatives`。

---

8. **`tree_lm` 的 KV 能单独放、权重常驻 mmap**（iOS 回收内存的唯一手段，别改成整份卸载）：`shim/vendor/tree_lm.h` 把原来写在 `load()` 里的「KV / 掩码 `mh_` / 计算缓冲 `galloc_`」整段抽成 `init_kv()`，新增 `release_kv()`（`truncate(0)` + 释放 `kbuf_/galloc_/tv_/pv_/mh_`、`kv_bytes_ = 0`）、`kv_released()`、`ensure_kv()`；`flush()` 在 `n <= 0` 提前返回之后先 `ensure_kv()`，所以释放后第一次打分自动重建、分数逐位不变（`crates/ime-llm/tests/tree_release.rs` 用真实 gguf 守着：cap 512 释放 9216 KiB，重建前后 6 个 logprob `to_bits()` 全等）。垫片侧 `nova_tree_release_context` 用 `std::recursive_mutex` 串行化（`TreeLM` 自身无锁，释放可能来自别的线程），并顺带清空前缀树 + bump epoch，让 `NovaGenerator` 的 beam 缓存自动失效。iOS 走 `ime-ffi` 的 `NovaScorerHandle.release`（键盘收起 → `ime_trim_local_model_context`），PC 不调用（没有 Jetsam 配额，常驻更划算）。
   - `tree_lm.h` 以仓库内 `crates/ime-llm/shim/vendor/tree_lm.h` 为唯一来源：iOS 走 `platforms/ios/project.yml` 的 `HEADER_SEARCH_PATHS`，Windows 走 `scripts/build_nova_tree_shim.ps1` 的 `/I<shim>\vendor`（**优先于** `-NovaLmDir`，vendored 自包含、只依赖 ggml 头）。改过 header 必须两端都重编垫片，否则旧垫片与新 Rust 会因 ABI 版本不同拒绝加载。

## 5. 平台差异的唯一落点

新增平台差异时，按以下顺序选择落点，**不允许**把差异散落进业务代码：

1. **编译期**：Cargo feature
   - `ime-ai/managed-llm`：内置 GGUF 下载与 `llama-server` 托管，仅桌面端开启（iOS 不开启，模块不参与编译）。
   - `ime-llm/nova-tree`：tree_lm 前缀树后端（Windows 与 iOS 都开）。
   - `ime-llm/llama` / `llama-dlopen`：llama.cpp 静态链接 / 运行时 dlopen（iOS 用 dlopen；Windows 当前未开，见 §8）。
   - `cfg(target_os = "windows")` / `cfg(target_vendor = "apple")` 只允许出现在共享 crate 的底层实现（如 `llama.rs` 的动态库加载、线程 QoS）。
2. **运行期**：`ime_ai::AiPolicy`
   - `AiPolicy::desktop()`：`allow_remote = false`（只允许回环地址）、`allow_managed_local = true`（可托管本地模型）。
   - `AiPolicy::mobile()`：`allow_remote = true`（允许云端 API）、`allow_managed_local = false`（绝不托管本地大模型）。
   - 宿主构造 `DualModeAiOrchestrator::new(config, policy)` 时显式传入；`policy.sanitize(&mut cfg)` 是配置裁剪的统一入口（等价于 `sanitize_local_only` 或仅做下限修正）。
3. 其余一切（评分、调度、缓存、配置字段、标点、双拼……）都不应有平台分支。

---

## 6. 配置与状态共享

`ime_session::ImePersistentConfig` 是两端共用的持久化配置，字段（`local_model_mode`、`ai_config`、`nova_config`、`fuzzy_config`、`shuangpin`、`candidate_layout`、`candidate_mode`、`candidate_appearance`、`status_bar_pos`）**必须保持两端一致**：

- 新增/修改字段：先改 `ime-session`，再让各端读写（iOS 侧对应 `platforms/ios/Shared/IMESettings.swift` 的同名字段）。
- 兼容旧配置的迁移逻辑（如 `local_model_mode` 缺失时按旧开关推断、`min_syllables` 迁移）写在 `ime-session` 的 `load_from` 中，不在客户端重复。
- `KeySession::apply_persistent_config` 是配置生效的唯一入口（内部含 `sanitize_local_only` 与 Nova 卸载逻辑）；Windows 保存设置、iOS 设置变更、同步回写都应走它。

---

## 7. 跨端协议（WebDAV 同步）

- 协议常量：远端目录 `<WebDAV>/aipinyin-sync/`；文件 `common.json`、`settings-pc.json`、`settings-ios.json`、`phrases.json`、`clipboard.json`、`userwords.json`；本机 `sync_config.json`、`sync_state.json`。
- 传输安全：仅支持 `https://`；WebDAV Basic 账号密码只用于链路认证，不用于内容加密。
- 端到端加密：远端文件正文是 `AIPINYIN-SYNC-ENC1:` + base64url(`salt[16] || nonce[12] || AES-256-GCM 密文`)；密钥 = PBKDF2-HMAC-SHA256(同步加密口令, salt, 120000) 的 32 字节输出；AAD = `aipinyin-sync-v1:<文件名>`。同步加密口令只保存在两端本机（`sync_config.json` 的 `encryption_passphrase` / `encryptionPassphrase`），不上传 WebDAV；旧明文文件可读，下次同步强制重写为密文。
- 合并语义：字段级/条目级三方合并（本机基线 + 本机当前 + 远端），删除用墓碑（`deleted` + `updatedAt`）；`common.json` 为双拼方案与模糊音等跨平台公共字段。
- 实现位置（**两端各自实现，但必须协议一致**）：
  - iOS：`platforms/ios/Keyboard/Sync/SyncEngine.swift`、`SyncEnvelope.swift`（及 `SyncConfigView.swift`）
  - Windows：`crates/ime-tsf-win/src/sync.rs`（设置窗口「同步数据」页）
  - **nonce 只出现一次**：信封是 `salt[16] || nonce[12] || ciphertext || tag[16]`。Windows 用 `Aes256Gcm::encrypt`（输出纯 `ciphertext||tag`）；iOS 必须用 `AES.GCM.seal` 的 `ciphertext + tag`，**不要用 `sealed.combined`**——CryptoKit 的 `combined` 自带 nonce（`nonce||ciphertext||tag`），会让 nonce 重复，Windows 端按协议解析就解密失败。iOS open 用 `SealedBox(nonce:ciphertext:tag:)` 拆末尾 16 字节 tag，并保留 `SealedBox(combined:)` 作旧格式兼容。`SyncEnvelopeTests.testOpensWindowsGeneratedEnvelope` 是两端互通的回归测试（硬编码 Windows 真实密文向量），改动加密协议时它必须继续通过。
- 修改协议字段或合并规则时，**必须同时修改两端并补各自单测**（Windows：`cargo test -p ime-tsf-win --lib sync::`；iOS：`platforms/ios/Tests` 对应测试）。

---

## 8. 分支与合流约定

本仓库当前存在两条主要开发线（共同基点为 `e74784c`）：

| 分支 | 归属内容 |
|---|---|
| `ios-shuangpin-migration` | 上游 `upstream/ios-port` 1.3.1 之后的新核心（T9、模块化解码器、Bayesian 多音字先验、云端 provider、`LlmCache`、`GenerateOptions` 等）、iOS 双拼/快捷设置/滑动设置、iOS 侧 Nova、WebDAV 同步（两端） |
| `ios-nova-inprocess` | Windows/PC 端大量改动：`crates/ime-tsf-win` 的整句面板与候选栏（`cand_ui.rs`、`cand_theme.rs`、`inproc_ui.rs`）、TSF overlay 协议 v3、`tsf_com.rs` 扩展、6 页设置窗口（`ime_global_service.rs`）、安装器、`AiPolicy`、Windows 侧 Nova/tree_lm 接入 |

### 8.1 合流原则（已验证可行）

1. **共享 crate 以较新的一支为准**（当前为 `ios-shuangpin-migration`）：`ime-core`、`ime-session`、`ime-ai`、`ime-llm`、`ime-ffi`、`ime-lexicon` 保留上游 1.3.1 的新实现；从另一支只**回灌缺失的公开符号**，不整文件覆盖。
2. **Windows 端以 `ios-nova-inprocess` 为基线**：`crates/ime-tsf-win/**`（`cand_theme.rs`、`cand_ui.rs`、`inproc_ui.rs`、`tsf_com.rs`、`lib.rs`、`build.rs`、`bin/*`）直接取 NOVA 版本，再回灌本分支独有的 Windows 改动（WebDAV 同步页/`sync.rs`、`lib.rs` 的 `pub mod sync;`、Cargo feature 调整）。
   - **已在本分支落地**：NOVA 的 Windows 端已并入，设置窗口为 7 项侧栏（`PAGE_INPUT/CAND/LIB/AI/DATA/SYNC/ABOUT`，同步页为 `PAGE_SYNC = 5`），同步页控件 ID 占用 `1500-1510` 区间（避开 NOVA 已用的 `1000-1422`），剪贴板/常用语编辑框控件占用 `2001-2004`。后续新增 Windows 设置控件请从 `1511+` 或 `1600+` 取号。
3. **iOS 端以 `ios-shuangpin-migration` 为准**：不合并 NOVA 分支的旧 iOS 树（两分支 iOS 分叉很大且方向不同）。
4. **不要用 `git merge` 整支合并**：会在 `platforms/ios/**` 产生大量无意义冲突；按「共享 crate 取新 + 客户端按目录取各自基线 + 回灌独有改动」逐目录组合。

### 8.2 本轮已落地的兼容补丁（让 NOVA Windows 代码直接编译在较新共享 crate 上）

NOVA 的 `crates/ime-tsf-win` 对共享 crate 只有以下 4 处缺口，已在本分支补齐：

| 位置 | 补丁 | 说明 |
|---|---|---|
| `crates/ime-core/src/decoder/mod.rs` | `SegmentSpan::display_text(&self, show_pinyin: bool) -> &str` | 预编辑栏显示原始按键 / 全拼切换，两端共用 |
| `crates/ime-core/src/lib.rs` | `ImeCoreEngine::set_shuangpin(&mut self, ShuangpinScheme)` | 设置页切换双拼方案 |
| `crates/ime-ai/src/lib.rs` | 新增 `AiPolicy`（`desktop()` / `mobile()` / `sanitize()`） | AI 层唯一平台差异落点 |
| `crates/ime-ai/src/lib.rs` | `DualModeAiOrchestrator::new(config, policy)` | 构造时按策略裁剪配置；iOS/FFI 传 `AiPolicy::mobile()`，Windows 传 `AiPolicy::desktop()` |

其余差异（`ime-ai/src/inprocess.rs`、`ime-ai/src/openai_client.rs`、`ime-ai/src/lm_text.rs`、`ime-ai/src/local_engine.rs`、`ime-llm/src/lib.rs` 等）均为本分支更新，无需从 NOVA 回灌。

### 8.3 Windows 进程内垫片与打包脚本（已补齐）

- **`llama-dlopen` 兜底已启用**：`crates/ime-tsf-win` 的 `ime-llm` 依赖开 `features = ["llama-dlopen", "nova-tree"]`；`crates/ime-llm/shim/ime_llm_shim_win.cpp`（运行时 `LoadLibraryA` 加载 llama.dll / ggml.dll）、`ime_llm_shim.def`、`scripts/build_windows_nova_shim.ps1` 与 `llama.rs` 的 Windows `sys` 模块均已并入。加载顺序：`NovaTreeScorer`（tree_lm）优先 → `NovaLlmScorer`（llama.cpp 垫片）兜底 → HTTP。
- **打包脚本**：`scripts/build_installer.ps1` / `build_installer.bat` / `installer.iss` 是一键入口（编译 x64 + x86 TSF、构建两个垫片、组装目录、zip、Inno Setup setup.exe；旧 `package_release.ps1` 功能重复且停留在 32 位 MinGW 旧路径，已删除）。
- **全局版 exe 命名**：统一为 `RustAI拼音输入法.exe`（`build_installer.ps1`、`installer.iss` 的 `MyAppExeName`；`ime_installer.rs` 同时兼容旧名 `_全局版.exe` 以便升级覆盖）。
- **仍未合并**：NOVA 分支的调试小工具（`scripts/dev_reload.ps1`、`click_settings.py`、`shot_win.py`、`type_keys.py`、`bmp_*.py`）与 32 位 `i686-pc-windows-msvc` 之外的旧 MinGW 路径细节，需要时再从 `ios-nova-inprocess` 取。

---

## 9. 修改与验证规则

- **改共享 crate 后必须两端都过一遍编译**（至少）：
  ```bash
  cargo check -p ime-core -p ime-ai -p ime-session -p ime-llm -p ime-tsf-win --all-targets
  cargo check -p ime-ffi
  cargo build -p ime-tsf-win --bins          # 验证 llama-dlopen 在 Windows 下能正常链接
  cargo test -p ime-ai --test inprocess_backends
  cargo test -p ime-tsf-win --lib sync::
  ```
- **不要**在客户端复制核心算法、常量表（双拼映射、模糊音规则、tree_lm ABI、Nova 配置结构、标点表）；也不要为了某端方便去改共享结构的字段语义而不改另一端。
- **成对符号（对齐水杉）**：规则在 `ime-session::paired_punctuation`，iOS 侧 `Keyboard/Logic/PairedPunctuation.swift` 为同一套规则镜像，改动必须两端同步；只在中文标点模式 + 用户开关（默认开，`ImePersistentConfig.paired_symbols` / `IMESettings.pairedSymbols`）生效，英文/代码模式原样输出单个符号。左半符号补出右半并让光标回退 1 居中；有选区时输入开键一次包裹为「左半 + 选区 + 右半」；光标右侧是自动补出的右半时按闭合键只跨过（选区优先于跨过）；引号共用物理键每次按键开新一对。Windows 光标移动走 TSF `ITfRange::Shift` 不经按键注入，钩子兜底才注入 `VK_LEFT/RIGHT`；iOS 走 `adjustTextPosition(byCharacterOffset:)`。
- **不要**在共享 crate 里 `use ime_tsf_win` 或依赖客户端 UI；客户端只通过公开 API 反向使用共享能力。
- **不要自行 `git push`**：改完保留本地改动（可本地提交），等用户明确要求推送时再推。
- 涉及候选/解码/排序/Nova 准确率的行为改动，先跑相关单测与评测（`ime-ffi/examples/nova_eval_tree.rs`、`ime-llm/examples/gen_bench.rs`、`ime-ai/tests/inprocess_backends.rs`），并在提交信息中写明前后指标。
- **星语同题对比（对齐预期效果的客观尺度）**：本机有星语本体、源码、模型与官方评测集（见 `scripts/xingyu_compare.py` 顶部路径）。同一份 `nova-eval.tsv` 用星语本体和本引擎各回放一遍，用星语官方打分器评分并逐句 diff：
  ```bash
  # 日常改动：前 20 句快速验证（两侧都开 gpt2 模型，自然码 + 上文 + 不开 Qwen）
  python scripts/xingyu_compare.py 20
  # 只比规则基线（最快，排查解码器改动）
  python scripts/xingyu_compare.py 20 --no-nova
  # 发版前：全量 5736 句
  python scripts/xingyu_compare.py
  ```
  产物在 `data/eval/compare/`（已 gitignore）：`diff.tsv` 是「仅星语对」的待改进清单。工具由 `tools/xingyu-replay`（动态加载星语 `rime.dll`）和 `tools/rust-replay`（本引擎逐键回放）组成，改动前需先各自 `cargo build --release`。
  - 口径必须两侧一致：自然码 `zrm`、带 `context`、Nova gpt2、**beam 20**。本引擎回放器走产品实际后端 `tree_lm`（`NovaTreeScorer`，与星语同源，不受 llama.cpp `n_seq_max` 限制）；旧的 llama.cpp 后端需显式 `NOVA_EVAL_NOVA_BACKEND=llama` 才会启用，且会出现 `NoKvSlot` / 前缀树 seq 耗尽 / 词库整句失效，那种结果无效，不要用旧口径对比。
  - 每次改动后对比：若「仅星语对」的用例增加，说明对齐度下降，必须查清再交付；`diff.tsv` 里反复出现的用例要固化进 `data/eval/historical_regression_cases.tsv` 与对应单测。

---

## 10. 关键文件索引

- 核心解码：`crates/ime-core/src/decoder/{mod,pool,span,coherence,syntax,lex_classes}.rs`、`lattice.rs`、`pinyin.rs`、`shuangpin.rs`、`t9.rs`
- 会话与配置：`crates/ime-session/src/lib.rs`、`punctuation.rs`、`paired_punctuation.rs`（iOS 镜像 `platforms/ios/Keyboard/Logic/PairedPunctuation.swift`）
- AI 编排：`crates/ime-ai/src/lib.rs`、`inprocess.rs`、`local_engine.rs`、`openai_client.rs`、`lm_text.rs`、`pinyin_mask.rs`
- Nova / tree_lm：`crates/ime-ai/src/nova.rs`、`managed_llm.rs`、`crates/ime-llm/src/nova_tree_scorer.rs`、`nova_scorer.rs`、`llama.rs`、`crates/ime-llm/shim/nova_tree_shim.*`、`shim/vendor/tree_lm.h`
- iOS 入口：`platforms/ios/Keyboard/Engine/{RustEngine,EngineFactory}.swift`、`Keyboard/AI/AIController.swift`、`Shared/IMESettings.swift`、`Keyboard/Sync/SyncEngine.swift`、`Keyboard/UI/SwipeRevealHelper.swift`
- Windows 入口：`crates/ime-tsf-win/src/lib.rs`、`tsf_com.rs`、`cand_ui.rs`、`cand_theme.rs`、`inproc_ui.rs`、`sync.rs`、`src/bin/ime_global_service.rs`
