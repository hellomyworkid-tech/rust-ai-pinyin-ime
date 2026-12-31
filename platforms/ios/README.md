# AI 拼音 · iOS

iOS 版由六个 target 组成（`project.yml`，XcodeGen 生成工程）：

| target | 内容 |
| --- | --- |
| `AIPinyin` | 宿主 App（SwiftUI，`App/`）：首页、AI 选词（下载本地模型）、语音输入、输入设置、关于 |
| `AIPinyinKeyboard` | 键盘扩展（`Keyboard/` + `Shared/`），链接 Rust 引擎 `Frameworks/ImeFFI.xcframework`；完整词库只打进调试构建（见下文「词库」） |
| `AIPinyinAux` | 按需加载的动态库（`Aux/`）：llama.cpp、SenseVoice、FoundationModels 等，键盘用到时才加载 |
| `AIPinyinTests` | 单元测试，不挂宿主；键盘的纯逻辑和真引擎（Rust）直接编进测试包 |
| `AIPinyinUITests` | 冒烟测试：在宿主 App 里用 AI 拼音键盘打字并截图，逐屏走一遍宿主 App |
| `AIPinyinDeviceEval` | 真机评测，单独的 scheme（见「真机评测」） |

键盘里跑的是真正的输入法引擎：仓库里的 Rust 状态机（`crates/ime-session`），经 C 接口
`crates/ime-ffi`（头文件 `crates/ime-ffi/include/ime_ffi.h` 就是接口约定）编成静态库，由
`Keyboard/Engine/RustEngine.swift` 包成 `IMEEngine` 协议。解码、规则重排、个人词频、上文记忆、
本地模型打分都在 Rust 里，和 Windows 版是同一套代码。

## 键盘的结构

```
Keyboard/
  KeyboardViewController.swift   入口：根视图是普通 UIView，画键之前先读设置，首帧之后才建引擎、接 AI
  ProxyTextOutput.swift          把 textDocumentProxy 包成 TextOutput
  PrivacyInfo.xcprivacy          键盘扩展的隐私清单
  Engine/
    IMEEngine.swift              界面与引擎之间唯一的边界（协议）
    RustEngine.swift             真引擎：C 接口 + JSON；回调一律转回主线程
    IMEEngineJSON.swift          引擎 JSON 的解码（以 Tests/Fixtures 为准）
    ShuangpinKeymap.swift        引擎里双拼方案的键位表，键帽上标声母和韵母用
    EngineFactory.swift          唯一创建引擎的地方：按「App 下载的完整词库 → 调试构建自带的完整词库 →
                                 包里的基础词库」找词库，建 RustEngine；都没有或建不起来时 Release 用
                                 PassthroughEngine（只能打英文，不显示假候选），调试构建用 MockEngine
    MockEngine.swift / MockLexicon.swift / MockSegmenter.swift   假引擎，只给测试和没有词库时的界面调试用
  Logic/                         不依赖界面的规则，全部有单元测试
    InputController.swift        按键规则：字母进引擎、标点先上屏整句、上文维护、中英文、
                                 候选「加载更多」、AI 结果什么时候刷新到界面
    CandidatePager.swift         候选栏和候选网格共用的连续候选列表
    PunctuationMap.swift         中文标点映射与引号配对
    ContextTracker.swift         本地维护的光标前上文（最多 64 字）
    HostEraser.swift             删输入框里的文字并记下删了什么，看不见的部分左移一格再看（见下文「删除键」）
    DeletionHistory.swift        删掉的拼音和文字，撤销时按原样放回
    KeyboardLayout.swift / KeyboardGeometry.swift / GridPacking.swift   键位、排布、候选网格排法
    ShiftState.swift / FieldTraits.swift / CompositionModel.swift
    PendingCompositionStore.swift 按 documentIdentifier 暂存未完成组合快照（切应用、截图、收起键盘后回到同一输入框继续选字）
    HeldDictations.swift         被打断或收起键盘时还没上屏的语音文字，剩下的录音先识别完：只在内存里，按输入框类型和光标前的文字认回，
                                 给「恢复语音」按钮用
    KeyboardNotice.swift         空闲时该不该提示：没有完整词库、词库或本地模型有新版；点 × 忽略的版本
  AI/
    ChoiceModel.swift            选词模型协议（测试里换假模型）
    AppleChoiceModel.swift       FoundationModels 引导生成选词（只用端侧模型）
    AppleModelChooser.swift      一次一个请求、新请求取消旧请求、引擎作废的请求立即停下、1.5 秒超时
    LocalModelLoader.swift       本地 GGUF 模型：后台加载、换模型先卸旧的、加载前一刻查内存、
                                 内存压力分级软裁剪/硬卸载，以及冷却后有限次自动恢复
    ProcessMemory.swift          键盘进程用了多少、还能用多少内存，放不放得下模型都在这里判断
    AIController.swift           按 IMESettings.aiMode 接线
  UI/                            UIKit 视图，手动排布，无 SwiftUI（含空闲工具栏快捷设置按钮与二级面板 QuickSettingsPanelView、
                                 更新提示 NoticeBarView）
```

几条和引擎打交道的规则（细节见 `ime_ffi.h` 和各文件的注释）：

- **候选分页**：引擎始终停在第 0 页。候选栏、候选网格往后滚动时用 `candidates(from:count:)`
  （`ime_engine_candidates`，不改引擎状态）取更多候选接在后面，所以空格上屏的总是看到的第一个候选。
- **AI 结果到达的时机**：手指正按着候选、已经往后加载过候选、或者展开了候选网格时，结果先压着，
  等这些结束（或下一次视图变化）再刷新，不把正在看的列表抽走。
- **上文**：一段输入开始时问一次宿主（`documentContextBeforeInput`），之后本地维护。宿主给 nil
  （空输入框）就传 `""`；传 nil 的意思是「沿用引擎记下的、之前输入框里的上屏历史」。
- **个人词库**：在键盘自己的容器里（`Application Support/AIPinyin/user_dict.json`），每段输入结束后
  后台写回。键盘每次出现时调用 `reloadUserDictionaryIfChanged()`：别的宿主里的键盘进程写过就重新读入，
  免得这里下次写盘把那边学到的词盖掉。旁边的 `user_dict.json.bak` 是备份，至多旧一天；文件坏了时另存成
  `user_dict.json.damaged-<毫秒>`（至多 3 份）再从备份恢复，暂时读不了时不写它。要清空只能调用
  `ime_engine_clear_user_dict`，它连同这些一起删。
- **双拼**：只管 26 键，九宫格和英文不受影响。设置（`shuangpin`、`shuangpinScheme`）作为 `pinyin_scheme` 交给引擎，
  引擎（`crates/ime-session/src/shuangpin.rs`）把每两个按键换成一个全拼音节再解码。返回的视图和全拼一样：音节条显示全拼，
  音节的 `start` / `end` 和 `cursorBytePos` 是全拼里的位置；退格删一个按键。个人词库按全拼记，换了方案仍然认得。
  模糊音照常；拼写纠错认的是全拼字母，用双拼时不起作用。键帽上的声母、韵母标注可以在「输入设置」里关掉（`shuangpinHints`，默认打开）。
  - 按键正好也是英文词时，读得成通顺中文的中文在前、英文第二，读不成的英文在前（`home`、`the`）；
    只有一个音节时总是中文在前（`ai` → 爱、AI）。整串都能按双拼读通时，不再猜开头是不是小写的英文：
    「Mac 电脑」先打 `mac` 选词，再打 `dmnc`。
  - 加一种方案：在 `crates/ime-core/src/shuangpin.rs` 里加一张键位表，放进 `SCHEMES`；再在 `IMESettings.ShuangpinScheme`
    里加上它的 id 和名字（`ShuangpinTests` 核对两边一致；Mac 的偏好设置直接读引擎的列表）。
    有韵母在 `;` 上的方案（微软双拼），iPhone 键盘还要加上这个键。
