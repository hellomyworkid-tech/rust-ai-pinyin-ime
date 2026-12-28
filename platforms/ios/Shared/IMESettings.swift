import Foundation

/// 用户设置。App 负责写入 App Group 里的 settings.json，键盘每次出现时读取（只读）。
/// 不用 UserDefaults(suiteName:)：键盘没有完全访问时走 cfprefsd 不可靠，直接读文件已实测可行。
struct IMESettings: Codable, Equatable {
    /// AI 选词用哪条路线
    enum AIMode: String, Codable, CaseIterable {
        /// 只用规则，不调模型
        case off
        /// Apple 端侧模型（FoundationModels）：不占键盘内存、无需下载，但只在支持 Apple Intelligence 的设备上可用
        case apple
        /// 本地开源模型（llama.cpp 在键盘进程内打分）：需要先在 App 里下载模型
        case local
        /// 星语 Nova Lite（GPT-2 逐字 beam，进程内整句生成）：模型与 charmap 内置进键盘 bundle，
        /// 自签 / 无 App Group 完全访问也能用；与 .local 互斥（Rust 层保证同一时刻只加载一个本地 backend）。
        case nova
    }

    /// 字母键上滑/下滑可绑定什么动作。两种：直接上屏一个字符（数字/标点/字母），或执行一个功能动作。
    /// 用带关联值的 enum 让 Swift 自动合成 Codable（编码成 {"character":"1"} / {"action":"copy"}），
    /// 存在键盘自己的 settings_override.json 里，自签名无共享目录也能读写。
    enum LetterSwipeAction: Codable, Equatable {
        case character(String)
        case action(SwipeAction)

        /// 供配置面板滚动列表展示的标题
        var title: String {
            switch self {
            case .character(let s): return s
            case .action(let a): return a.title
            }
        }
    }

    /// 单个字母的上下滑绑定。两个都 nil 表示「用出厂默认」（上滑数字/符号、下滑无），
    /// 这样旧配置文件解码后行为完全不变，只有被用户改过的字母才写进映射表。
    struct LetterSwipe: Codable, Equatable {
        var up: LetterSwipeAction? = nil
        var down: LetterSwipeAction? = nil
    }

    /// tree_lm 前缀树节点上限挡位。只在 Nova 模式生效；切换挡位会卸载模型并按新 cap 重载。
    /// 1024 是实测安全档；更高挡位更抗长句，但 KV 内存按节点线性增长，低端机型可能被 Jetsam 杀掉。
    enum NovaTreeCap: Int, Codable, CaseIterable {
        case cap1024 = 1024
        case cap1280 = 1280
        case cap1536 = 1536
        case cap2048 = 2048

        /// 快捷设置磁贴只有一行，标题必须短。
        var quickTitle: String { "树\(rawValue)" }
    }

    /// 候选样式。经典：横向候选栏（默认，走上游既有路径）；
    /// 整句星语：词块 + 置信度 + 备选浮层（引擎与 UI 尚未接入，先落地设置项与默认值）。
    /// 默认 classic：旧 settings.json 没有该字段时由 init(from:) 逐字段回退，不会丢整份设置。
    enum CandidateStyle: String, Codable, CaseIterable {
        case classic
        case nova

        var title: String {
            switch self {
            case .classic: return "经典候选"
            case .nova: return "整句星语"
            }
        }

        var icon: String {
            switch self {
            case .classic: return "textformat.abc"
            case .nova: return "sparkles.rectangle.stack"
            }
        }
    }

    /// 拼音串上面的音节提示显示什么：按键字母 / 对应拼音
    enum SyllableDisplay: String, Codable, CaseIterable {
        case keys
        case pinyin

        static var pickerOrder: [Self] { [.keys, .pinyin] }

        var title: String {
            switch self {
            case .keys: return "按键"
            case .pinyin: return "拼音"
            }
        }
    }

