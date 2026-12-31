import Foundation

/// 用户设置，存在 App Group 里的 settings.json。App 里改、键盘每次出现时读；键盘的快捷面板也能改几项，
/// 没开完全访问时键盘对这个文件只读，改动存在键盘自己那边（KeyboardSettingsOverride）。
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
    }

    /// 离线语音识别用哪条路线
    enum VoiceASRMode: String, Codable, CaseIterable {
        /// Apple 系统离线语音（iOS 26 SpeechTranscriber 优先，DictationTranscriber 回退）：
        /// 无需下载、几乎不占键盘内存、边说边出字
        case apple
        /// 本地开源语音模型（SenseVoice-Small Q4_K，在键盘内只读 mmap 运行）：
        /// 需下载约 182 MB，普通话口语和中英混说更准，停顿或说完后出字
        case senseVoice
    }

    /// 中文拼音键盘布局
    enum KeyboardLayoutMode: String, Codable, CaseIterable {
        /// 26 键全键盘（展开内屏时支持分离键盘）
        case qwerty
        /// 九宫格（T9 拼音；切到英文或网址/邮箱/密码框时自动切回 26 键英文全键盘）
        case nineKey
    }

    /// 双拼方案。原始值是引擎里方案的名字（`crates/ime-core/src/shuangpin.rs` 的 `SCHEMES`）。
    /// App 不链接引擎，所以名字在这里再写一份，由 ShuangpinTests 核对两边一致
    enum ShuangpinScheme: String, Codable, CaseIterable {
        case xiaohe

        var title: String {
            switch self {
            case .xiaohe: return "小鹤双拼"
            }
        }
    }

    /// 怎么打拼音：键盘快捷设置里三选一
    enum PinyinInputMode: CaseIterable {
        /// 26 键，全拼
        case full
        /// 26 键，双拼（方案是 `shuangpinScheme`）
        case shuangpin
        case nineKey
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

    var aiMode: AIMode = .apple
    /// 选用的本地模型（ModelCatalog 里的 id）；nil 表示还没选
    var localModelID: String?
    var fuzzy = Fuzzy()
    var keyClickSound = true
    /// 触感反馈需要「允许完全访问」，未开启时自动失效
    var haptics = true
    /// 常用词候选后面跟上对应的表情（打 mao，「猫」后面是 🐈 🐱），和系统键盘一样
    var emojiCandidates = true
    /// 未打字时在键盘顶栏显示下一词联想条（默认关闭，开启后在直板全键盘/九宫格空闲态也可直接点选续词）
    var portraitIdleNextWordBar = false
    /// 折叠屏展开内屏（如 iPhone Duo）时自动采用左右两侧分离式键盘，方便双手拇指输入
    var splitUnfoldedKeyboard = true
    /// 中文拼音键盘布局（默认全键盘，可在键盘快捷设置或 App 设置中切换九宫格）
    var keyboardLayout: KeyboardLayoutMode = .qwerty
    /// 26 键上用双拼（默认全拼；九宫格不受影响，切回 26 键时还是原来的打法）
    var shuangpin = false
    /// 用双拼时的方案
    var shuangpinScheme: ShuangpinScheme = .xiaohe
    /// 字母键和九宫格键上划输入数字和符号，键帽上方标出来；关闭后不标，也没有上划
    var swipeUpSymbols = true
    /// 用双拼时在键帽上标出每个键的声母和韵母；关闭后键帽只有字母，大小和全拼时一样
    var shuangpinHints = true
    /// 按着删除键左滑逐字删、滑回来逐字恢复，上滑清空，下滑撤销；关闭后只有点按和按住
    var deleteKeyGestures = true
    /// iPhone Duo 展开态九宫格时按键区是否靠右（true = 左候选右九宫格；false = 左九宫格右候选）
    var nineKeyRightHanded = true
    /// 在键盘顶部工具栏显示离线语音输入麦克风按钮
    var voiceInput = true
    /// 离线语音识别引擎（默认系统自带，可按需下载并切换为本地 SenseVoice 模型）
    var voiceASRMode: VoiceASRMode = .apple
    /// 使用端侧模型最小改动整理语音结果（支持 Apple 智能或已下载的本地千问模型）
    var voicePolish = false
    /// 词库和模型从哪里下载（只有 App 用，键盘不联网）
    var downloadSource: DownloadSource = .original
    /// App 里每一项改过几次，键是字段名（模糊音的写成 fuzzy.zZh）。
    /// 键盘自己那边存着改动时，靠它看出 App 后来有没有又改过同一项
    var edits: [String: Int] = [:]
    /// 1.6.0 和更早的版本不记次数。App 更新以后第一次记的时候，把原来那份文件的修改时间留在这里：
    /// 键盘那边旧版本留下的整份设置，和它比先后才知道是不是早就作废了
    var savedBeforeEdits: Date?

    init() {}

    /// 逐个字段解码：缺了的键、读不懂的值（比如新版本才有的 aiMode）只让那一个字段回到默认值，
    /// 不会把整份设置连同用户选过的模型、模糊音一起丢掉（App 随后保存时就再也找不回来了）
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = IMESettings()
        aiMode = c.value(.aiMode) ?? d.aiMode
        localModelID = ModelCatalog.currentID(c.value(.localModelID))
        fuzzy = c.value(.fuzzy) ?? d.fuzzy
        keyClickSound = c.value(.keyClickSound) ?? d.keyClickSound
        haptics = c.value(.haptics) ?? d.haptics
        emojiCandidates = c.value(.emojiCandidates) ?? d.emojiCandidates
        portraitIdleNextWordBar = c.value(.portraitIdleNextWordBar) ?? d.portraitIdleNextWordBar
        splitUnfoldedKeyboard = c.value(.splitUnfoldedKeyboard) ?? d.splitUnfoldedKeyboard
        keyboardLayout = c.value(.keyboardLayout) ?? d.keyboardLayout
        shuangpin = c.value(.shuangpin) ?? d.shuangpin
        shuangpinScheme = c.value(.shuangpinScheme) ?? d.shuangpinScheme
        swipeUpSymbols = c.value(.swipeUpSymbols) ?? d.swipeUpSymbols
        shuangpinHints = c.value(.shuangpinHints) ?? d.shuangpinHints
        deleteKeyGestures = c.value(.deleteKeyGestures) ?? d.deleteKeyGestures
        nineKeyRightHanded = c.value(.nineKeyRightHanded) ?? d.nineKeyRightHanded
        voiceInput = c.value(.voiceInput) ?? d.voiceInput
        voiceASRMode = c.value(.voiceASRMode) ?? d.voiceASRMode
        voicePolish = c.value(.voicePolish) ?? d.voicePolish
        downloadSource = c.value(.downloadSource) ?? d.downloadSource
        edits = c.value(.edits) ?? d.edits
        savedBeforeEdits = c.value(.savedBeforeEdits) ?? d.savedBeforeEdits
    }

    var inputMode: PinyinInputMode {
        get { keyboardLayout == .nineKey ? .nineKey : shuangpin ? .shuangpin : .full }
        set {
            keyboardLayout = newValue == .nineKey ? .nineKey : .qwerty
            if newValue != .nineKey { shuangpin = newValue == .shuangpin }
        }
    }

    /// 26 键上的拼音方案，nil 是全拼
    var pinyinScheme: ShuangpinScheme? {
        get { shuangpin ? shuangpinScheme : nil }
        set {
            shuangpin = newValue != nil
            if let newValue { shuangpinScheme = newValue }
        }
    }

    /// 现在按哪种双拼方案打字；全拼和九宫格是 nil
    var activeShuangpinScheme: ShuangpinScheme? {
        inputMode == .shuangpin ? shuangpinScheme : nil
    }

    static func load() -> IMESettings {
        guard let url = AppGroup.settingsURL else { return IMESettings() }
        return load(from: url)
    }

    /// 键盘读取设置：App Group 里的 settings.json，再盖上键盘自己那边存着的几项（没开完全访问时在快捷面板里改的）。
    /// hasFullAccess：完全访问是后来才开的，就把存着的几项写给 App，两边从此是同一份
    static func loadForKeyboard(sharedURL: URL? = AppGroup.settingsURL, overrideURL: URL?, hasFullAccess: Bool = false,
                                isDownloaded: (String) -> Bool = { ModelCatalog.find($0)?.isDownloaded == true }) -> IMESettings {
        let shared = sharedURL.flatMap(read(from:)) ?? IMESettings()
        guard let overrideURL,
              let own = KeyboardSettingsOverride.read(from: overrideURL, sharedURL: sharedURL, shared: shared) else { return shared }
        var settings = own.applied(to: shared)
        // 键盘里选的模型已经没有了（在 App 里删了，或者换了手机），改用 App 选的
        if let model = settings.localModelID, !isDownloaded(model) { settings.localModelID = shared.localModelID }
        if hasFullAccess { settings.saveFromKeyboard(sharedURL: sharedURL, overrideURL: overrideURL) }
        return settings
    }

    /// 从指定文件读取；文件不存在或根本不是 JSON 对象是 nil，个别字段缺失或读不懂只影响那个字段。
    static func read(from url: URL) -> IMESettings? {
        guard let data = try? Data(contentsOf: url) else { return nil }
        return try? JSONDecoder().decode(IMESettings.self, from: data)
    }

    /// 从指定文件读取，读不出来就是默认设置
    static func load(from url: URL) -> IMESettings {
        read(from: url) ?? IMESettings()
    }

    /// 只应由 App 调用；未开完全访问时键盘对 App Group 没有写权限。
    func save() throws {
        guard let url = AppGroup.settingsURL else { throw CocoaError(.fileNoSuchFile) }
        try save(to: url)
    }

    /// 键盘快捷面板保存设置（刚用 loadForKeyboard 读出来、改过一项的这份）：优先直接写进 App Group
    /// （开启完全访问时成功，App 也能读到）；写不了时，和 App 那份不一样的几项存进键盘自己的容器。
    func saveFromKeyboard(sharedURL: URL? = AppGroup.settingsURL, overrideURL: URL?) {
        if let sharedURL, (try? save(to: sharedURL)) != nil {
            if let overrideURL { try? FileManager.default.removeItem(at: overrideURL) }
            return
        }
        guard let overrideURL else { return }
        let shared = sharedURL.flatMap(Self.read(from:)) ?? IMESettings()
        KeyboardSettingsOverride(self, over: shared).save(to: overrideURL)
    }

    /// 写到指定文件（目录不存在会先建），原子替换，键盘不会读到写了一半的文件。
    func save(to url: URL) throws {
        var saved = self
        if !edits.isEmpty, savedBeforeEdits == nil, let old = Self.read(from: url) {
            saved.savedBeforeEdits = old.edits.isEmpty ? url.modificationDate : old.savedBeforeEdits
        }
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try JSONEncoder().encode(saved).write(to: url, options: .atomic)
    }
}

extension URL {
    /// 文件的修改时间，没有这个文件是 nil。
    /// 走 FileManager.attributesOfItem（stat），URL.resourceValues 在同一个 URL 上会读到旧缓存
    var modificationDate: Date? {
        (try? FileManager.default.attributesOfItem(atPath: path))?[.modificationDate] as? Date
    }
}

private extension KeyedDecodingContainer {
    /// 有这个键而且值读得懂就返回它，否则 nil（不抛错）
    func value<T: Decodable>(_ key: Key) -> T? {
        (try? decodeIfPresent(T.self, forKey: key)) ?? nil
    }
}