- **上划输入数字和符号**：字母键和九宫格键上划，打出键帽上方的小字。「输入设置」里可以关掉（`swipeUpSymbols`，默认打开）：
  `KeyboardView` 换键位时去掉这些键的 `swipeUpAction`，小字、气泡、触摸和旁白都跟着它变；全拼和英文的字母放大到和系统键盘一样，双拼的字母也放大一些。
  逗号键上划的句号和双拼的韵母标注保留。
- **删除键**：按下删一个字；按住连删，越按越快；按着左滑逐字删，滑回来逐字放回；上滑松开清空，下滑松开撤销最近一次删除
  （旁白里是两个自定操作）。按下时在打拼音的，滑动和清空只动拼音；按住的把拼音删完要停一下，才接着删前面的文字；
  按住时另一根手指按了别的键，连删就停。
  清空，或者一次删掉 10 个字以上，工具栏给「撤销删除」。手势可以在「输入设置」里关掉（`deleteKeyGestures`，默认打开）。
  - 清空只动光标前的文字，一次最多 1000 字。系统只把光标前的一两句给键盘，删完这一段它也不会自己更新，要动一下光标才给前面的：
    `HostEraser` 左移一格，等宿主报告，再移回来，看清了接着删。各种输入框实测的行为写在 `HostEraser` 开头，
    `Tests/Support/PredictingTextHost.swift` 照着模拟，改这里要两边一起看。
  - 原则是不损坏文字：光标一定移回原处，对不上的不猜，宁可不能撤销。撤销只在没有打过别的字、没有移过光标时有效。
- **设置与快捷面板**：App 写 App Group 里的 `settings.json`；键盘空闲工具栏左上角提供两级防误触快捷设置入口（展开键盘内
  `QuickSettingsPanelView`，可直接切换 AI 选词模式、全拼 / 双拼 / 九宫格、候选表情、拼写纠错、按键音与触感反馈，也可点击「打开 AI 拼音」经
  `aipinyin://` URL scheme 跳转到主应用对应页面）。开启「允许完全访问」时键盘直接写回 `settings.json`；App 每次都先重读这个文件再改，
  回到前台、收起键盘时也重读，两边不会互相盖掉。未开启时键盘对 App Group 只读，改过的几项存在键盘容器内的
  `settings_override.json`（`KeyboardSettingsOverride`），读取时盖在 `settings.json` 上面，App 看不到；后来开启了，键盘下次出现时把这几项写给 App。
  两边改了同一项听后改的：App 每改一项就在 `edits` 里给它记一次（怎么打拼音、AI 选词用什么各由几项合成，改一项整组都记），
  键盘存的时候记下当时的次数，次数变了就是 App 后来又改过。不比文件时间，手机改时间也不受影响
  （1.6.0 和更早的版本存的是整份设置，只有读那种旧文件时还比一次）。键盘里选的模型已经没有了（在 App 里删了，或者换了手机），改用 App 选的。
  逐个字段解码：缺字段、读不懂的值只让那一个字段回到默认值（加字段的新版本照样读得懂旧文件）。
- **更新提示**：词库和模型的当前版本号编在 App 里（`LexiconCatalog`、`ModelCatalog`），键盘出现时拿装好的文件比一比，不联网。
  没有输入内容时，工具栏中间按「更新提示 → 联想词 → 状态文字」的顺序只显示一样；一开始打字提示就让开。
  点提示跳到 App 里能更新的那一页（要「允许完全访问」；没开就提示从主屏幕打开），点 × 不再提示这一版，出了更新的版本再提示。
  没有词库、只有基础词库时的提示没有 ×。本地模型的更新只在 AI 选词用的是本地模型时提示。
  App 正在下载的更新不提示：下载期间目标文件旁边有一个空的 `<文件名>.downloading`（`DownloadMarker`，超过 24 小时作废）。

## 宿主 App 的结构

```
App/
  AIPinyinApp.swift / AppDelegate.swift / AppModel.swift   入口、后台下载唤起、组件接线
  Assets.xcassets                AppIcon（浅色、深色、着色三套）
  PrivacyInfo.xcprivacy          App 的隐私清单
  Core/                          不依赖界面的逻辑，编进单元测试
    SettingsStore.swift          App 里改设置的唯一入口：先重读 App Group 里的设置，改完立刻写回
    ModelDownloadManager.swift   下载状态机（开始 / 进度 / 暂停 / 继续 / 失败 / 校验 / 取消 / 删除）
    BackgroundDownloadTransport.swift   后台 URLSession 通道（续传数据、退到后台或被杀后继续）
    DownloadTypes.swift          状态、事件、传输层协议、空间检查、选中模型的规则
    DownloadMirror.swift         镜像站的地址，下载前挑一个能用的（Mac 版也编译这个文件）
    SimulatedTransport.swift     调试用假通道（仅 DEBUG）
    AppleModelStatus.swift / KeyboardInstallMonitor.swift / NetworkMonitor.swift / VoiceInputStatus.swift
  Licenses/                      「关于 › 协议全文」里的协议文本
  Views/                         五个页面（首页、AI 选词、语音输入、输入设置、关于），加上 UI 测试用的宿主 HostTestView（仅 DEBUG）
```

- **模型文件落地**：后台会话下完先放进 App 自己的暂存目录（`<id>.download`）→ 校验字节数与 `ModelCatalog` 一致 →
  改名为 `<id>.verify`，在后台线程上核对 SHA-256（记在 `ModelCatalog` 里；这段时间界面显示
  「正在校验文件」，并用 `UIApplication` 的后台任务向系统要一段运行时间，免得 App 被后台下载唤醒后没核对完就被挂起）→
  挪到 `Models/<文件名>.part` → 改名为 `Models/<文件名>`。键盘只认最后这个名字，所以读不到半成品。
  换过文件的模型（见「本地模型文件」）：新版装好之前继续用已下载的旧版，装好后删掉旧版。
  传输层迟到或重复的完成事件、下一次下载完成都只碰 `<id>.download`，碰不到正在核对的文件；
  核对期间取消或删除时文件随即删掉，那次核对的结果回来后只丢掉结果，不再碰这个路径（那里可能已是重新下载的文件）。
  `Models` 目录和暂存目录都排除备份。启动时清掉 `Models` 里遗留的 `.part`；暂存目录里留下的 `<id>.download` /
  `<id>.verify`（核对到一半进程被杀，或者完成事件还没交到管理器手里 App 就退出了）：模型已经装好的直接删掉，
  否则重新核对大小和 SHA-256，通过就装上，不通过就删掉。已经在 `Models` 里的文件启动时只看大小，不再算哈希。
  调试用的假下载通道写的是空数据，用它时只核对大小。
- **用什么网络下载**：只用 Wi‑Fi，除非用户答应用别的。蜂窝网络、个人热点（系统的 expensive）和低数据模式（constrained）都要先问，
  三处下载（词库、选词模型、语音模型）一样；词库只在 Wi‑Fi 上自动下载。
  - 答应过哪几种（`MeteredNetwork`）写在每个请求上，不写在会话配置里：一条后台会话里两种下载都有。中途换到没答应过的网络，
    系统停下来等，不报错；界面写「等待 Wi‑Fi」，可以点「用流量继续」。一次答应只管这一次下载，暂停、失败以后再开始重新问。
    问的时候写的是还剩多少（`remainingBytes(of:)`），答应的也就是这么多，跟着进度减少（`Permission`）。进度丢了、要重新下的比它多出整个文件的 5% 以上，
    这次答应就作废，停着等，按现在的大小重新问。换下载源、原来的镜像不能用、系统没给续传数据、服务器不认续传都走这一条（`networks(for:remaining:)`）；
    临时链接过期、传输层自己从头重下的，App 可能没开着，由传输层定：已经下过一部分就只用 Wi‑Fi。
  - 续传的任务照着续传数据里记的请求来，不看新的设置，所以每次都按这次的答应改写（`ResumeInfo.startingFromOriginalURL`）。
    改用流量是先停下来拿到续传数据，再重新开始。
  - 任务的 `taskDescription` 是 `<id>#<答应过的网络>`，重新打开 App 时据此认回来。没有 `#` 的是 1.6.0 和更早的版本开始的，
    那时没有限制也没有记，打开 App 时换成只用 Wi‑Fi 的，从断点接着下。
  - 模拟器没有蜂窝网络。看系统有没有照办，查 `nsurlsessiond` 的日志：连接上写着 `prohibit expensive, prohibit constrained`。