    /// 一个动作：字母键上划/下划、空格扇形菜单的格子都用它表示。
    /// 目前只有扇形菜单用到（上划/下划绑定推迟到后续阶段）；这里先落全表，
    /// 让扇形动作表能存进 settings.json 且逐字段容错。
    enum SwipeAction: String, Codable, CaseIterable {
        case none
        case numbersAndSymbols
        case commitFirstCandidate
        case backspace
        case newline
        case returnKey
        case symbolPage
        case numberPage
        case toggleLanguage
        case voiceInput
        case phrases
        case clipboard
        case clearComposition
        case selectAll
        case copy
        case paste
        case cut
        case quickSettings
        // 以下把快捷设置里的常用入口也开放给字母上下滑 / 扇形菜单
        case cycleInputScheme
        case toggleKeyboardLayout
        case cycleAIMode
        case cycleCandidateStyle
        case restartModel
        case cycleNovaTreeCap
        case toggleSyllableDisplay
        case addUserWord
        case manageUserWords
        case letterSwipeSettings
        case openAppSettings
        case clearMemory
        case toggleSplitKeyboard
        case toggleIdlePrediction
        case toggleEmoji
        case toggleTypoCorrection
        case toggleKeyClickSound
        case toggleHaptics
        case toggleKeyPreview
        case toggleSpaceArcFan
        case toggleMemoryReadout
        case toggleToolbarQuickSettings
        case toggleToolbarClipboard
        case toggleToolbarPhrase
        case toggleToolbarVoice

        /// 扇形可选的十格动作：去掉「无」和「数字与符号」（扇形一格只有一个动作，这两样没有落点）。
        static var fanOptions: [Self] {
            allCases.filter { $0 != .none && $0 != .numbersAndSymbols }
        }

        /// 出厂十格（内圈五格在前）：剪切/复制/粘贴/全选/快捷设置，
        /// 外圈 上屏首选/常用语/剪贴板/符号页/中英切换。
        static let defaultFanActions: [Self] = [
            .cut, .copy, .paste, .selectAll, .quickSettings,
            .commitFirstCandidate, .phrases, .clipboard, .symbolPage, .toggleLanguage,
        ]

        /// 校验一整份扇形动作表：长度十格、每格都是扇形可选动作；坏表返回 nil 让调用方回退出厂值。
        static func normalizedFanActions(_ raw: [String]) -> [Self]? {
            guard raw.count == defaultFanActions.count else { return nil }
            var result: [Self] = []
            for id in raw {
                guard let action = Self(rawValue: id), fanOptions.contains(action) else { return nil }
                result.append(action)
            }
            return result
        }

        var title: String {
            switch self {
            case .none: return "无"
            case .numbersAndSymbols: return "数字与符号"
            case .commitFirstCandidate: return "上屏首选"
            case .backspace: return "退格"
            case .newline: return "换行"
            case .returnKey: return "回车"
            case .symbolPage: return "切换到符号页"
            case .numberPage: return "切换到数字页"
            case .toggleLanguage: return "中英切换"
            case .voiceInput: return "语音输入"
            case .phrases: return "常用语"
            case .clipboard: return "剪贴板"
            case .clearComposition: return "清空编码"
            case .selectAll: return "全选"
            case .copy: return "复制选中内容"
            case .paste: return "粘贴"
            case .cut: return "剪切选中内容"
            case .quickSettings: return "打开快捷设置"
            case .cycleInputScheme: return "切换输入方案"
            case .toggleKeyboardLayout: return "切换键盘布局"
            case .cycleAIMode: return "切换 AI 模式"
            case .cycleCandidateStyle: return "切换候选样式"
            case .restartModel: return "重启星语模型"
            case .cycleNovaTreeCap: return "切换树容量"
            case .toggleSyllableDisplay: return "切换音节编码"
            case .addUserWord: return "添加词条"
            case .manageUserWords: return "词条管理"
            case .letterSwipeSettings: return "滑动设置"
            case .openAppSettings: return "打开 App 设置"
            case .clearMemory: return "清空个人记忆"
            case .toggleSplitKeyboard: return "切换分离键盘"
            case .toggleIdlePrediction: return "切换空闲联想"
            case .toggleEmoji: return "切换候选表情"
            case .toggleTypoCorrection: return "切换拼写纠错"
            case .toggleKeyClickSound: return "切换按键音"
            case .toggleHaptics: return "切换触感反馈"
            case .toggleKeyPreview: return "切换按键气泡"
            case .toggleSpaceArcFan: return "切换扇形菜单"
            case .toggleMemoryReadout: return "切换内存读数"
            case .toggleToolbarQuickSettings: return "切换快捷菜单键"
            case .toggleToolbarClipboard: return "切换剪贴板键"
            case .toggleToolbarPhrase: return "切换常用语键"
            case .toggleToolbarVoice: return "切换语音键"
            }
        }

