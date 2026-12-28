import Foundation

// 键盘界面与输入法引擎之间的唯一边界。
//
// 真正的实现是 RustEngine（通过 C FFI 调用 ime-session），MockEngine 只用于界面开发和测试。
// 界面层不得绕过这个协议直接依赖任何一种实现。
//
// 线程约定：协议里的方法全部在主线程调用。引擎内部的异步 AI 结果通过 onAsyncUpdate 通知，
// 实现方保证回调发生在主线程。

/// 送给引擎的按键
enum IMEKey: Equatable {
    /// 一个字符。中文模式下引擎只收字母（大写字母在空闲时放行）和输入中途的分词符 '；
    /// 数字、标点和其他字符一律返回 .passThrough——输入中途要先调用 commitFullSentence，
    /// 再由键盘自己插入（中文）标点，见 InputController.typeSymbol
    case character(Character)
    case space
    case enter
    case backspace
    /// 切换中 / 英文
    case toggleChineseEnglish
    case escape
    /// 候选翻页：只移动 IMEView.visibleCandidates 所在的那一页。
    /// 触屏键盘不用它们（「加载更多」用 candidates(from:count:)，引擎始终停在第 0 页）
    case pageUp
    case pageDown
    /// 拼音光标按音节左右移动
    case cursorLeft
    case cursorRight
}

/// 引擎处理一次输入后的结果
enum IMEResult {
    /// 引擎吃掉了按键，界面按新视图刷新
    case update(IMEView)
    /// 把 text 写进宿主输入框，然后按新视图刷新（通常已回到空闲状态）
    case commit(text: String, view: IMEView)
    /// 引擎不处理，由键盘自己把按键交给宿主（例如空闲时的空格、回车、退格）
    case passThrough
}

/// 一段输入区间：音节或分词块，对应 Rust 侧的 SegmentSpan
struct IMESpan: Decodable, Equatable {
    /// 在原始输入串里的字节区间 [start, end)
    let start: Int
    let end: Int
    /// 这一段当前对应的文字（音节栏里显示 codeKey，整句预览里显示 text）
    let text: String
    /// 这一段的拼音 / 英文编码
    let codeKey: String
    /// 这一段对应的全拼（双拼下 `codeKey` 是按键 `ua`，这里是 `sha`；全拼模式下两者相同）。
    /// 老版本录的 fixture 里没有这个字段，所以是可选的
    var pinyin: String? = nil
}

/// 一个候选，对应 Rust 侧的 Candidate（只解码界面用得到的字段）
struct IMECandidate: Decodable, Equatable {
    let text: String
    let preedit: String
    /// 覆盖了多少字节的输入；等于输入总长表示整句候选
    let consumedLen: Int
    /// 说明标签，如 "[整句]"、"[简拼]"、"[AI 优选]"
    let tag: String
    /// 是否由 AI 提到首位
    let aiBoosted: Bool
    /// 常见易读错字词的正确读音提示（如输 `hundun` 出「馄饨」时为 `"馄 (hun) 饨 (tun)"`）；常规词为 nil
    var pronunciationHint: String? = nil
}

/// 整句预览里的一段：(文字, 是否已被用户选定锁定)。Rust 侧是元组，JSON 里是 ["文字", true]
struct IMESentencePart: Decodable, Equatable {
    let text: String
    let pinned: Bool

    init(text: String, pinned: Bool) {
        self.text = text
        self.pinned = pinned
    }

    init(from decoder: Decoder) throws {
        var container = try decoder.unkeyedContainer()
        text = try container.decode(String.self)
        pinned = try container.decode(Bool.self)
    }
}

/// 原始输入串里的一段字节区间 [start, end)，Rust 侧是元组 (usize, usize)，JSON 里是 [start, end]
struct IMEByteRange: Decodable, Equatable {
    let start: Int
    let end: Int

    init(start: Int, end: Int) {
        self.start = start
        self.end = end
    }

    init(from decoder: Decoder) throws {
        var container = try decoder.unkeyedContainer()
        start = try container.decode(Int.self)
        end = try container.decode(Int.self)
    }
}

/// 九宫格（T9）音节筛选栏中的一个候选音节，对应 Rust 侧 T9SyllableOption
struct IMET9Syllable: Decodable, Equatable {
    let syllable: String
    let start: Int
    let end: Int
    let isLocked: Bool
}