- **失败以后**：整个下完、大小或内容却不对的地址记在暂存目录的 `<id>.bad` 里，用户点「重试」时排到最后；词库自动下载不再用它，哪怕另一个镜像连不上，所以不会每次打开 App 都整包重下。
  4xx 的只在这次运行里记着。都不影响用户点「重试」，点「放弃」或下成以后清掉。划掉 App 时系统中止的下载，重新打开后续传数据才送到，存下来接着下。
- **下载源**（设置项 `downloadSource`，默认原站）：词库、语言模型、选词模型和语音模型都可以改从镜像站下载。
  首页（词库没装好时）、「AI 选词」和「语音输入」里的「下载源」改的是同一个设置；Mac 版在偏好设置的「AI 选词」和「词库与关于」里。
  地址在 `App/Core/DownloadMirror.swift`：
  - Hugging Face 上的文件用魔搭社区（ModelScope）的同一份，大小和 SHA-256 都与目录里登记的一致；
    GitHub 上的文件经加速站 gh-proxy.org 转发，备用 ghproxy.net。没用 hf-mirror.com：它现在只会跳回 huggingface.co。
  - 从镜像站下载前先要一个字节，挑第一个大小对得上的。不能省：后台会话连不上时只会一直重试、不报错，界面会停在 0。
  - 换源时，正在下的马上从新的源重新下。续传只能回到原来的地址，所以换源后从头下，换回来还能接着原来的进度。
  - 换词库或模型文件时要保证新文件也有镜像（`DownloadSourceTests.testEveryDownloadHasAMirror` 会检查）。加速站是别人办的公益服务，
    说停就停，发版前用 `TEST_RUNNER_IME_CHECK_MIRRORS=1` 跑一遍 `DownloadSourceTests.testMirrorsAreUpNow`，联网查每个镜像还能不能用。
- **键盘是否已添加**：读系统的 `AppleKeyboards` 列表（iOS 只提供「已添加」，看不出「正在使用」，
  也看不出「允许完全访问」是否开启，首页的文案按这个事实写）。
- **调试开关**（仅 DEBUG）：启动参数 `-simulateDownloads` 用假通道下载（不联网）。这时模型目录和暂存目录都换成
  App 自己临时目录里的 `tmp/SimulatedDownloads/{Models,Staging}`，不碰 App Group：假模型键盘、真机评测和以后的正常启动
  都看不到，App Group 里真正下载好的模型在这个模式下也显示为没下载。设置用的是真的那份：
  还没选本地模型时，假模型下完照样会被选中；以后正常启动时，如果 App Group 里没有这个模型，本地模型那条路
  只按词频选词，要在「AI 选词」页里点一次「使用」（App Group 里有同名的真模型时则照常可用）。
  在这个模式下删掉选中的假模型，也会改掉真设置里的选择；
  环境变量 `SIM_DOWNLOAD_SECONDS`、`SIM_DOWNLOAD_FAIL=<模型 id>`、`SIM_DOWNLOAD_SHORT=<模型 id>`、
  `SIM_EXPENSIVE=1`（按蜂窝网络处理）、`SIM_EXPENSIVE_AFTER=<秒>`（先是 Wi‑Fi，过几秒换成蜂窝网络）、`SIM_CONSTRAINED=1`（低数据模式）、`SIM_FREE_BYTES=<字节>`（假装剩余空间）、`SIM_EARLIER_MODEL=1`（先放好旧版模型文件，用来走一遍更新）、
  `SIM_APPLE_MODEL=<状态>`（假装 Apple 端侧模型是 `deviceNotEligible`、`appleIntelligenceNotEnabled`、`modelNotReady` 或 `available`）。
  启动参数 `-hostTest` 显示键盘冒烟测试用的宿主（几个类型不同的输入框），由 `HostTestSetup` 准备设置，见「测试」。

## AI 选词的三种方式

`IMESettings.aiMode`，在 App 的「AI 选词」页里选：

| 模式 | 谁来选 | 说明 |
| --- | --- | --- |
| `apple`（默认） | Apple 端侧模型（FoundationModels） | 引擎把上文、拼音、候选交给宿主（`onChoiceRequest`），`AppleModelChooser` 去问模型、交回答案；不占键盘内存，只在支持 Apple Intelligence 的设备上可用。只用 `SystemLanguageModel.default`，不走 Private Cloud Compute |
| `local` | 本地 GGUF 模型（llama.cpp，在键盘进程内） | App 里下载模型，键盘首帧之后在后台队列加载（mmap，权重不算进键盘内存），引擎自己打分 |
| `off` | 只用规则重排 | |

规则重排始终开着、同步完成；模型的结果异步到达。引擎里两种后端都装上时只用本地模型，所以 `AIController`
在 Apple 和关闭模式下会把引擎里的本地模型卸掉（哪怕加载器记的状态是加载失败）。

**本地模型的内存**：键盘扩展用的内存有上限，超过就会被系统杀掉。iPhone 16 Pro Max 是 177 MB，其他机型苹果没有公布。
用到上限的 80%，系统先发一次 critical 警告（实测 141.6 / 177 MB），这时只能把模型卸掉。所以：

- **加载之前先算一遍**：带着模型打字时的总用量会超过上限的 80% 就不加载，工具栏显示「内存不足」（`ProcessMemory.hasRoom`，
  在加载队列上、已有的模型先卸掉之后量）。上限 = 已用 + `os_proc_available_memory()`，总用量按 `ModelCatalog` 里真机实测的 `residentMiB`；
  键盘自己现在用得比平时多时，多的也算上。没加载的，之后按键时够了就加载。
- **开始说话时也算一遍**（Apple 的识别）：说话时键盘自己的内存，加上从没加载到整理完一段多用的（`ModelCatalog` 里的 `voicePolishMiB`），
  不超过 80% 才留着模型。放不下就先卸掉，把打字攒下的缓存也还给系统；整理时腾出来的地方够就再加载，不够才改用规则。
  SenseVoice 自己也在键盘进程里，另有一套条件（见「离线语音识别双引擎」）。
- **收到内存警告**：不是 critical、进程还剩 16 MiB 以上，就只裁剪推理上下文、归还空闲堆页，保留模型；否则卸掉。
  卸掉以后过 8 秒，加载条件又满足、还多出 4 MiB，就在下一次字母按键或语音上屏时恢复（同一次键盘显示期间最多 2 次，重新呼出键盘后重新计）。
- 模拟器里键盘扩展没有内存上限（`os_proc_available_memory()` 为 0），`ProcessMemory` 当作不受限，所以模拟器里也能加载、能测。

**词表的内存**：模型的权重走 mmap，不算进键盘内存；算进去的大头是词表。llama.cpp 原来给每个词、每条合并规则各开一个字符串和
一个哈希节点，Qwen 的词表要占 33 MB。`scripts/llama-packed-vocab.patch` 改成所有文字挨着存，只占 8 MB，切词结果逐字节相同，
对用户已经下载的模型文件一样有效。`scripts/build_llama.sh` 准备源码时会套上它；换 llama.cpp 的提交时，补丁要跟着更新。

**内存读数**：App 的「关于 → 本地性能诊断 → 键盘内存」是上次收起键盘时的「已用 · 剩余」，用户反馈「内存不足」时可以请他看这一行。
DEBUG 构建还在键盘工具栏状态行末尾显示「已用 / 上限 MB」。已用是
`phys_footprint`（`ime_phys_footprint()`，系统判定是否超限的那个数），上限 = 已用 + `os_proc_available_memory()`；
模拟器没有上限，只显示已用。