        /// 扇形格子上的短标题（键帽放不下长标题）；nil 表示该动作不在扇形里显示
        var shortTitle: String? {
            switch self {
            case .none: return nil
            case .numbersAndSymbols: return nil
            case .commitFirstCandidate: return "首选"
            case .backspace: return "退格"
            case .newline: return "换行"
            case .returnKey: return "回车"
            case .symbolPage: return "符号"
            case .numberPage: return "123"
            case .toggleLanguage: return "中英"
            case .voiceInput: return "语音"
            case .phrases: return "常用语"
            case .clipboard: return "剪贴板"
            case .clearComposition: return "清空"
            case .selectAll: return "全选"
            case .copy: return "复制"
            case .paste: return "粘贴"
            case .cut: return "剪切"
            case .quickSettings: return "设置"
            case .cycleInputScheme: return "方案"
            case .toggleKeyboardLayout: return "布局"
            case .cycleAIMode: return "AI"
            case .cycleCandidateStyle: return "候选"
            case .restartModel: return "重启"
            case .cycleNovaTreeCap: return "树容量"
            case .toggleSyllableDisplay: return "音节"
            case .addUserWord: return "加词"
            case .manageUserWords: return "词条"
            case .letterSwipeSettings: return "滑动"
            case .openAppSettings: return "设置页"
            case .clearMemory: return "清空"
            case .toggleSplitKeyboard: return "分离"
            case .toggleIdlePrediction: return "联想"
            case .toggleEmoji: return "表情"
            case .toggleTypoCorrection: return "纠错"
            case .toggleKeyClickSound: return "按键音"
            case .toggleHaptics: return "触感"
            case .toggleKeyPreview: return "气泡"
            case .toggleSpaceArcFan: return "扇形"
            case .toggleMemoryReadout: return "内存"
            case .toggleToolbarQuickSettings: return "设置键"
            case .toggleToolbarClipboard: return "剪贴键"
            case .toggleToolbarPhrase: return "常用语"
            case .toggleToolbarVoice: return "语音键"
            }
        }
    }

    /// 离线语音识别用哪条路线
    enum VoiceASRMode: String, Codable, CaseIterable {
        /// Apple 系统离线语音（iOS 26 SpeechTranscriber 优先，DictationTranscriber 回退）：
        /// 无需下载、几乎不占键盘内存、边说边出字
        case apple
        /// 本地开源语音模型（SenseVoice-Small Q4_K，在键盘内只读 mmap 运行）：
        /// 需下载约 182 MB，普通话口语和中英混说更准，停顿或说完后出字
        case senseVoice
        case qwen3ASR
        case cloud
    }

    /// 中文拼音键盘布局
    enum KeyboardLayoutMode: String, Codable, CaseIterable {
        /// 26 键全键盘（展开内屏时支持分离键盘）
        case qwerty
        /// 九宫格（T9 拼音；切到英文或网址/邮箱/密码框时自动切回 26 键英文全键盘）
        case nineKey

        var title: String {
            switch self {
            case .qwerty: return "全键盘"
            case .nineKey: return "九宫格"
            }
        }
    }

    /// 拼音输入方案：全拼或双拼（双拼方案与 Rust 侧 `ShuangpinScheme` 一一对应，
    /// `rawValue` 必须与 `ShuangpinScheme::id()` 完全一致，否则引擎按全拼处理）
    enum ShuangpinScheme: String, Codable, CaseIterable {
        /// 全拼
        case none
        /// 小鹤双拼
        case xiaohe
        /// 自然码
        case ziranma
        /// 微软双拼
        case mspy
        /// 搜狗双拼
        case sogou
        /// 紫光双拼
        case ziguang
        /// 智能ABC双拼
        case abc
        /// 拼音加加
        case pyjj
        /// 国标双拼（GB/T 34947-2017）
        case gb

        /// 设置界面里的顺序（与 Rust 侧 `ShuangpinScheme::ALL` 一致，全拼排最前）
        static var pickerOrder: [Self] {
            [.none, .xiaohe, .ziranma, .mspy, .sogou, .ziguang, .abc, .pyjj, .gb]
        }