/// 星语式词块的一个备选。`from` 是句内字符下标，交给引擎时要夹在所属词块的 start..end 内。
struct IMECandidateAlternative: Decodable, Equatable {
    let text: String
    let confidence: Float
    let from: Int?
}

/// 星语式词块。语义色由绑定决定，界面不要自己算置信度。
/// 经典候选下引擎输出空数组，界面走原候选栏路径即可。
struct IMECandidateBlock: Decodable, Equatable {
    let text: String
    let start: Int
    let end: Int
    let confidence: Float
    let pinned: Bool
    let focused: Bool
    let corrected: Bool
    let uncertain: Bool
    var alternatives: [IMECandidateAlternative] = []
}

/// 个人词条（键盘「添加词条」管理界面用）：编码、词文本（保留大小写）、上屏次数
struct IMEUserWord: Decodable, Equatable {
    let code: String
    let text: String
    let count: Int
}

/// 界面渲染所需的全部状态，对应 Rust 侧 CandidateWindowViewModel 的 JSON。
/// 用 JSONDecoder.keyDecodingStrategy = .convertFromSnakeCase 解码。
struct IMEView: Decodable, Equatable {
    /// 是否正在输入（有拼音串）
    var visible = false
    /// 预编辑串（已按音节加分隔）
    var preeditText = ""
    /// 用户真正敲进去的原始按键串。双拼下 `syllableSpans[].codeKey` 可能是展开后的全拼，
    /// 要显示输入按键必须按 span 的字节区间从这里切；老 fixture 没有这个字段，所以是可选的。
    var rawInput: String? = nil
    var pageIndex = 0
    var pageSize = 0
    var totalCandidates = 0
    /// 当前页的候选
    var visibleCandidates: [IMECandidate] = []
    /// 与 visibleCandidates 一一对应的星语式词块；经典候选下每项为空数组
    var candidateBlocks: [[IMECandidateBlock]] = []
    /// 星语整句短词内联备选完整池（单块短词、句尾总览态，不按浮层 6 个/页切片）；
    /// 旧引擎可能缺省该字段，此时回退到首选词块自带的 alternatives。
    var novaInlineAlts: [IMECandidateAlternative]?
    /// 星语焦点块完整备选池（未分页、去重），供竖条备选栏本地按 6 个/页翻页与前后页预览
    var novaFocusAltPool: [IMECandidateAlternative]?
    /// 当前页内的高亮下标
    var selectedCandidateIndex = 0
    /// 实时整句预览
    var composedFullSentence = ""
    var fullSentenceParts: [IMESentencePart] = []
    /// 首选整句拆出的逐个音节（预编辑栏按它画，可点击）
    var syllableSpans: [IMESpan] = []
    /// 拼音光标的字节位置
    var cursorBytePos = 0
    /// 光标所在音节；非 nil 时候选是「这个音节的选词」
    var activeSyllableIndex: Int?
    /// 触屏模式下正在原处改写的拼音字节区间；非 nil 时落在该区间内的音节及其对应文字标蓝，但候选保持整句
    var editedByteRange: IMEByteRange?
    /// 九宫格（T9）模式下当前聚焦位置的可选拼音音节筛选列表；全键盘下为 nil
    var t9Syllables: [IMET9Syllable]?
    /// AI 语境提示（调试 / 状态展示用）
    var aiSemanticHint = ""
    /// 续写建议（目前引擎侧未启用）
    var ghostTextPreview: String?

    var effectiveT9Syllables: [IMET9Syllable] { t9Syllables ?? [] }

    static let idle = IMEView()
}

/// 引擎请宿主帮忙选词（Apple 端侧模型），宿主算完后调用 deliverChoice
struct IMEChoiceRequest: Decodable, Equatable {
    let id: UInt64
    /// 光标前的上文（引擎已截到合适长度）
    let context: String
    let pinyin: String
    /// 候选文本，答案必须是其中之一
    let candidates: [String]
}