**离线语音识别双引擎**：键盘内语音输入支持两种本地离线引擎，可在主 App「语音输入 › 语音识别方式」自由切换：
- **Apple 系统离线语音（默认）**：优先使用 iOS 26 新一代端到端模型 `SpeechTranscriber`（仅在不支持或未安装时回退 `DictationTranscriber`），关闭 WebRTC 通话级降噪以避免削弱近场字头；免下载、几乎不占键盘内存、边说边出字。
- **本地离线语音模型（SenseVoice-Small Q4_K，按需下载约 182 MB）**：精简版 `SenseVoice.cpp`（MIT）核心位于 `Aux/SenseVoice/`，直接复用 `AIPinyinAux` 内已链接的 `ImeLlama.xcframework`（`ggml`），通过只读 `mmap` 加载权重（洁净文件页不计 `phys_footprint`），去掉 Silero VAD 与冗余 softmax 张量。说话时经由 `VoiceAudioChunker` 以 ≤ 5.5 秒的窗口预览出字；没定稿的话攒到 8 秒就整段重解一次（最长 20 秒），把已经听到下文的句子定下来，最后没说完的留着和后面的话一起重解，所以说多长，收尾都只剩最后一两句。识别结束后立即释放计算图缓冲。边说边整理要用本地模型：点麦克风时剩余内存有 110 MB 就让两个模型一起驻留，不够或没开语音整理时，先让本地模型让出内存。

**离线语音整理 LoRA 适配器**：面向 `Qwen2.5-0.5B-Instruct` 微调的中文语音整理 LoRA 适配器
`Resources/qwen2.5-0.5b-voice-polish-lora.gguf`（Apache-2.0，`r=8` `Q8_0`，`6.66 MiB`）直接打进键盘扩展资源包，
用户在宿主 App 下载好 Qwen2.5 选词底座后自动启用，无需二次下载。推理链为「`VoiceRulePolisher` 预清洗 →
本地模型 + LoRA 整理 → `VoicePolishGuard` + `VoicePolishEditGuard`（仅放行同音/模糊音等长替换及合规删除，拒收后回退 `VoiceRulePolisher`）」。
整理用单独的推理环境，LoRA（`llama_adapter_lora_init`）只挂在它上面，不影响选词打分；固定提示词算过一次就留着，口述结束时全部释放。

**边说边整理**：`VoicePolishUnits` 把识别文字切成 12–40 字的小段，在句末或逗号处断开；中间隔着「不对」「错了」的两句放在同一段里，模型才看得到完整的改口。
说话时，识别器定稿一段，就在后台低优先级整理一段；说完只剩最后两三段要等，从点「说完」算起最多等 3 秒，来不及的段用 `VoiceRulePolisher`。
说完以后等识别收尾：还在出字就一直等，连续 10 秒没有新的文字就用已有的上屏，并提示「部分语音片段未识别」。
每段单独过两道护栏，不通过的只有那一段用规则结果；接成全文以后，上屏前再过一次 `VoicePolishGuard`。
iPhone 16 Pro Max（iOS 27.3.1，2026-12-26）真键盘上放 170 秒录音（约 680 字），全文都由模型整理：

| 识别方式 | 说完到上屏 | 键盘内存峰值 | 离 177 MB 上限至少还有 |
|---|---|---|---|
| Apple 系统离线语音 | 0.6 秒 | 56 MB | 121 MB |
| SenseVoice | 0.9 秒 | 84 MB | 93 MB |

**长口述的转写文字**：面板里的文字只画看得见的那几行（`VoiceInputPanelView` 的 `TranscriptLabel`）。整段画的话，位图和文字一样高，
每次更新还会同时有好几份，说到三分钟时一更新就多占 15 MB。

`project.yml` 的 Release 构建后检查会强制核验 `AIPinyinKeyboard.appex` 内必须包含非空 LoRA 文件；
可复现训练、评测与发布门槛（15/15 PASS，详见 `tools/voice_polish/release/manifest.json`）见 `tools/voice_polish/README.md`。
注意：`VoicePolishEditGuard` 是在第 1 次查看 120 条留出测试集结果后为从机制上阻断跨音篡改与误删而加入的确定性规格护栏（未针对测试集做二次训练）。

## 构建

需要 Xcode 27.2、XcodeGen 和 Rust（`rustup target add aarch64-apple-ios aarch64-apple-ios-sim`）。

### 1. Rust 引擎和词库：`scripts/build-rust.sh`

```sh
cd platforms/ios
scripts/build-rust.sh            # 或 scripts/build-rust.sh --no-llama：不含本地模型
```

脚本做四件事：

1. 校验词库 `data/compiled/merged_lexicon.bin`（AIMELX03；可用环境变量 `IME_LEXICON` 换一个），
   拷到 `Resources/merged_lexicon.bin`。没有编译好的词库时先在仓库根目录运行
   `cargo run --release -p ime-lexicon --bin lexicon-builder`。
2. 生成基础词库 `Resources/fallback_lexicon.bin`（`scripts/build-fallback-lexicon.sh`）。
3. 为 `aarch64-apple-ios` 和 `aarch64-apple-ios-sim` 构建 `ime-ffi`（默认带 `--features llama-dlopen`：引擎不链接 llama，用到时从 `AIPinyinAux` 里找）。
   带 llama 时需要 `third_party/llama/{ios-arm64,ios-arm64-simulator}/lib/libime_llama.a`：
   先在仓库根目录运行 `scripts/build_llama.sh ios ios-sim xcframework`。`scripts/llama-packed-vocab.patch` 改过之后也要重跑，
   比它旧的库这里不收。脚本把 `CARGO_TARGET_DIR` 固定为仓库的 `target/`，
   外面设了别的目录也不会打包到旧库。
4. 打包 `Frameworks/ImeFFI.xcframework`（静态库 + `ime_ffi.h`，模块名 `ImeFFI`）。

产物都不进版本库。改了 Rust 代码、llama 库或词库之后重跑脚本，再构建 Xcode 工程。
头文件变了之后，Xcode 有时报 `ime_ffi.h has been modified since the module file … was built`：
删掉 `build/DerivedData/Build/Intermediates.noindex/SwiftExplicitPrecompiledModules`（和 `build/DerivedData/ModuleCache.noindex`）再构建。
`RustEngine` 创建时核对 `ime_ffi_abi_version()` 与头文件里的 `IME_FFI_ABI_VERSION`。
键盘 target 有一个构建前检查：缺 xcframework（调试构建还有词库）时构建直接失败并说明原因；Release 构建结束前
查一次产物：打进了完整词库、没有基础词库或没有语音整理适配器，都直接失败。

### 词库：首次启动时下载

完整词库（`merged_lexicon.bin`，约 232 MB）由雾凇拼音全量词表（`8105 + base + ext + tencent + others`，其中无注音的 `tencent` 经 `tools/lexicon/rime_encode.py` 按 Rime ScriptEncoder 兼容规则自动注音并结合 ARPA 1-gram 校准权重，以 `SUPPLEMENT_SOURCE_SCALE=0.5` 冻结基线归一化后融合，共约 188 万中文词条 + 2.1 万英文词条）与 Fcitx5 `libime` 100 万统计二元语法（`LGPL-2.1+`）编译而来。雾凇拼音是 GPL-3.0-only，所以 Release 构建不把它打进安装包（`project.yml` 里键盘 target 的 `EXCLUDED_SOURCE_FILE_NAMES`），由 App 在 Wi‑Fi 下自动下载（蜂窝网络或个人热点下先询问，背景见 `ime-ios-research/词库协议调研.md`）：