        var title: String {
            switch self {
            case .none: return "全拼"
            case .xiaohe: return "小鹤双拼"
            case .ziranma: return "自然码"
            case .mspy: return "微软双拼"
            case .sogou: return "搜狗双拼"
            case .ziguang: return "紫光双拼"
            case .abc: return "智能ABC双拼"
            case .pyjj: return "拼音加加"
            case .gb: return "国标双拼"
            }
        }

        /// 空格键右上角的小角标： scheme 短名，半个键宽放得下
        var badgeTitle: String {
            switch self {
            case .none: return "全拼"
            case .xiaohe: return "小鹤"
            case .ziranma: return "自然"
            case .mspy: return "微软"
            case .sogou: return "搜狗"
            case .ziguang: return "紫光"
            case .abc: return "ABC"
            case .pyjj: return "加加"
            case .gb: return "国标"
            }
        }
    }

    /// 模糊音开关，字段和默认值都与 Rust 侧 FuzzyPinyinConfig 一一对应
    /// （平翘舌、前后鼻音默认开，n/l、f/h 默认关——和 Windows 版一致，词库回归也是在这组默认值下做的）
    struct Fuzzy: Codable, Equatable {
        var zZh = true
        var cCh = true
        var sSh = true
        var nL = false
        var fH = false
        var inIng = true
        var enEng = true
        var anAng = true
        var typoCorrection = true

        /// 已开启的模糊音项数（不含 26 键韵母手误纠错）
        var enabledPhoneticCount: Int {
            [zZh, cCh, sSh, inIng, enEng, anAng, nL, fH].filter { $0 }.count
        }

        init() {}