protocol IMEEngine: AnyObject {
    func handle(_ key: IMEKey) -> IMEResult
    /// 点选候选。index 是全部候选里的下标（pageIndex * pageSize + 页内下标，与 candidates(from:count:) 的下标一致）
    func selectCandidate(at globalIndex: Int) -> IMEResult
    /// 选整句面板里某个词块的备选。start/end 是词块在整句里的字符区间，
    /// from 是备选起始下标（引擎会夹到 start..end），覆盖整段时直接上屏。
    func pickNovaChoice(visibleIndex: Int, start: Int, end: Int, from: Int, text: String) -> IMEResult
    /// 按词块覆盖的音节区间现算完整备选池（对齐星语 all_alternatives）。点开任意词块都调用，
    /// 改词后再次点开能刷新并包含被替换掉的原词。start/end 是音节下标（与 CandidateBlockView 一致）。
    func novaBlockAltPool(start: Int, end: Int) -> [IMECandidateAlternative]
    /// 取全部候选里的 [offset, offset + count)，不改变引擎状态（不翻页）。候选栏「加载更多」用它，
    /// 引擎始终停在第 0 页，空格上屏的就是用户看到的第一个候选。超出范围的部分不返回，空闲时返回空数组
    func candidates(from offset: Int, count: Int) -> [IMECandidate]
    /// 点击预编辑栏里的第 index 个音节，把拼音光标移过去
    func tapSyllable(at index: Int) -> IMEResult
    /// 九宫格音节筛选栏点选音节：锁定（或再次点选解锁）[start, end) 为指定音节
    func selectT9Syllable(_ syllable: String, start: Int, end: Int) -> IMEResult
    /// 空闲态结合当前上文（Bigram + 个人词库 + 高频起手词）预测下一词联想列表
    func predictNextWords(limit: Int) -> [String]
    /// 只读判断第 index 个**当前页内**候选能否删掉个人记忆（长按候选先问「能不能删」）。
    /// 系统词库自带的词没有个人记忆，返回 false——UI 据此不弹删除按钮。
    func canForgetCandidate(atVisibleIndex index: Int) -> Bool
    /// 删掉第 index 个**当前页内**候选对应的个人记忆（长按候选删词），删后引擎自己重算候选。
    /// 返回是否真的删到了：系统词库自带的词删不掉，deleted 为 false（候选也不会变）
    func forgetCandidate(atVisibleIndex index: Int) -> (deleted: Bool, view: IMEView)
    /// 星语整句：只读判断词块 / 备选 `[start, end)` + `text` 是否有个人记忆可删（长按候选先问「能不能删」）
    func canForgetNovaBlock(start: Int, end: Int, text: String) -> Bool
    /// 星语整句：删掉词块 / 备选 `[start, end)` + `text` 的个人记忆并重算候选，返回是否删到与新视图
    func forgetNovaBlock(start: Int, end: Int, text: String) -> (deleted: Bool, view: IMEView)
    /// 清空全部个人记忆（词频、自造词、搭配、上文改选），系统词库不受影响；返回重算后的视图
    func clearUserMemory() -> IMEView
    /// 手动添加一条个人词条（键盘「添加词条」入口）。`text` 保留原样大小写（如 GitHub）；
    /// 按主动改选权重写入并立即落盘。返回是否成功
    @discardableResult
    func addUserWord(code: String, text: String) -> Bool
    /// 删除一条个人词条，返回是否真的删到了
    @discardableResult
    func removeUserWord(code: String, text: String) -> Bool
    /// 列出全部个人词条（按最近使用倒序）
    func listUserWords() -> [IMEUserWord]
    /// 把当前整句预览直接上屏。
    /// 引擎不处理标点：输入中途按标点时，由键盘先调用它上屏整句，再自己插入对应的中文标点
    /// （见 Tests/Fixtures/commit_with_punctuation.json：把 "," 当字符送进引擎只会并入拼音串）。
    func commitFullSentence() -> IMEResult
    func currentView() -> IMEView
    /// AI 结果到达后重排候选并返回新视图
    func refreshAfterAI() -> IMEView
    /// 宿主输入框光标前的文本，作为整句解码和 AI 选词的上文。
    /// nil 的意思是「沿用引擎自己记下的、之前输入框里的上屏历史」，不是「没有上文」：
    /// 一段输入开始时键盘刚问过宿主，宿主给 nil（空输入框通常如此）要传 ""
    func setContext(_ textBeforeCursor: String?)
    /// 取消当前输入
    func reset()
    /// 导出当前未完成组合的快照 JSON（用于切换应用、截图或键盘收起后回到同一输入框时恢复）；空闲时返回 nil
    func compositionSnapshot() -> String?
    /// 从 compositionSnapshot() 导出的快照恢复未完成组合
    func restoreComposition(_ snapshot: String) -> IMEResult
    var isComposing: Bool { get }
    /// 当前是否处于英文直通模式
    var isEnglishMode: Bool { get }