- **发布包**：`scripts/package-lexicon.sh <版本>` 先校验词库，再用系统的 `compression_tool` 压成 xz（约 45 MB），
  解压回来逐字节比对，写出 `build/lexicon-release/<版本>/manifest.json`，并打印要抄进
  `Shared/LexiconCatalog.swift` 的大小和 SHA-256；同时打一个自成一体的源码包（编译用的全部词表、`data/upstream/` 原始词表、提取与注音脚本 `tools/lexicon/`、编译工具 `crates/ime-lexicon` 的源码、GPL-3.0 与 LGPL-2.1+ 全文），并把它解到临时目录离线重编一遍，核对编出的文件逐字节相同。
  两个文件上传到 GitHub Release（标签 `lexicon-<版本>`，不要设成 Latest，免得盖掉 Windows 版的发布）。
  版本号形如 `2026.11.29`，同一天第二版写 `2026.11.29.2`。当前版本写在 `LexiconCatalog.current`（`lexicon-2026.12.20`）；之前发布过的（`lexicon-2026.12.05`、`2026.11.29.2`、`2026.11.29`、`2026.11.27`、`2026.11.12.2`）保留供老版本用户下载，不要删除。
  注意：发布之前访问过的下载地址，GitHub 会把 404 缓存约一分钟，所以先发布、再装要下载它的构建。
- **App**：`AppModel.ensureLexicon()` 在 App 打开、回到前台及从蜂窝网络切回 Wi‑Fi 时检查：若为 Wi‑Fi（没开低数据模式）且未装好就自动下载（另一条后台 URLSession，`BackgroundDownloadTransport.lexicon`）；其他网络不自动下载，在首页「词库」一栏提示，用户点按钮、确认后用流量下载。下载管理器和本地模型共用（`DownloadManager`）：核对压缩包的大小和 SHA-256，
  后台解压，再核对解压后的大小和 SHA-256，改名成 `App Group/…/Lexicon/merged_lexicon-<版本>.bin`。
  首页的「词库」一栏显示进度、失败原因和重试。新版本装好后删掉旧版本。
- **三元语言模型**：`trigram_lm-<版本>.bin`（压缩包约 26 MB，解压后约 53 MB，来自 Fcitx5 `libime`，LGPL-2.1+），
  发布标签 `trigram-lm-<版本>`。下载、校验和安装都和完整词库走同一条路，装在同一个目录，引擎从词库旁边自动加载；没有它时键盘照常可用。
- **键盘**：`EngineFactory.lexiconSource()` 按「下载的完整词库 → 调试构建自带的完整词库 → 基础词库」找。
  键盘每次出现时再找一次，词库变了（比如刚下完）就丢掉旧引擎、按新词库重建（`InputController.keyboardWillAppear`），
  本地模型跟着重新加载。没有完整词库、或者词库不是当前版本时，键盘空闲时提示去 App 里下载（见「更新提示」）。
- **基础词库**：AOSP 拼音输入法的词库（Apache-2.0，6.5 万词，2009 年的数据，新词较少）由
  `tools/lexicon/aosp_to_rime.py` 转成 `data/fallback/aosp_pinyin.dict.yaml`（来源和校验值见 `data/fallback/README.md`），
  `scripts/build-fallback-lexicon.sh`（`build-rust.sh` 也会调用）编译成 `Resources/fallback_lexicon.bin`（4.4 MB），
  打进所有构建。完整词库下完之前键盘用它，空闲时提示去 App 里下载完整词库。
- **协议全文**：打进安装包的第三方内容（AOSP 词库、Unicode CLDR、llama.cpp、Rust 标准库和依赖库、Qwen2.5 语音整理适配器 Apache-2.0、SenseVoice MIT / FunASR v1.1、Ooura FFT）的协议文本在 `App/Licenses/`，
  「关于」页的「协议全文」里能看。`Rust-LICENSES.txt` 按 `cargo tree -p ime-ffi --features llama-dlopen --target aarch64-apple-ios -e normal`
  和工具链自带的 `share/doc/rust/COPYRIGHT*.html` 写，加了依赖或升级 Rust 要跟着改。
- **调试**：调试构建的键盘自带完整词库，App 不自动下载；但以前下载过（App Group 里有任何版本）就照样自动更新到
  当前版本。启动参数 `-forceLexiconDownload` 强制下载，`-lexiconURL <地址>` 换下载地址（比如本机
  `python3 -m http.server` 起的服务）。跑 UI 测试前清掉模拟器 App Group 里的 Lexicon 目录，免得测试中途联网下载。
- **换词库**：`data/compiled/merged_lexicon.bin` 换了之后，要重新生成 golden 基线（`verify-all.sh` 里的 golden 一步），
  `Tests/Fixtures/update_nihao.json` 这类「状态机完整输出」的 fixture 也可能要重生成（同分的生僻字换了位置）。

### 本地模型文件

默认的 Qwen2.5-0.5B 不用官方的 GGUF，而是用官方权重自己量化（没有再训练）：官方的 `q4_k_m` 有一半以上的权重存成了手机上算得慢的 Q5_0。
量化好以后再裁词表（15.2 万词 → 10.6 万词）：中文、英文、符号和表情全留，去掉的是外语和代码。留不留只看词里是什么字，不靠名单；
一段话用到的词都留着，切法就和没裁过一样，所以选词和语音整理的结果不变。
做法、原因和实测数字写在 `scripts/package-local-model.sh`、`scripts/finish-local-model.py` 和 `Shared/ModelCatalog.swift` 的注释里。

- **发布包**：`scripts/package-local-model.sh <版本>` 核对官方权重的 SHA-256，转换、量化、裁词表、在文件头里写明来源和改动，写出
  `build/local-model-release/<版本>/`，并打印要抄进 `Shared/ModelCatalog.swift` 的字段。同样的输入每次得到逐字节相同的文件。
  模型文件和协议全文上传到 GitHub Release（标签 `model-qwen2.5-0.5b-<版本>`，不要设成 Latest）。
  旧版本要保留，已经发布的 App 还在下载它们。先发布、再装要下载它的构建。
- **换文件**：id 和文件名都跟着版本换，旧的记进 `earlierFiles`。已下载旧版的用户继续用旧版，App 里显示「有新版」，键盘空闲时也会提示，点「更新」下完新版后旧版才删；
  设置里存的旧 id 读取时自动换成新的。

### 2. Xcode 工程

模拟器构建不需要签名团队：`CODE_SIGN_IDENTITY=-` 会把 App Group 权限写进模拟器二进制
（`CODE_SIGNING_ALLOWED=NO` 则不会，App Group 就拿不到）。xcframework 只有 arm64，模拟器构建排除了 x86_64。

```sh
xcodegen generate
xcodebuild -project AIPinyin.xcodeproj -scheme AIPinyin \
  -destination 'platform=iOS Simulator,name=iPhone 18 Pro' \
  -derivedDataPath build/DerivedData CODE_SIGN_IDENTITY=- build
```

装到模拟器：

```sh
xcrun simctl boot 'iPhone 18 Pro'
xcrun simctl install 'iPhone 18 Pro' build/DerivedData/Build/Products/Debug-iphonesimulator/AIPinyin.app
```

## 在模拟器里启用键盘（脚本）

```sh
scripts/enable-keyboard.sh 'iPhone 18 Pro'
```

脚本直接写模拟器的偏好，省掉 设置 → 通用 → 键盘 → 添加新键盘 的手动步骤：

- `defaults write -g AppleKeyboards`：已启用键盘列表，第三方键盘写扩展的 bundle id `com.zengji.aipinyin.keyboard`；
- `com.apple.keyboard.preferences KeyboardsCurrentAndNext`：把 AI 拼音设为当前键盘；
- `AutomaticMinimizationEnabled = false`：模拟器认为接着硬件键盘时会把软键盘收成小条（画在屏幕外），关掉它；
- 最后重启模拟器。

在 iPhone 18 Pro 和一台新开的 iPhone 17e 上验证过：装好 App、跑脚本，键盘就是当前键盘，不用点任何东西。
中英文打字、完整词库和端侧 AI 选词无需开启「允许完全访问」即可使用；开启后额外解锁键盘内离线语音输入、按键音与触感反馈，以及从快捷面板跳转回主应用和同步开关。