        /// 逐个字段解码：缺了的键或读不懂的值只让那一个字段回到默认值（以后加字段，旧文件照样读得进来）
        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            let d = Fuzzy()
            zZh = c.value(.zZh) ?? d.zZh
            cCh = c.value(.cCh) ?? d.cCh
            sSh = c.value(.sSh) ?? d.sSh
            nL = c.value(.nL) ?? d.nL
            fH = c.value(.fH) ?? d.fH
            inIng = c.value(.inIng) ?? d.inIng
            enEng = c.value(.enEng) ?? d.enEng
            anAng = c.value(.anAng) ?? d.anAng
            typoCorrection = c.value(.typoCorrection) ?? d.typoCorrection
        }
    }

    /// 候选词字号可调范围（竖屏 pt）
    static let candidateFontSizeRange = 16...24
    /// 编码（音节栏）字号可调范围（竖屏 pt）
    static let syllableFontSizeRange = 10...17
    static let defaultCandidateFontSize = 20
    static let defaultSyllableFontSize = 14
    /// 星语整句短词内联显示数量（首选 + 备选合计）可调范围：1 表示只显示首选（该词长不内联）
    static let novaInlineTotalRange = 1...10
    static let defaultNovaInlineSingleTotal = 8
    static let defaultNovaInlineDoubleTotal = 7
    static let defaultNovaInlineTripleTotal = 5
    static let defaultNovaInlineQuadTotal = 4
    /// 扇形格子底色不透明度可调范围（0 = 全透明，100 = 不透明）
    static let spaceArcFanBackgroundRange = 0...100
    static let defaultSpaceArcFanBackgroundPercent = 80

    private(set) var lastAIChoiceMode: AIMode = .apple
    var aiMode: AIMode = .apple {
        didSet { if aiMode != .off { lastAIChoiceMode = aiMode } }
    }
    // Keep the persisted effective mode compatible with older keyboards.
    var aiChoiceEnabled: Bool {
        get { aiMode != .off }
        set {
            guard newValue != aiChoiceEnabled else { return }
            aiMode = newValue ? lastAIChoiceMode : .off
        }
    }
    var voiceDirectInsertEnabled = false
    var voiceLexiconMatchEnabled = true
    var cloudRerankEnabled = false
    var cloudProvider: String = "custom"
    var cloudBaseURL: String = ""
    var cloudAPIKey: String = ""
    var cloudModel: String = ""
    static let cloudTimeoutOptions = [800, 1200, 1500, 2000]
    var cloudTimeoutMs: Int = 1500
    /// 候选样式，默认经典候选栏
    var candidateStyle: CandidateStyle = .classic
    /// 候选词字号（竖屏 pt，默认 20；经典候选基准 20pt，星语词块 17pt 按同比例缩放）
    var candidateFontSize: Int = IMESettings.defaultCandidateFontSize
    /// 编码（音节栏）字号（竖屏 pt，默认 14）
    var syllableFontSize: Int = IMESettings.defaultSyllableFontSize
    /// 短词备选常显：1–4 字且候选/备选 2–3 个时用分隔符常显备选，点备选一次上屏
    var inlineAlternatives: Bool = true
    /// 星语词块 / 备选是否显示模型概率（置信度百分比），默认开启
    var showCandidateProbability: Bool = true
    /// 中文标点成对符号自动补全（输入单边引号/括号时补出一对、光标居中；选中文本时包裹选区），默认开启
    var pairedSymbols: Bool = true
    /// 星语整句短词内联显示数量（首选 + 备选合计）：单字 8 / 双字 7 / 三字 5 / 四字 4
    var novaInlineSingleTotal: Int = IMESettings.defaultNovaInlineSingleTotal
    var novaInlineDoubleTotal: Int = IMESettings.defaultNovaInlineDoubleTotal
    var novaInlineTripleTotal: Int = IMESettings.defaultNovaInlineTripleTotal
    var novaInlineQuadTotal: Int = IMESettings.defaultNovaInlineQuadTotal
    /// 选用的本地模型（ModelCatalog 里的 id）；nil 表示还没选
    var localModelID: String?
    /// 选用的星语 Nova 模型（NovaModel 里的 id）；nil 表示用默认 Lite
    var novaModelID: String?
    var novaRestartID: UUID?
    var showsMemoryUsage = false
    /// Nova tree_lm 前缀树节点上限挡位
    var novaTreeCap: NovaTreeCap = .cap1024
    var fuzzy = Fuzzy()
    /// 按住按键时键上方是否显示放大气泡
    var keyPreview = true
    var keyClickSound = true
    /// 触感反馈需要「允许完全访问」，未开启时自动失效
    var haptics = true
    // 沿用原开关表示关闭，快捷面板重新开启时仍保留上次的强度。
    enum HapticStyle: String, Codable {
        case system, light, medium, heavy
    }
    var hapticStyle: HapticStyle = .system
    /// 常用词候选后面跟上对应的表情（打 mao，「猫」后面是 🐈 🐱），和系统键盘一样
    var emojiCandidates = true
    /// 未打字时在键盘顶栏显示下一词联想条（默认关闭，开启后在直板全键盘/九宫格空闲态也可直接点选续词）
    var portraitIdleNextWordBar = false
    /// 折叠屏展开内屏（如 iPhone Duo）时自动采用左右两侧分离式键盘，方便双手拇指输入
    var splitUnfoldedKeyboard = true
    /// 直板机（及折叠屏合盖外屏）横屏时采用左右两侧分离式键盘
    var splitLandscapeKeyboard = false
    /// 中文拼音键盘布局（默认全键盘，可在键盘快捷设置或 App 设置中切换九宫格）
    var keyboardLayout: KeyboardLayoutMode = .qwerty
    /// 拼音输入方案（默认全拼，可在键盘快捷设置或 App 设置中切换；仅 26 键全键盘生效）
    var shuangpin: ShuangpinScheme = .none
    /// 上次选中的双拼方案：快捷设置里的「输入方案」磁贴点一下在「全拼 ↔ 该方案」之间切换，
    /// 而不是在九个方案里逐个轮换。只记录非全拼的选择。
    var lastShuangpin: ShuangpinScheme = .xiaohe
    /// iPhone Duo 展开态九宫格时按键区是否靠右（true = 左候选右九宫格；false = 左九宫格右候选）
    var nineKeyRightHanded = true
    /// 在键盘顶部工具栏显示离线语音输入麦克风按钮
    var voiceInput = true
    var systemTextReplacementEnabled = true
    /// 在键盘顶部工具栏显示快捷设置（齿轮）按钮
    var toolbarQuickSettings = true
    /// 离线语音识别引擎（默认系统自带，可按需下载并切换为本地 SenseVoice 模型）
    var voiceASRMode: VoiceASRMode = .apple
    /// 使用端侧模型最小改动整理语音结果（支持 Apple 智能或已下载的本地千问模型）
    var voicePolish = false
    var cloudASRProvider = "custom"
    var cloudASRBaseURL = ""
    var cloudASRAPIKey = ""
    var cloudASRModel = ""
    var voiceAIPolishEnabled = false

    /// 拼音串提示显示按键字母还是拼音（默认按键，双拼下可切成拼音）
    var syllableDisplay: SyllableDisplay = .keys
    /// 空格键弧形上滑弹出扇形菜单（内圈五格 + 外圈五格）
    var spaceArcFanEnabled = true
    /// 字母键上下滑自定义映射：key 是小写字母字符串（"q"），value 是上/下滑动作。
    /// 空表表示全部沿用出厂上滑数字/符号、下滑无；只存用户改过的键，旧配置解码得到空表行为不变。
    var letterSwipeMap: [String: LetterSwipe] = [:]
    /// 扇形十格各绑什么动作（内圈五格在前）；坏表由 init(from:) 回退出厂值
    var spaceArcFanActions: [SwipeAction] = SwipeAction.defaultFanActions
    /// 扇形格子底色不透明度（0–100）
    var spaceArcFanBackgroundPercent = IMESettings.defaultSpaceArcFanBackgroundPercent
    /// 工具栏显示剪贴板按钮
    var toolbarClipboard = true
    /// 工具栏显示常用语按钮
    var toolbarPhrase = true

    init() {}

    /// 当前姿态是否使用两侧分离键盘：展开内屏跟随 `splitUnfoldedKeyboard`；
    /// 直板机 / 合盖外屏横屏跟随 `splitLandscapeKeyboard`。竖屏始终用整排键盘。
    func splitKeyboardActive(unfolded: Bool, landscape: Bool) -> Bool {
        if unfolded { return splitUnfoldedKeyboard }
        return landscape && splitLandscapeKeyboard
    }

    /// 逐个字段解码：缺了的键、读不懂的值（比如新版本才有的 aiMode）只让那一个字段回到默认值，
    /// 不会把整份设置连同用户选过的模型、模糊音一起丢掉（App 随后保存时就再也找不回来了）
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = IMESettings()
        // 旧版 cloud 是互斥模式，迁移时不额外启动端侧模型。
        let mode: String? = c.value(.aiMode)
        let wasCloud = mode == "cloud"
        aiMode = wasCloud ? .off : (mode.flatMap(AIMode.init(rawValue:)) ?? d.aiMode)
        cloudRerankEnabled = wasCloud || (c.value(.cloudRerankEnabled) ?? false)
        let rememberedMode: AIMode = c.value(.lastAIChoiceMode) ?? .apple
        lastAIChoiceMode = aiMode != .off ? aiMode : (rememberedMode == .off ? .apple : rememberedMode)
        voiceDirectInsertEnabled = c.value(.voiceDirectInsertEnabled) ?? d.voiceDirectInsertEnabled
        voiceLexiconMatchEnabled = c.value(.voiceLexiconMatchEnabled) ?? d.voiceLexiconMatchEnabled
        cloudProvider = c.value(.cloudProvider) ?? d.cloudProvider
        cloudBaseURL = c.value(.cloudBaseURL) ?? d.cloudBaseURL
        cloudAPIKey = c.value(.cloudAPIKey) ?? d.cloudAPIKey
        cloudModel = c.value(.cloudModel) ?? d.cloudModel
        if let ms: Int = c.value(.cloudTimeoutMs), Self.cloudTimeoutOptions.contains(ms) {
            cloudTimeoutMs = ms
        }
        candidateStyle = c.value(.candidateStyle) ?? d.candidateStyle
        candidateFontSize = Self.candidateFontSizeRange.clamped(c.value(.candidateFontSize) ?? d.candidateFontSize)
        syllableFontSize = Self.syllableFontSizeRange.clamped(c.value(.syllableFontSize) ?? d.syllableFontSize)
        inlineAlternatives = c.value(.inlineAlternatives) ?? d.inlineAlternatives
        showCandidateProbability = c.value(.showCandidateProbability) ?? d.showCandidateProbability
        pairedSymbols = c.value(.pairedSymbols) ?? d.pairedSymbols
        novaInlineSingleTotal = Self.novaInlineTotalRange.clamped(
            c.value(.novaInlineSingleTotal) ?? d.novaInlineSingleTotal)
        novaInlineDoubleTotal = Self.novaInlineTotalRange.clamped(
            c.value(.novaInlineDoubleTotal) ?? d.novaInlineDoubleTotal)
        novaInlineTripleTotal = Self.novaInlineTotalRange.clamped(
            c.value(.novaInlineTripleTotal) ?? d.novaInlineTripleTotal)
        novaInlineQuadTotal = Self.novaInlineTotalRange.clamped(
            c.value(.novaInlineQuadTotal) ?? d.novaInlineQuadTotal)
        localModelID = c.value(.localModelID)
        novaModelID = c.value(.novaModelID)
        novaRestartID = c.value(.novaRestartID)
        showsMemoryUsage = c.value(.showsMemoryUsage) ?? false
        novaTreeCap = c.value(.novaTreeCap) ?? d.novaTreeCap
        fuzzy = c.value(.fuzzy) ?? d.fuzzy
        keyPreview = c.value(.keyPreview) ?? d.keyPreview
        keyClickSound = c.value(.keyClickSound) ?? d.keyClickSound
        haptics = c.value(.haptics) ?? d.haptics
        hapticStyle = c.value(.hapticStyle) ?? d.hapticStyle
        emojiCandidates = c.value(.emojiCandidates) ?? d.emojiCandidates
        portraitIdleNextWordBar = c.value(.portraitIdleNextWordBar) ?? d.portraitIdleNextWordBar
        splitUnfoldedKeyboard = c.value(.splitUnfoldedKeyboard) ?? d.splitUnfoldedKeyboard
        splitLandscapeKeyboard = c.value(.splitLandscapeKeyboard) ?? d.splitLandscapeKeyboard
        keyboardLayout = c.value(.keyboardLayout) ?? d.keyboardLayout
        shuangpin = c.value(.shuangpin) ?? d.shuangpin
        // 记住的「上次双拼方案」只能是双拼；坏值或全拼都回退到小鹤
        let remembered = c.value(.lastShuangpin) ?? d.lastShuangpin
        lastShuangpin = remembered == .none ? d.lastShuangpin : remembered
        nineKeyRightHanded = c.value(.nineKeyRightHanded) ?? d.nineKeyRightHanded
        systemTextReplacementEnabled = c.value(.systemTextReplacementEnabled) ?? d.systemTextReplacementEnabled
        voiceInput = c.value(.voiceInput) ?? d.voiceInput
        toolbarQuickSettings = c.value(.toolbarQuickSettings) ?? d.toolbarQuickSettings
        voiceASRMode = c.value(.voiceASRMode) ?? d.voiceASRMode
        voicePolish = c.value(.voicePolish) ?? d.voicePolish
        cloudASRProvider = c.value(.cloudASRProvider) ?? d.cloudASRProvider
        cloudASRBaseURL = c.value(.cloudASRBaseURL) ?? d.cloudASRBaseURL
        cloudASRAPIKey = c.value(.cloudASRAPIKey) ?? d.cloudASRAPIKey
        cloudASRModel = c.value(.cloudASRModel) ?? d.cloudASRModel
        voiceAIPolishEnabled = c.value(.voiceAIPolishEnabled) ?? d.voiceAIPolishEnabled
        syllableDisplay = c.value(.syllableDisplay) ?? d.syllableDisplay
        letterSwipeMap = c.value(.letterSwipeMap) ?? d.letterSwipeMap
        spaceArcFanEnabled = c.value(.spaceArcFanEnabled) ?? d.spaceArcFanEnabled
        // 动作表是字符串数组，先按 rawValue 解码再校验十格；坏表只回退这一项
        if let raw: [String] = c.value(.spaceArcFanActions), let fan = SwipeAction.normalizedFanActions(raw) {
            spaceArcFanActions = fan
        } else {
            spaceArcFanActions = d.spaceArcFanActions
        }
        spaceArcFanBackgroundPercent = Self.spaceArcFanBackgroundRange.clamped(
            c.value(.spaceArcFanBackgroundPercent) ?? d.spaceArcFanBackgroundPercent)
        toolbarClipboard = c.value(.toolbarClipboard) ?? d.toolbarClipboard
        toolbarPhrase = c.value(.toolbarPhrase) ?? d.toolbarPhrase
    }

    static func load() -> IMESettings {
        guard let url = AppGroup.settingsURL else { return IMESettings() }
        return load(from: url)
    }

    /// 键盘读取设置：已开完全访问时与 App 共用 App Group 里的 settings.json；
    /// 未开完全访问且用户在键盘快捷面板里改过开关时，比较 App Group 与键盘容器内覆盖文件的修改时间，取更新的一份。
    static func loadForKeyboard(sharedURL: URL? = AppGroup.settingsURL, overrideURL: URL?) -> IMESettings {
        let fm = FileManager.default
        let hasShared = sharedURL.map { fm.fileExists(atPath: $0.path) } ?? false
        let hasOverride = overrideURL.map { fm.fileExists(atPath: $0.path) } ?? false

        if hasShared, hasOverride, let sURL = sharedURL, let oURL = overrideURL {
            // 直接走 FileManager.attributesOfItem（stat），避免 URL.resourceValues 在复用同一 URL 实例时读到旧缓存
            let sharedDate = ((try? fm.attributesOfItem(atPath: sURL.path))?[.modificationDate] as? Date) ?? .distantPast
            let overrideDate = ((try? fm.attributesOfItem(atPath: oURL.path))?[.modificationDate] as? Date) ?? .distantPast
            if overrideDate > sharedDate {
                return load(from: oURL)
            }
            // App 端后来又改过设置：清掉键盘本地的旧覆盖文件，回到同一份配置
            try? fm.removeItem(at: oURL)
            return load(from: sURL)
        }
        if hasOverride, let oURL = overrideURL {
            return load(from: oURL)
        }
        if let sURL = sharedURL {
            return load(from: sURL)
        }
        return IMESettings()
    }

    /// 从指定文件读取；文件不存在或根本不是 JSON 对象时回到默认设置，个别字段缺失或读不懂只影响那个字段。
    static func load(from url: URL) -> IMESettings {
        guard let data = try? Data(contentsOf: url),
              let settings = try? JSONDecoder().decode(IMESettings.self, from: data) else {
            return IMESettings()
        }
        return settings
    }

    /// 只应由 App 调用；未开完全访问时键盘对 App Group 没有写权限。
    func save() throws {
        guard let url = AppGroup.settingsURL else { throw CocoaError(.fileNoSuchFile) }
        try save(to: url)
    }

    /// 键盘快捷面板保存设置：优先直接写进 App Group（开启完全访问时成功，App 打开后也能读到）；
    /// 未开启完全访问写不了 App Group 时，退回写进键盘自己的容器。
    func saveFromKeyboard(sharedURL: URL? = AppGroup.settingsURL, overrideURL: URL?) {
        if let sURL = sharedURL, (try? save(to: sURL)) != nil {
            if let oURL = overrideURL {
                try? FileManager.default.removeItem(at: oURL)
            }
            return
        }
        if let oURL = overrideURL {
            try? save(to: oURL)
        }
    }

    /// 写到指定文件（目录不存在会先建），原子替换，键盘不会读到写了一半的文件。
    func save(to url: URL) throws {
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try JSONEncoder().encode(self).write(to: url, options: .atomic)
    }
}

private extension KeyedDecodingContainer {
    /// 有这个键而且值读得懂就返回它，否则 nil（不抛错）
    func value<T: Decodable>(_ key: Key) -> T? {
        (try? decodeIfPresent(T.self, forKey: key)) ?? nil
    }
}

extension ClosedRange where Bound == Int {
    /// 把读到的值钳进合法范围（旧文件或手改坏值不至于让字号离谱）
    func clamped(_ value: Int) -> Int {
        Swift.min(upperBound, Swift.max(lowerBound, value))
    }
}

extension IMESettings {
    var voiceAPI: VoiceAPI {
        VoiceAPI(base: cloudASRBaseURL.trimmingCharacters(in: .whitespacesAndNewlines),
                 key: cloudASRAPIKey.trimmingCharacters(in: .whitespacesAndNewlines),
                 model: cloudASRModel.trimmingCharacters(in: .whitespacesAndNewlines))
    }
}

extension QwenBundle {
    static var directory: URL? {
        guard AppGroup.hasSharedContainer else { return nil }
        return AppGroup.modelsDirectory?.appendingPathComponent("Qwen3-ASR-0.6B-4bit", isDirectory: true)
    }
}