    /// AI 异步结果就绪（主线程回调）。收到后调用 refreshAfterAI 并刷新界面
    var onAsyncUpdate: (() -> Void)? { get set }
    /// 引擎请求宿主选词（主线程回调）。没有设置时引擎不会发请求
    var onChoiceRequest: ((IMEChoiceRequest) -> Void)? { get set }
    /// 引擎作废了编号为 id 的选词请求（输入结束、被新请求取代、换了后端；主线程回调）。
    /// 收到后可以中止对应的计算，不必也不应再 deliverChoice。可能先于同一编号的请求到达
    var onChoiceCancel: ((UInt64) -> Void)? { get set }
    /// 交回选词结果；text 为 nil 表示放弃（超时、模型不可用、被新输入取代）
    func deliverChoice(id: UInt64, text: String?)

    /// 应用设置（模糊音等）。键盘每次出现时调用一次
    func apply(_ settings: IMESettings)
    /// 个人词库文件被别的键盘进程改过就重新读入（返回 true）；没变、没启用持久化或读取失败返回 false。
    /// 键盘每次出现时、用户能上屏之前调用：否则这个引擎下次写盘会盖掉别的进程学到的词。
    /// 在调用线程上做文件 I/O（通常只是一次 stat）
    @discardableResult
    func reloadUserDictionaryIfChanged() -> Bool
    /// 导出个人词库中用于端侧语音识别偏置的词表
    func voiceVocabulary(limit: Int) -> [String]
    /// 用个人词库与系统词库对端侧语音识别结果做保守同音词纠错
    func correctVoiceTranscript(_ text: String) -> String
    /// 加载 / 卸载进程内的本地模型。加载可能耗时数百毫秒，调用方放到后台队列
    func loadLocalModel(at url: URL) throws
    func unloadLocalModel()
    var isLocalModelLoaded: Bool { get }
    /// 加载 / 卸载星语 Nova Lite（进程内 GPT-2 逐字 beam 整句生成）。
    /// 与本地重排模型互斥：Rust 层加载时会先卸掉另一个。默认实现给不需要本地模型的 mock。
    func loadNovaModel(model modelURL: URL, charmap charmapURL: URL, beamWidth: Int32, treeCap: Int32) throws
    func unloadNovaModel()
    var isNovaLoaded: Bool { get }
    /// 显式清掉 Nova 前缀树（切模型 / 手动重启时调用；普通上屏 / 取消 Rust 已自动异步清）
    func resetNovaTree()
    /// 引擎当前是否正在等待异步 AI 重排结果（仅用于匿名聚合耗时统计）
    var aiPending: Bool { get }
}

extension IMEEngine {
    /// 默认返回空池；仅 RustEngine 覆盖为引擎现算的完整备选。
    func novaBlockAltPool(start: Int, end: Int) -> [IMECandidateAlternative] { [] }
    var aiPending: Bool { false }
    func compositionSnapshot() -> String? { nil }
    func restoreComposition(_ snapshot: String) -> IMEResult { .passThrough }
    func selectT9Syllable(_ syllable: String, start: Int, end: Int) -> IMEResult { .passThrough }
    func predictNextWords(limit: Int) -> [String] { [] }
    func pickNovaChoice(visibleIndex: Int, start: Int, end: Int, from: Int, text: String) -> IMEResult {
        .update(currentView())
    }
    func canForgetCandidate(atVisibleIndex index: Int) -> Bool { false }
    func forgetCandidate(atVisibleIndex index: Int) -> (deleted: Bool, view: IMEView) {
        (false, currentView())
    }
    func canForgetNovaBlock(start: Int, end: Int, text: String) -> Bool { false }
    func forgetNovaBlock(start: Int, end: Int, text: String) -> (deleted: Bool, view: IMEView) {
        (false, currentView())
    }
    func clearUserMemory() -> IMEView { currentView() }
    @discardableResult
    func addUserWord(code: String, text: String) -> Bool { false }
    @discardableResult
    func removeUserWord(code: String, text: String) -> Bool { false }
    func listUserWords() -> [IMEUserWord] { [] }
    func voiceVocabulary(limit: Int) -> [String] { [] }
    func correctVoiceTranscript(_ text: String) -> String { text }
    func loadNovaModel(model modelURL: URL, charmap charmapURL: URL, beamWidth: Int32, treeCap: Int32) throws {}
    func unloadNovaModel() {}
    var isNovaLoaded: Bool { false }
    func resetNovaTree() {}
    /// 将引擎移交后台线程异步销毁前，在主线程提前摘除回调与引用
    func prepareForAsyncDispose() {}
}