## 测试

先跑过 `scripts/build-rust.sh`：单元测试里的真引擎测试从源码目录读 `Resources/merged_lexicon.bin`
（模拟器看得到 Mac 的文件系统），没有词库就跳过。

```sh
# 单元测试（模拟器上跑，不需要启用键盘）
TEST_RUNNER_IME_LLM_TEST_MODEL=/path/to/qwen2.5-0.5b-instruct-ime-2026.12.26.gguf \
xcodebuild -project AIPinyin.xcodeproj -scheme AIPinyin \
  -destination 'platform=iOS Simulator,name=iPhone 18 Pro' \
  -derivedDataPath build/DerivedData CODE_SIGN_IDENTITY=- \
  -only-testing:AIPinyinTests test

# 冒烟测试（先跑 enable-keyboard.sh），截图写到 build/screenshots/
TEST_RUNNER_SCREENSHOT_DIR=$PWD/build/screenshots \
TEST_RUNNER_HOST_TEST_MODEL=/path/to/qwen2.5-0.5b-instruct-ime-2026.12.26.gguf \
xcodebuild -project AIPinyin.xcodeproj -scheme AIPinyin \
  -destination 'platform=iOS Simulator,name=iPhone 18 Pro' \
  -derivedDataPath build/DerivedData CODE_SIGN_IDENTITY=- \
  -only-testing:AIPinyinUITests test
```

`TEST_RUNNER_` 前缀的环境变量由 xcodebuild 去掉前缀后交给测试进程：

| 变量 | 用在哪 | 没有设置时 |
| --- | --- | --- |
| `TEST_RUNNER_IME_LLM_TEST_MODEL` | `RustEngineAITests` 的本地模型测试：经 `LocalModelLoader` 加载 GGUF，在「我对天发誓这是我的」后打 shiyan，模型把「誓言」排到首位；再模拟内存警告卸载 | 这条测试跳过 |
| `TEST_RUNNER_HOST_TEST_MODEL`（可选 `TEST_RUNNER_HOST_TEST_MODEL_ID`，默认 Qwen2.5） | `KeyboardSmokeTests.testLocalModelPicksByContext`：`HostTestSetup` 把模型拷进 App Group 的模型目录、选中它，键盘真的在扩展进程里加载；`ShuangpinUITests` 里的同名测试用双拼再试一次 | 这两条测试跳过 |
| `TEST_RUNNER_HOST_TEST_EARLIER_MODEL` | 键盘的更新提示（`testUpdateNoticeComesBeforePredictions`、`testUpdateNoticeOpensAIPage`）：旧版模型文件的路径，比如官方的 `qwen2.5-0.5b-instruct-q4_k_m.gguf` | 这两条测试跳过 |
| `TEST_RUNNER_SCREENSHOT_DIR` | UI 测试的截图目录 | 不写截图 |

单元测试里和引擎有关的部分：

- `RustEngineTests`：真引擎的按键、选词、音节、分页（`candidates(from:count:)` 不翻页、加载更多后空格上屏首选）、
  设置、上文、个人词库存取和跨引擎重新读入、按键耗时；
- `RustEngineAITests`：真引擎上的 AI。宿主选词那条路把 Apple 模型换成 `FakeChoiceModel`
  （请求、作答、重排、作废通知、上屏后选词器立即停下、浏览候选时压着的结果），本地模型那条路用上面的 GGUF；
- `ShuangpinTests`：双拼的设置与引擎的方案表一致、打字与退格、键帽标注（各种宽度下都放得下）、快捷面板；
- `HostEraserTests` / `DeleteKeyTests` / `DeleteGestureTests`：删除键。宿主用 `PredictingTextHost` 模拟，按实测的行为给前文、预测、迟报；
  其中一条用 300 组随机的文字、宿主和手势核对文字从不损坏；
- `InputControllerTests` / `MockEngineTests` / `AIWiringTests` / `AppleModelChooserTests`：按键规则、假引擎、
  AI 接线（换模型、加载失败、模式切换都不留模型）、选词调度，用记录型假引擎和假模型，不依赖词库。

UI 测试里，宿主 App 以 `-hostTest` 启动时 `HostTestSetup` 先把设置写成已知状态：`HOST_TEST_AI_MODE=off|apple|local`
选 AI 方式，`HOST_TEST_SWIPE_UP_SYMBOLS=0` 关掉上划输入，`HOST_TEST_SHUANGPIN=1` 用小鹤双拼，`HOST_TEST_SHUANGPIN_HINTS=0` 不标双拼键位，
`HOST_TEST_DELETE_GESTURES=0` 关掉删除键手势，`HOST_TEST_MODEL` / `HOST_TEST_MODEL_ID` 放入并选中模型，
`HOST_TEST_TEXT` 给输入框预填上文。

- `KeyboardSmokeTests`（22 条）：聚焦输入框后键盘出现、键高不被压矮；打 nihao 点首选得到「你好」；输入中按逗号先上屏整句再插「，」；
  退格；切英文直接上屏字母；数字页、符号页；点音节进入单音节选词；在点的音节上选字后回到整句、再点这个音节按退格撤销选字；
  点选输错的音节（如 nei）后按键输入（mei）直接删除原音节并在原处改写；展开候选网格；打 ok 有 👌 🆗；收起键盘再点输入框；上文「宪法保障公民的合法」下
  quanli 的首选是带 AI 标记的「权利」（规则重排）；本地模型在键盘进程里加载并把「誓言」提到首位；深色模式；横屏；
  网址输入框从英文开始；关掉上划输入后键帽只剩字母，在键上往上划一点打出的还是这个键；删除键的清空、撤销、左滑，以及关掉手势。
- **触屏的音节选字与改写**（`KeySession::touch_syllable_editing`，iOS 打开、Windows 关闭）：点选某个音节时该音节与右侧对应的整句预览字同步标蓝，直接按字母键会删除被选中的音节并在原处改写新拼音（改写出的单音节或多音节及对应预览字持续标蓝，候选保持整句）；在点的音节上选完字回到整句，
  不自动跳到别的音节，首选是按这次选字重新排过的整句（有 AI 时带 ✦）；选到句尾且整句都已选定才直接上屏。
  重新排的时候，选定的字可以和旁边的字组成词（选「誓」就能出「誓言」），没动过的字尽量不变（`crates/ime-core/src/decoder/pins.rs`）。
  点着已选定的音节按退格，撤销那里的选字。在候选栏里选前缀词（「他的名字」）仍是逐段选词：接着选剩下的部分。
- `AppWalkthroughTests`（17 条）：宿主 App 逐屏截图（`build/screenshots/app/`）、下载暂停 / 继续 / 完成 / 删除、换成新版模型文件、换下载源、
  失败、大小不符、蜂窝网络和低数据模式提醒、等待 Wi‑Fi 后改用流量、空间不足、系统菜单是中文、上划输入的开关，首页试打字框里键盘照常工作，以及 App 和键盘快捷面板轮流改设置、互不盖掉。

- `ShuangpinUITests`（3 条）：在快捷面板和「输入设置」里切换双拼，关掉键位标注，打字、退格、点音节改写、中英切换、切回全拼，本地模型按上文选词。

XCUITest 能直接看到键盘扩展里的键（`app.keys["q"]`、`app.buttons["你好"]`），靠的是键和候选的无障碍标签。
截图（浅色 / 深色，空闲 / 输入中，数字页、符号页、候选网格、音节选词、AI 标记、本地模型、横屏）在 `build/screenshots/`。

## 真机评测（`AIPinyinDeviceEval`）

单独的 scheme，平时的测试不跑它。测试包挂在宿主 App 里运行：能读 App Group 里下载好的模型，
词库取自（调试构建的）App 包里的键盘扩展，用例是仓库的 `data/eval/*.tsv`（构建时拷进测试包）。
用真引擎、真模型逐个字母输入，量首选准确率、最后一键之后等 AI 的时间、逐键耗时和进程内存。

```sh
# 手机连上、解锁；第一次要在 App 里下载一个模型，或者加 TEST_RUNNER_DEVICE_EVAL_DOWNLOAD=1 让评测自己下（每个 330–400 MB）
xcodebuild -project AIPinyin.xcodeproj -scheme AIPinyinDeviceEval \
  -destination 'platform=iOS,id=<UDID>' -allowProvisioningUpdates test

# 模拟器上也能跑（Apple 端侧模型那两项会跳过），模型直接从 Mac 上拷进 App Group
TEST_RUNNER_DEVICE_EVAL_MODEL=/path/a.gguf:/path/b.gguf \
xcodebuild -project AIPinyin.xcodeproj -scheme AIPinyinDeviceEval \
  -destination 'platform=iOS Simulator,name=iPhone 18 Pro' \
  -derivedDataPath build/DerivedData CODE_SIGN_IDENTITY=- test
```

| 测试 | 内容 |
| --- | --- |
| `testA_RulesOnly` | 只有规则重排，各组用例的基线和逐键耗时 |
| `testB_LocalModels` | 每个已下载的目录模型各跑一遍（第一次见到每条用例，没有个人记忆）；记录加载时间和进程内存（几个模型在同一个进程里先后加载，第一个之后的内存增量不准，见下文） |
| `testC_AppleModel` | Apple 端侧模型经 `AppleModelChooser`（和键盘里一样带 120ms 防抖）。选词器一个答案也没交回时判失败，某一组用例每一条都等到了引擎的宿主选词时限（4 秒）时也判失败，见下文 |
| `testD_AppleMemoryPolicies` | 会话模拟：`chooser_memory` 取 blocked / contested / always / taught 时，个人记忆形成之后的准确率、换一批上文时的准确率、习惯词压力测试、教会的词测试、反向检验。每个引擎的 `AIController` 留到这种取值测完，每个引擎各数一份选词往来；和 `testC` 一样判失败。用来核对 Apple 那条路的默认策略（现在是 taught：用户主动改选过的词不让模型换掉，空格接受的习惯照样问模型；模拟和 2026-11-12 真机结果见 `crates/ime-ai/src/lib.rs` 的 `ChooserMemoryPolicy`）。`DEVICE_EVAL_POLICIES=taught,contested` 只量其中几种：Apple 模型每次要 0.4 秒多，四种一起跑约 26 分钟 |
| `testE_LocalModelSession` | 本地模型的会话模拟（个人记忆作先验）：同上五项，与 Mac 上 `ffi_session` 的 `--rounds`、`--skew 8`、`--teach 5`、`--teach 3`（反向检验）一一对应 |
| `testF_ChooserGuardCatchesASilentChooser`、`testG_TeachResultKeepsReversalRowsApart` | 评测本身的自检，不需要模型，模拟器上也跑：用假模型确认上面的护栏认得出一个答案也不交回的选词器（包括 `AIController` 提前释放、请求没人接），以及反向行的分组 |

`testC`、`testD` 的护栏：在 `AIController` 接好的两头（`engine.onChoiceRequest` 和 `AppleModelChooser.deliver`）
数选词请求、选词器交回的次数和其中真正给了答案的次数（写进报告的 notes）。一次运行（一个引擎配一个 `AIController`）
一个答案也没拿到就判失败：这时的数字只是规则和个人记忆的成绩。只看等待时间认不全：请求没人接时，
引擎在宿主选词时限（4 秒）一到就让 `aiPending` 转为假，每条只等 4 秒，碰不到评测自己的 6 秒时限；
模型一直出错时选词器当场交回空答案，根本不用等。另一项按引擎的 4 秒时限查：某一组结果每一条都等到了它，
说明那一组里选词器一次也没在时限内交回。

教会的词测试（`habit_neutral_cases.tsv`：44 组，每组同一个目标词、5 个中性上文）按每组第 1 次的结果分开报告。
第 1 次首选不对、用户点选了目标的组才算教过，报其中换上文第 1 次仍在首位的组数，和其余 4 次全在首位
（中途没再纠正，只教了一次）的组数；第 1 次本来就对的组用户只按了空格，没有教过，单列它们其余各次的结果；
所有组其余各次的合计（以前报的那个数）标为旧口径，只作对照。其余各次首选不对时评测照样点选目标，
会话和真实使用一样，所以旧口径里混着教了两三次之后的结果和没教过的组。

反向检验（`habit_reversal_cases.tsv`：同样 44 个拼音，每组 3 次）看的是反方向：记忆太强也不行。
前 2 次和教会的词一样，在两个中性上文里教一个词、换上文再看一次；第 3 次换成同音的另一个词，
上文取这个词在 `alternating_cases.tsv` 里第一次出现的那一句，明确指向它。目标和第 1 次不同的这一条是反向行，
不算进任何「仍在首位」的数，按所在组教过没教过分开报它是不是首选（与 `ffi_session --teach 3` 那一行里的「反向行」相同）。
教会的词只量一面，记忆越强分数越高；教过的组里教的词保持得住、上文明确要另一个词时又选得回来，分工才算对。
两个用例文件都由 `tools/eval/gen_habit_cases.py` 生成。

结果打印在测试日志里，也写进 App 容器的 `Library/Caches/DeviceEval/*.json`（同时作为测试附件保留），真机上用
`xcrun devicectl device copy from --device <UDID> --domain-type appDataContainer --domain-identifier com.zengji.aipinyin --source Library/Caches/DeviceEval --destination <目录>` 取回。
可选变量（加 `TEST_RUNNER_` 前缀）：`DEVICE_EVAL_DOWNLOAD=1`、`DEVICE_EVAL_MODEL=<路径[:路径…]>`、`DEVICE_EVAL_ROUNDS=<n>`（默认 3）、
`DEVICE_EVAL_SESSION_MODEL=<ModelCatalog 的 id>`（`testE` 用哪个模型，默认 Qwen2.5）。

评测进程（宿主 App）里的内存读数要看清是怎么量的。`testB` 在同一个进程里按 `ModelCatalog` 的顺序先后加载
两个模型（先 Qwen2.5、后 Qwen3），第二个模型的「加载前」紧接在第一个引擎卸载模型之后读，它的增量是失真的：
2026-11-11 的 `testB` 里 Qwen2.5 +47 MiB、Qwen3 只 +49 MiB，这两个增量不能互相比较。各自在单独的进程里量就看得出差别：
`testE` 用 `-only-testing` 单独跑、读数时同时留着 3 个装着模型的引擎（反向检验的第 4 个引擎在读数之后才建），
Qwen2.5 177.3 MiB、Qwen3 249.3 MiB，每个实例相差约 24 MiB，与键盘里（加载后 59 / 80 MB，打过分之后 67 / 92 MB）
和 Mac 上普通进程里（加载后 55.3 / 80.4 MiB）的差距一致，也和两者 KV 缓存的差相当（上下文 256 个 token，每个 token 12 KiB 对 112 KiB）。
键盘扩展是另一个进程，有自己的 177 MB 上限，它的实际占用用 UI 测试 `KeyboardMemoryTests` 量，
它从调试构建的键盘工具栏状态行读「已用/上限MB」。前提：模型已经在 App Group 里（跑过一次上面的评测即可），
手机上已添加「AI 拼音」键盘，并在任意输入框里用地球键切换到过它：

```sh
TEST_RUNNER_KEYBOARD_MEMORY_MODEL=qwen3-0.6b-q4km \
xcodebuild -project AIPinyin.xcodeproj -scheme AIPinyin -destination 'platform=iOS,id=<UDID>' \
  -allowProvisioningUpdates test "-only-testing:AIPinyinUITests/KeyboardMemoryTests"
```

2026-11-11 在 iPhone 16 Pro Max（iOS 27.2）上的结果，键盘上限 177 MB：

| 模型 | 加载后 | 打过分之后 | 第一次见到的中文用例（389 条） | 习惯词测试（63） | 教会的词：换个上文仍在首位 | 反向检验：另一个词仍能选对 |
| --- | --- | --- | --- | --- | --- | --- |
| Qwen2.5-0.5B（推荐） | 55 MB | 67 MB | 373 | 58 | 29/37 | 33/37 |
| Qwen3-0.6B | 80 MB | 93 MB | 377 | 54 | 25/34 | 30/34 |

表里都是 2026-11-12 用最终版本在手机上重测的数（11-11 的内存读数是 59→67、80→92 MB）。后两列只算第 1 次确实经过改选的组，
这两列和会话、习惯词的结果都与 Mac 逐项相同。
Qwen2.5 一行用的是官方文件。换成自己量化的文件后（2026-12-23，同一台手机的键盘里自动打 20 句，每 0.16 秒按一个键），
打完字等 AI 的时间中位从 253 毫秒降到 150 毫秒，内存峰值不变。

2026-12-26 把词表存紧、又裁小了模型文件的词表。在 iPhone 16 Pro Max（iOS 27.3.1）的键盘里照同一套动作量了总内存（MB，每 10 毫秒取一次样，记最高值）：
全键盘和九宫格各打 24 句（Qwen3 各 10 句），再放一段录音，边说边整理（Qwen2.5 放 60 秒，Qwen3 放 25 秒），然后接着打字。最后一列另外量：从头连着打 130 句（Qwen3 约 110 句）。

| | 加载前 | 加载后 | 全键盘打字 | 九宫格打字 | 边说边整理 | 说完再打字 | 连着打 130 句 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Qwen2.5，1.5.0 | 10 | 54 | 75 | 77 | 90 | 79 | |
| Qwen2.5，只换 App，模型文件还是 2026.12.23 | 9 | 29 | 50 | 53 | 63 | 54 | 55 |
| Qwen2.5，再换成 2026.12.26 的文件 | 9 | 23 | 42 | 45 | 60 | 49 | 47 |
| Qwen3，1.5.0 | 9 | 77 | 94 | 96 | 125 | 100 | |
| Qwen3，现在 | 10 | 52 | 70 | 72 | 100 | 76 | 77 |
| 关掉 AI 选词，也不整理 | 10 | — | 22 | 25 | 34 | 31 | 27 |

三种情况下首选逐句相同，语音上屏的文字逐字相同；打完字等 AI 的时间中位没有变（全键盘 54 → 53 毫秒，九宫格 112 → 109 毫秒）。
打字越多，界面攒下的缓存越多，约 130 句以后不再涨。`ModelCatalog` 的 `residentMiB` 和 `ProcessMemory.keyboardBytes` 取最后一列（Qwen3 多留 1 MB）。
`voicePolishMiB` 是没加载过模型、只开语音时，整理比不整理多用的（27 / 30 / 70 MB），各多留 1–2 MB；
`ProcessMemory.speakingBytes` 是「边说边整理」那一列减去它以后最高的。

键盘先占住一部分内存，可以在同一台手机上模拟上限更低的手机（测试用的代码不在项目里）。每一轮键盘都没有被关掉，也没有用到 80%：

| 模拟的上限 | 打字 | 说话（Apple 的识别） |
| --- | --- | --- |
| 77 MB，2026.12.26 的文件 | 47 MB；展开候选、符号面板、快捷设置也不超过 47 MB | 模型留着，170 秒录音最高 56 MB |
| 77 MB，2026.12.23 的文件 | 47 MB | 先卸掉，整理时再加载，60 秒录音最高 48 MB |
| 66 MB，2026.12.26 的文件 | 41 MB | 先卸掉，整理改用规则，说完接着打字时再加载 |
| 60 MB，2026.12.26 的文件 | 41 MB | 先卸掉，整理改用规则，说完接着打字时再加载 |
| 50 MB，2026.12.26 的文件 | 不加载，约 20 MB | 整理改用规则 |
| 77 MB，Qwen3 | 不加载，约 20 MB | |

UI 测试报「Timed out while enabling automation mode」时，在手机的 设置 → 开发者 里打开「启用 UI 自动化」，解锁后再跑。

## 发版前

- **版本号**：`project.yml` 的 `MARKETING_VERSION` 和 `CURRENT_PROJECT_VERSION`。
- **测试**：单元测试和三组 UI 测试都过（见「测试」）；镜像站联网查一遍（`TEST_RUNNER_IME_CHECK_MIRRORS=1`，见「下载源」）。
- **下载的文件**：词库、语言模型、模型文件已经发布，大小和 SHA-256 与 `LexiconCatalog`、`ModelCatalog` 里写的一致。
- **隐私清单**：`App/`、`Keyboard/`、`Aux/` 各有一份 `PrivacyInfo.xcprivacy`。不追踪、不收集数据。
  App 声明了 UserDefaults（读 `AppleKeyboards`，CA92.1）、磁盘空间（下载前检查并告诉用户，E174.1、85F4.1）和文件时间戳（C617.1）；
  键盘和 Aux 声明了文件时间戳（C617.1）和系统启动时间（量时间间隔，35F9.1）。用在哪里写在各自的注释里。
  依据是链接后可执行文件引用的符号（`nm -u`）；换了 Rust、llama 或系统 API 的用法要重新检查。
- **联网说明**：改了下载的内容、时机或地址，「关于」页、仓库根目录的 README 和线上的隐私政策要一起改。
- **归档和上传**：Release 归档后检查包里没有 `merged_lexicon.bin`，用 Xcode 的 Organizer 上传。

## 已知情况

- **键盘高度**：iOS 27 不理会挂在键盘根视图自己身上的高度约束（2026-11-12 试过 9 种做法，高度都停在系统默认的
  216pt，真机 224pt，比系统键盘矮约 45pt），但会按子视图的约束算出键盘该多高（仓输入法也是让内容撑出高度）。
  所以根视图里放了一个隐形视图，高度约束挂在它身上（`KeyboardRootView.updateHeight`）：顶部 50pt（横屏 40pt），
  加四行键，行高和系统键盘一样，竖屏 54pt（宽 414pt 以上的大屏手机 56pt），横屏 40pt。竖屏总高 266pt（大屏 274pt），
  比系统键盘高 8pt 左右，多出来的是拼音条。`KeyboardSmokeTests` 的 testTypingFlow、testLandscape 会检查键高，
  iPhone 18 Pro 和 18 Pro Max 模拟器上量过。
- **Apple 端侧模型**：这台 Mac 的模拟器报告不可用（deviceNotEligible），模拟器里走不到真实调用；
  工具栏会显示「Apple 端侧模型不可用，按词频选词」。调度逻辑（取消、超时、无效答案、引擎作废）都用假模型测过，
  宿主选词的整条链路用真引擎测过。
- **个人词库是整份文件覆盖**：两个键盘进程不会合并各自学到的词，靠的是键盘出现时重新读入。
  已经在显示中的键盘若在别的进程写盘之后才上屏，那边的新词仍会被盖掉；输入进行到一半时重新读入会丢掉这段输入里
  还没写盘的学习。
- **本地模型卸载后内存不回到加载前**：Mac 上实测卸载后 phys_footprint 仍比基线高十几到四十多 MiB（见 `ime_ffi.h`），
  真机上换模型时可能因此过不了加载门槛，工具栏会如实显示「内存不足」，下次键盘出现再试。
- **离线语音输入、按键音与触感反馈、快捷面板跳转主 App 及开关同步**需要「允许完全访问」；没有完全访问时中英文输入、完整词库与端侧 AI 选词均正常。
- **宿主 App** 暂时允许横屏，只是为了测键盘的横屏布局；正式 App 可以改回只竖屏
  （那样横屏测试就得换别的宿主）。
- Safari 的地址栏是搜索框不是网址框，键盘在那里保持中文，这是对的。
