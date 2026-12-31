//! `ime-session`: 与平台无关的输入法按键状态机（从 `ime-tsf-win` 抽出，供 Windows TSF 与 iOS 键盘共用）
//!
//! 功能：
//! 1. **按键会话 (`KeySession`)**：
//!    处理 `A-Z`、数字键 `1-9` 选词、`Space` 首选上屏、`Enter` 原样字母上屏、`Tab` 采纳 AI Ghost Text 或切换英文候选、`Backspace` 退格、`Shift` 中英状态切换，
//!    以及拼音光标按音节移动、句中选词锁定、翻页与 AI 重排调用。
//! 2. **场景感知 (`detect_scene_from_process`)**：根据前台进程名识别应用场景（iOS 没有进程名，可直接用 `KeySession::set_scene`）。
//! 3. **候选框视图模型 (`CandidateWindowViewModel`)**：分页候选、Preedit 拼音串与 AI 语境提示标签。
//! 4. **触屏键盘入口**：按下标选词、设置页大小、由宿主注入光标前文本、直接设置场景、取消组合与查询组合状态。

use ime_ai::inprocess::ignoring_person;
use ime_ai::{DualModeAiOrchestrator, OpenAiCompatibleConfig, UserMemory};

pub mod emoji;
mod shuangpin;
use ime_core::shuangpin::{Reading, ShuangpinScheme, TypedPinyin};
use ime_core::user_dict::{SentenceChoice, UserWordRecord};
use ime_core::{AppScene, Candidate, FuzzyPinyinConfig, ImeCoreEngine, SegmentSpan, T9SyllableOption};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// 输入法全局持久化设置（保存于 `%LOCALAPPDATA%\RustAiPinyinIME\ime_config.json`）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImePersistentConfig {
    #[serde(default)]
    pub ai_config: OpenAiCompatibleConfig,
    #[serde(default)]
    pub fuzzy_config: FuzzyPinyinConfig,
}

impl ImePersistentConfig {
    pub fn default_config_path() -> PathBuf {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let dir = PathBuf::from(local_app_data).join("RustAiPinyinIME");
            let _ = std::fs::create_dir_all(&dir);
            return dir.join("ime_config.json");
        }
        PathBuf::from("ime_config.json")
    }

    pub fn load_or_default() -> Self {
        Self::load_from(&Self::default_config_path())
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::default_config_path())
    }

    /// 从指定路径读取配置（文件缺失或损坏时返回默认值）。iOS 等没有 `%LOCALAPPDATA%` 的平台
    /// 由宿主传入 App Group 容器内的路径
    pub fn load_from(path: &std::path::Path) -> Self {
        if let Ok(content) = std::fs::read_to_string(path) {
            if let Ok(cfg) = serde_json::from_str::<Self>(&content) {
                return cfg;
            }
        }
        Self::default()
    }

    /// 原子地保存配置到指定路径（先写临时文件再改名，自动创建上级目录）
    pub fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let json = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }
}

/// 虚拟按键枚举（对应 Win32 `WM_KEYDOWN` / `ITfKeyEventSink::OnKeyDown` 的 `WPARAM`）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualKey {
    Char(char),
    Digit(u8),
    Space,
    Enter,
    Backspace,
    Delete,
    Escape,
    Tab,
    Shift,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    CtrlLeft,
    CtrlRight,
    Home,
    End,
    Other(u32),
}

impl VirtualKey {
    /// 从 Windows 虚拟键码 `vk_code` 与 Shift 状态解析
    pub fn from_win32_vk(vk: u32, shift_pressed: bool) -> Self {
        Self::from_win32_vk_ex(vk, shift_pressed, false)
    }

    /// 从 Windows 虚拟键码 `vk_code`、Shift 与 Ctrl 状态解析
    pub fn from_win32_vk_ex(vk: u32, shift_pressed: bool, ctrl_pressed: bool) -> Self {
        match vk {
            0x41..=0x5A => {
                let base = (vk as u8 - 0x41) + if shift_pressed { b'A' } else { b'a' };
                Self::Char(base as char)
            }
            0xDE if !shift_pressed => Self::Char('\''), // 单引号手动分词符
            0x31..=0x39 if !shift_pressed => Self::Digit((vk - 0x30) as u8),
            0x20 => Self::Space,
            0x0D => Self::Enter,
            0x08 => Self::Backspace,
            0x2E => Self::Delete,
            0x1B => Self::Escape,
            0x09 => Self::Tab,
            0x10 | 0xA0 | 0xA1 => Self::Shift,
            0x21 | 0xBD => Self::PageUp,   // PageUp or '-'
            0x22 | 0xBB => Self::PageDown, // PageDown or '='
            0x26 => Self::Up,              // Up Arrow
            0x28 => Self::Down,            // Down Arrow
            0x25 if ctrl_pressed => Self::CtrlLeft,
            0x27 if ctrl_pressed => Self::CtrlRight,
            0x25 => Self::Left,  // Left Arrow
            0x27 => Self::Right, // Right Arrow
            0x24 => Self::Home,  // Home
            0x23 => Self::End,   // End
            other => Self::Other(other),
        }
    }
}

/// 候选框悬浮窗渲染所需的完整视图数据
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CandidateWindowViewModel {
    pub visible: bool,
    pub preedit_text: String,
    pub page_index: usize,
    pub page_size: usize,
    pub total_candidates: usize,
    pub visible_candidates: Vec<Candidate>,
    /// 当前页内通过上下键高亮的候选项下标 (`0..visible_candidates.len()`)
    pub selected_candidate_index: usize,
    /// 是否通过按上方向键 `↑` 选中了第 2 行的「整句」预览项（选中时按空格直接将整句上屏）
    #[serde(default)]
    pub full_sentence_selected: bool,
    pub active_scene_label: String,
    pub ai_semantic_hint: String,
    pub ghost_text_preview: Option<String>,
    /// 实时整句合成预览（即使光标移动到句中某个音节，也实时显示当前整句结果）
    pub composed_full_sentence: String,
    /// 整句预览中按「是否已手动选定锁定」切分的片段列表 `(segment_text, is_pinned)`，用于 UI 高亮已选定词
    #[serde(default)]
    pub full_sentence_parts: Vec<(String, bool)>,
    /// 首选整句拆解出的逐个拼音音节/英文词区间（用于在预编辑栏绘制音节与接收鼠标点击）
    pub syllable_spans: Vec<SegmentSpan>,
    /// 首选整句的分词块列表
    pub top_segments: Vec<SegmentSpan>,
    /// 当前拼音编辑光标在拼音里的精确字节偏移。拼音是 `input_buffer`，双拼时是换成的全拼（下面和上面的区间也是）
    pub cursor_byte_pos: usize,
    /// 当前光标所在的活跃音节下标（`Some(idx)` 时预编辑栏高亮该音节，且候选列表展示该音节对应的选词）
    pub active_syllable_index: Option<usize>,
    /// 触屏模式下正在原处改写的拼音字节区间 `[start, end)`（非空时，落在该区间内的音节及其对应预览文字高亮显示，
    /// 同时候选栏保持整句候选）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_byte_range: Option<(usize, usize)>,
    /// 九宫格（T9）模式下当前聚焦位置的可选拼音音节筛选列表（全键盘下为空）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub t9_syllables: Vec<T9SyllableOption>,
}

/// 未完成组合的轻量快照（用于宿主切换应用、截图或键盘收起后回到同一输入框时恢复选字状态）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompositionSnapshot {
    pub input_buffer: String,
    pub cursor_pos: usize,
    pub cursor_syllable_mode: bool,
    pub cursor_auto_advanced: bool,
    pub last_op_was_pinyin_edit: bool,
    pub had_auto_prefix_lock: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub touch_edit_range: Option<(usize, usize)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_segments: Vec<(usize, usize, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub t9_locked_syllables: Vec<(usize, usize, String)>,
    /// 见 `KeySession::t9_soft_anchors`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub t9_soft_anchors: Vec<(usize, usize, String)>,
    /// 见 `KeySession::t9_touch_hints`：`(位置, 邻键, 罚分)`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub t9_touch_hints: Vec<(usize, u8, f32)>,
    /// 见 `KeySession::t9_sidebar_hint_pos`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t9_sidebar_hint_pos: Option<usize>,
    /// 见 `KeySession::shown_at_pick`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shown_at_pick: Vec<SegmentSpan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_context: Option<String>,
    /// 拍快照时所处的输入模式（`Some(true)` = 九宫格 T9，`Some(false)` = 26 键全拼，`None` = 旧版快照按内容推断）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t9_mode: Option<bool>,
    /// 拍快照时的双拼方案（`None` = 全拼）。上面的位置都是按键位置，换了方案不能恢复
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shuangpin: Option<String>,
    /// 见 `KeySession::key_breaks`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_breaks: Vec<usize>,
    /// 见 `KeySession::english_keys`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub english_keys: Vec<(usize, usize)>,
}

/// TSF 按键处理后的动作响应（对应 `ITfKeyEventSink` 的 `*pfEaten` 与 `ITfComposition` 提交）
#[derive(Debug, Clone, PartialEq)]
pub enum KeyAction {
    /// 拦截按键（`*pfEaten = TRUE`），更新预编辑串与悬浮候选窗
    EatAndUpdateUi(CandidateWindowViewModel),
    /// 拦截按键（`*pfEaten = TRUE`），将最终选定文本写入目标应用程序文档并关闭候选窗
    EatAndCommit {
        committed_text: String,
        ghost_text: Option<String>,
    },
    /// 放行按键（`*pfEaten = FALSE`），交由目标应用程序直接处理
    PassThrough,
}

/// 根据前台进程可执行文件名自动识别应用场景（L3 场景感知）
pub fn detect_scene_from_process(exe_name: &str) -> AppScene {
    let lower = exe_name.trim().to_ascii_lowercase();
    if [
        "code.exe",
        "cursor.exe",
        "rustrover64.exe",
        "idea64.exe",
        "pycharm64.exe",
        "devenv.exe",
        "windowsterminal.exe",
        "powershell.exe",
        "cmd.exe",
        "nvim.exe",
        "wezterm-gui.exe",
    ]
    .iter()
    .any(|&p| lower.contains(p))
    {
        AppScene::CodeEditor
    } else if [
        "wechat.exe",
        "weixin.exe",
        "qq.exe",
        "feishu.exe",
        "lark.exe",
        "telegram.exe",
        "discord.exe",
        "slack.exe",
    ]
    .iter()
    .any(|&p| lower.contains(p))
    {
        AppScene::Chat
    } else if [
        "texstudio.exe",
        "overleaf",
        "matlab.exe",
        "mathematica.exe",
        "zotero.exe",
    ]
    .iter()
    .any(|&p| lower.contains(p))
    {
        AppScene::Academic
    } else if ["winword.exe", "wps.exe", "notion.exe", "obsidian.exe"]
        .iter()
        .any(|&p| lower.contains(p))
    {
        AppScene::Document
    } else {
        AppScene::General
    }
}

/// 上屏历史 / 宿主上文保留的最大字符数
const HISTORY_MAX_CHARS: usize = 64;

/// 兜底候选（[`KeySession::raw_candidate`]）的标签
const UNDECODED_TAG: &str = "[原样]";

/// 交给 AI 调度器的某个候选文本的个人记忆：记忆强度，以及这个词有没有主动改选过
/// （调度器据此给主动改选过的词乘 [`ime_ai::EXPLICIT_CHOICE_PRIOR_FACTOR`]，为什么区分见
/// [`ime_ai::USER_PRIOR_WEIGHT`] 的说明）。
///
/// 先查键入编码下的记录。简拼输入（如 `wzj`）时，解码器还会把用户用全拼输入过的词（`wenzhaiji` 下的「文摘集」）
/// 召回到首位，那条记录存在全拼编码下，用键入编码查不到。`jianpin` 是 [`ime_core::UserDict::jianpin_matches`]
/// 对键入编码的结果（记忆强度已按时间衰减，简拼前缀匹配再乘 0.85；主动改选次数原样保留）：
/// 键入编码下的那条与这个词的所有简拼匹配记录里，取先验（[`UserMemory::prior`]）最强的那条。
///
/// 不能每个词只看简拼召回里排在最前的一条（[`ime_core::UserDict::top_jianpin_records`] 就是这样去重的）：
/// 在简拼下空格上屏过几次之后，键入编码自己的那条记录推导出的简拼也是 `wzj`，记忆强度更高、排在前面，
/// 会把用户用全拼主动改选的那条连同主动改选的倍数一起挡掉。
///
/// 返回的是先验最强的那一条记录，[`ime_ai::ChooserMemoryPolicy::Contested`] 和 `Taught` 判断「近期用过」「教过」时
/// 读的也是这一条的记忆强度和主动改选标记：一条很久以前主动改选的记录（先验 3 × 0.5）赢过一条近期空格上屏的记录（1.3）时，这个词在 Contested
/// 的计数里按 0.5 算、不算近期用过。只有简拼输入、而且两条记录恰好落在这个强度区间时才会这样，影响的只是要不要
/// 问 Apple 端侧模型，所以没有为此再拆一个字段
fn user_memory(
    user_dict: &ime_core::UserDict,
    code: &str,
    text: &str,
    jianpin: &[UserWordRecord],
) -> UserMemory {
    let direct = UserMemory {
        boost: user_dict.user_boost(code, text),
        explicit: user_dict.explicit_choice_count(code, text) > 0,
    };
    jianpin
        .iter()
        .filter(|r| r.text == text)
        .map(|r| UserMemory {
            boost: r.dynamic_score,
            explicit: r.explicit_count > 0,
        })
        .fold(direct, |best, m| if m.prior() > best.prior() { m } else { best })
}

/// 和改过的整句只差在「他」「她」「它」的句子，记忆强度比那一句少多少（折算成先验是 3 nat）。
///
/// 内容一样、只是指谁不同，上文说得清楚时该听上文的。改过一句之后（Qwen2.5-0.5B，全键盘）：
///
/// | 差距（nat） | 0 | 1 | 2 | **3** | 只有改过的那句有记忆 |
/// |---|---|---|---|---|---|
/// | 上文看不出是谁，首选还是改过的那句（共 65） | 18 | 36 | 51 | **58** | 64 |
/// | 上文说明是另一个人，首选换成另一句（共 13） | 11 | 11 | 9 | **8** | 2 |
const OTHER_PERSON_BOOST_GAP: f32 = 4.0;

/// 去掉全部空白字符（比较整句与词块时忽略中英混排的显示用空格）
fn strip_whitespace(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// TSF 文本输入会话状态机（遵循主流输入法标准逻辑：拼音光标移动 + 光标处直接增删改拼音 + 光标音节联动选词）
pub struct KeySession {
    pub core: ImeCoreEngine,
    pub ai: DualModeAiOrchestrator,
    pub english_passthrough_mode: bool,
    pub input_buffer: String,
    /// 当前拼音光标在 `input_buffer` 中的字节位置 (`0..=input_buffer.len()`)
    pub cursor_pos: usize,
    /// 是否处于单音节光标聚焦选词状态（移动左右键或点击音节时激活，回到句尾时归零）
    pub cursor_syllable_mode: bool,
    /// 当前光标是否因选定前缀词而自动推进至下一个未锁定音节（若是，继续输入新拼音字母时应追加到句尾，而非插入在光标处）
    pub cursor_auto_advanced: bool,
    /// 最近一次操作是否为在句中直接修改拼音字母（若是，按空格可直接将修正后的整句上屏）
    pub last_op_was_pinyin_edit: bool,
    /// 本轮输入是否因光标跳到非句首音节选词而自动锁定了光标前未手动选择的默认前缀
    pub had_auto_prefix_lock: bool,
    pub current_candidates: Vec<Candidate>,
    pub current_page: usize,
    pub page_size: usize,
    /// 当前页面中由上下方向键选中的高亮候选词下标 (`0..page_size`)
    pub selected_candidate_index: usize,
    /// 当前是否通过按上方向键 `↑` 将焦点移到了「整句」行（为 `true` 时按空格直接整句上屏，按 `↓` 回到候选词列表）
    pub full_sentence_selected: bool,
    pub committed_history: String,
    /// 宿主提供的光标前文本（如 iOS 的 `documentContextBeforeInput`）。为 `Some` 时取代 `committed_history`
    /// 作为解码与 AI 重排的上文；为 `None`（Windows 默认）时沿用会话自己的上屏历史。见 `set_context_before_cursor`
    pub host_context: Option<String>,
    pub pending_ghost_text: Option<String>,
    pub active_scene: AppScene,
    pub last_ai_hint: String,
    /// 用户在句中选词锁定的片段：`start_byte -> (end_byte, replacement_text)`
    pub pinned_segments: HashMap<usize, (usize, String)>,
    /// 选词时显示着的整句，每个字一段；锁定了词块的地方，是选之前显示的字。只在有锁定的词块时有用：
    /// - 没有选的字多半是对的，重新算的时候尽量不动（[`ime_core::UserPicks`]）；
    /// - 选的和原来显示的一样，说明只是逐段接受，上屏不算主动改选（[`Self::picks_changed_text`]）
    shown_at_pick: Vec<SegmentSpan>,
    /// 当前首选整句合成文本
    pub last_full_sentence: String,
    /// 当前首选整句的词级片段列表
    pub last_full_segments: Vec<SegmentSpan>,
    /// 当前首选整句的逐音节区间列表
    pub last_syllable_spans: Vec<SegmentSpan>,
    /// 是否启用 AI Ghost Text 续写（按 Tab 采纳）。全局版默认关闭，避免在真实应用中劫持 Tab 键
    pub ghost_text_enabled: bool,
    /// 是否启用纠正记忆：用户没要首选、改成了别的词或整句（点选的，或者一段段拼出来的）时，记住这次选择。
    /// - 以后在同样的上文末尾输入同样的拼音，直接把它排在首位（标签 `[记忆·上文]`，大模型不再改动它）；
    /// - 5 个字以上的整句换了上文也排在首位（标签 `[记忆·整句]`）：没有上文时就是它，有上文时大模型把这份记忆当先验再裁决。
    ///
    /// 默认关闭（Windows 版行为不变），iOS 键盘打开
    pub context_memory_enabled: bool,
    /// 是否在常用词候选后面跟上对应的表情（见 [`emoji`]）。默认关闭（Windows 版行为不变），iOS 键盘打开
    pub emoji_candidates_enabled: bool,
    /// 触屏的音节选字与改写方式（iOS 键盘打开，Windows 版默认关闭）：
    /// - 点了某个音节后直接按字母键，会删掉被选中的这个音节，在原位置改写新输入的拼音；
    /// - 在点的音节上选了字之后回到整句，不再自动跳到别的未选音节；由用户看整句候选决定上屏，还是接着点别的音节。
    ///   选到了句尾、而且整句都已选定时照常直接上屏；
    /// - 点着一个已选定的音节按退格，撤销这个音节上的选字（光标留在这个音节上，可以重选）。
    /// 关闭时（键盘的逐段选词）：字母在光标处插入；选完跳到第一个未选音节；退格撤销紧挨在光标左边的选字
    pub touch_syllable_editing: bool,
    /// 触屏模式下点选音节后直接按字母改写时，记录本次改写拼音在 `input_buffer` 中的字节区间 `(start, end)`
    pub touch_edit_range: Option<(usize, usize)>,
    /// 是否处于九宫格（T9 2–9 数字键）中文拼音输入模式（默认关闭，仅触屏九宫格开启）
    pub t9_mode: bool,
    /// 九宫格音节筛选栏锁定的音节：`start_byte -> (end_byte, syllable)`
    pub t9_locked_syllables: HashMap<usize, (usize, String)>,
    /// 九宫格修正中间错音节时，为 `0..start` 区间内先前展示且未锁定的前缀音节记录的软锚定偏好（防止前缀汉字漂移）
    t9_soft_anchors: HashMap<usize, (usize, String)>,
    /// 九宫格锁定完整音节后的侧栏焦点推进提示位置（向后顺延至下一未锁音节，避免回跳至句首）
    t9_sidebar_hint_pos: Option<usize>,
    /// 九宫格按键边缘落点邻键提示：`byte_pos -> (alt_digit, penalty)`
    t9_touch_hints: HashMap<usize, (u8, f32)>,
    /// 当前这次 T9 按键携带的待绑定落点提示（仅在 `process_t9_char_with_touch` 期间生效）
    pending_t9_touch_hint: Option<(u8, f32)>,
    /// 九宫格音节筛选栏当前展示的可选音节列表
    pub last_t9_syllables: Vec<T9SyllableOption>,
    /// 全键盘的双拼方案，`None` 是全拼。见 [`Self::set_pinyin_scheme`]
    shuangpin: Option<&'static ShuangpinScheme>,
    /// 双拼：在句子中间改过按键、选过字以后，这些按键位置一定是音节的开头
    key_breaks: Vec<usize>,
    /// 双拼：同上，这几段按键（起止位置）一定是英文
    english_keys: Vec<(usize, usize)>,
    /// 双拼：改了按键、还没重读时，按键没有动过的音节
    unchanged_units: Vec<ime_core::shuangpin::Unit>,
    /// 双拼：刚插在句中两个音节之间的那个键的位置，还没重读
    inserted_key: Option<usize>,
    /// 双拼：`input_buffer` 换成的全拼，每次重算时更新；全拼和九宫格是 `None`
    reading: Option<Reading>,
}

impl KeySession {
    pub fn new(core: ImeCoreEngine, ai: DualModeAiOrchestrator) -> Self {
        Self {
            core,
            ai,
            english_passthrough_mode: false,
            input_buffer: String::new(),
            cursor_pos: 0,
            cursor_syllable_mode: false,
            cursor_auto_advanced: false,
            last_op_was_pinyin_edit: false,
            had_auto_prefix_lock: false,
            current_candidates: Vec::new(),
            current_page: 0,
            page_size: 5,
            selected_candidate_index: 0,
            full_sentence_selected: false,
            committed_history: String::new(),
            host_context: None,
            pending_ghost_text: None,
            active_scene: AppScene::General,
            last_ai_hint: String::new(),
            pinned_segments: HashMap::new(),
            shown_at_pick: Vec::new(),
            last_full_sentence: String::new(),
            last_full_segments: Vec::new(),
            last_syllable_spans: Vec::new(),
            ghost_text_enabled: true,
            context_memory_enabled: false,
            emoji_candidates_enabled: false,
            touch_syllable_editing: false,
            touch_edit_range: None,
            t9_mode: false,
            t9_locked_syllables: HashMap::new(),
            t9_soft_anchors: HashMap::new(),
            t9_sidebar_hint_pos: None,
            t9_touch_hints: HashMap::new(),
            pending_t9_touch_hint: None,
            last_t9_syllables: Vec::new(),
            shuangpin: None,
            key_breaks: Vec::new(),
            english_keys: Vec::new(),
            unchanged_units: Vec::new(),
            inserted_key: None,
            reading: None,
        }
    }

    /// 当焦点窗口切换时更新当前进程场景（例如在 IDE 中自动调整英文权重与空格策略）
    /// 同时清空上文语境，避免把微信里的聊天内容带进 VS Code 的选词判断
    pub fn on_foreground_process_changed(&mut self, process_name: &str) {
        self.active_scene = detect_scene_from_process(process_name);
        self.committed_history.clear();
        self.host_context = None;
        self.pending_ghost_text = None;
    }

    // ------------------------------------------------------------------
    // 触屏键盘（iOS）入口：均为对既有状态的薄封装，不改变按键路径的行为
    // ------------------------------------------------------------------

    /// 当前正在组合（输入缓冲非空）。便宜的 O(1) 查询，宿主据此决定是否显示候选栏、是否拦截退格等
    pub fn is_composing(&self) -> bool {
        !self.input_buffer.is_empty()
    }

    /// 取消当前组合：清空拼音缓冲、锁定词块、候选与翻页状态，并丢弃待采纳的 Ghost Text。
    /// 不上屏任何内容；不改变中英模式、场景与上文
    pub fn cancel_composition(&mut self) {
        self.reset_input_state();
        self.pending_ghost_text = None;
    }

    /// 导出当前未上屏组合的快照；当前没有正在组合的输入时返回 `None`
    pub fn composition_snapshot(&self) -> Option<CompositionSnapshot> {
        if self.input_buffer.is_empty() {
            return None;
        }
        let sorted = |ranges: &HashMap<usize, (usize, String)>| {
            let mut list: Vec<_> = ranges.iter().map(|(&s, (e, text))| (s, *e, text.clone())).collect();
            list.sort_by_key(|&(s, _, _)| s);
            list
        };
        let mut t9_touch_hints: Vec<_> =
            self.t9_touch_hints.iter().map(|(&pos, &(digit, penalty))| (pos, digit, penalty)).collect();
        t9_touch_hints.sort_by_key(|&(pos, _, _)| pos);
        Some(CompositionSnapshot {
            input_buffer: self.input_buffer.clone(),
            cursor_pos: self.cursor_pos.min(self.input_buffer.len()),
            cursor_syllable_mode: self.cursor_syllable_mode,
            cursor_auto_advanced: self.cursor_auto_advanced,
            last_op_was_pinyin_edit: self.last_op_was_pinyin_edit,
            had_auto_prefix_lock: self.had_auto_prefix_lock,
            touch_edit_range: self.touch_edit_range,
            pinned_segments: sorted(&self.pinned_segments),
            t9_locked_syllables: sorted(&self.t9_locked_syllables),
            t9_soft_anchors: sorted(&self.t9_soft_anchors),
            t9_touch_hints,
            t9_sidebar_hint_pos: self.t9_sidebar_hint_pos,
            shown_at_pick: self.shown_at_pick.clone(),
            // 快照会落盘，不带输入框里光标前的文字（隐私）；恢复时由宿主先按当前输入框设置上文
            host_context: None,
            t9_mode: Some(self.t9_mode),
            shuangpin: self.shuangpin_scheme().map(|scheme| scheme.id.to_string()),
            key_breaks: self.key_breaks.clone(),
            english_keys: self.english_keys.clone(),
        })
    }

    /// 从快照恢复未上屏的组合并重算候选；快照为空、非法或与当前布局（全键盘/九宫格）、拼音方案不匹配时返回 `None`
    pub fn restore_composition_snapshot(
        &mut self,
        snapshot: CompositionSnapshot,
    ) -> Option<CandidateWindowViewModel> {
        if snapshot.input_buffer.is_empty() || !snapshot.input_buffer.is_ascii() {
            return None;
        }
        let buf_is_t9 = ime_core::t9::is_t9_input(&snapshot.input_buffer);
        let buf_has_t9_digit = snapshot
            .input_buffer
            .bytes()
            .any(ime_core::t9::is_t9_digit);
        let buf_has_alpha = snapshot
            .input_buffer
            .bytes()
            .any(|b| b.is_ascii_alphabetic());
        if buf_has_t9_digit && buf_has_alpha {
            return None;
        }
        let snapshot_is_t9 = match snapshot.t9_mode {
            Some(true) => {
                if !buf_is_t9 {
                    return None;
                }
                true
            }
            Some(false) => {
                if buf_is_t9 {
                    return None;
                }
                false
            }
            None => {
                if buf_is_t9 {
                    true
                } else if buf_has_alpha {
                    false
                } else {
                    return None;
                }
            }
        };
        if snapshot_is_t9 != self.t9_mode || snapshot.shuangpin.as_deref() != self.shuangpin_scheme().map(|s| s.id) {
            return None;
        }
        self.reset_input_state();
        self.pending_ghost_text = None;
        self.english_passthrough_mode = false;
        let n = snapshot.input_buffer.len();
        self.input_buffer = snapshot.input_buffer;
        self.cursor_pos = snapshot.cursor_pos.min(n);
        self.cursor_syllable_mode = snapshot.cursor_syllable_mode;
        self.cursor_auto_advanced = snapshot.cursor_auto_advanced;
        self.last_op_was_pinyin_edit = snapshot.last_op_was_pinyin_edit;
        self.had_auto_prefix_lock = snapshot.had_auto_prefix_lock;
        self.touch_edit_range = snapshot
            .touch_edit_range
            .map(|(s, e)| (s.min(n), e.min(n)))
            .filter(|&(s, e)| s <= e);
        for (saved, ranges) in [
            (snapshot.pinned_segments, &mut self.pinned_segments),
            (snapshot.t9_locked_syllables, &mut self.t9_locked_syllables),
            (snapshot.t9_soft_anchors, &mut self.t9_soft_anchors),
        ] {
            for (s, e, text) in saved {
                let overlaps = ranges.iter().any(|(&ps, &(pe, _))| s < pe && ps < e);
                if s < e && e <= n && !text.is_empty() && !overlaps {
                    ranges.insert(s, (e, text));
                }
            }
        }
        self.t9_touch_hints = snapshot
            .t9_touch_hints
            .into_iter()
            .filter(|&(pos, digit, penalty)| pos < n && ime_core::t9::is_t9_digit(digit) && penalty >= 0.0)
            .map(|(pos, digit, penalty)| (pos, (digit, penalty)))
            .collect();
        self.t9_sidebar_hint_pos = snapshot.t9_sidebar_hint_pos.filter(|&pos| pos <= n);
        self.shown_at_pick = snapshot.shown_at_pick;
        self.key_breaks = snapshot.key_breaks;
        self.english_keys = snapshot.english_keys;
        self.english_keys.retain(|&(s, e)| s < e && e <= n);
        if let Some(ctx) = snapshot.host_context {
            self.set_context_before_cursor(&ctx);
        }
        self.recompute_candidates();
        Some(self.build_view_model())
    }

    /// 切换是否使用九宫格（T9）输入模式；状态切换时清空未完成的编码，避免数字串与全拼字母串混用
    pub fn set_t9_mode(&mut self, enabled: bool) {
        if self.t9_mode == enabled {
            return;
        }
        self.t9_mode = enabled;
        if !self.input_buffer.is_empty() {
            self.reset_input_state();
        }
    }

    /// 处理带触屏边缘落点邻键提示的九宫格数字按键（`alt_digit` 为 `Some(b'2'..=b'9')` 时附带邻键纠偏权重）
    pub fn process_t9_char_with_touch(
        &mut self,
        digit: char,
        alt_digit: Option<u8>,
        alt_penalty: f32,
    ) -> KeyAction {
        self.pending_t9_touch_hint = alt_digit
            .filter(|&d| ime_core::t9::is_t9_digit(d) && d as char != digit && alt_penalty.is_finite())
            .map(|d| (d, alt_penalty));
        let action = self.process_key(VirtualKey::Char(digit));
        self.pending_t9_touch_hint = None;
        action
    }

    /// 当前正在组合的缓冲是否为九宫格数字输入
    #[inline]
    pub fn is_t9_composing(&self) -> bool {
        ime_core::t9::is_t9_input(&self.input_buffer)
    }

    /// 判断当前九宫格待提交结果是否混入了内部兜底原始数字（例如空音节无匹配时的 `"6 8 6"` 或 `"你 6 8 6"`）。
    /// 九宫格只有显式上划数字或数字页点按才会输出数字，组合态的空格/回车/选词绝不能把内部数字编码静默提交。
    fn is_t9_raw_digit_fallback(&self, text: &str, spans: &[SegmentSpan]) -> bool {
        // 一条候选也解不出来时，兜底候选是锁定的字唯一的出路，要能上屏
        if !self.is_t9_composing() || self.shows_raw_candidate() {
            return false;
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return true;
        }
        if trimmed
            .bytes()
            .all(|b| ime_core::t9::is_t9_digit(b) || b == b' ' || b == b'\'')
        {
            return true;
        }
        spans.iter().any(|sp| {
            !sp.text.is_empty()
                && sp.text.bytes().all(ime_core::t9::is_t9_digit)
                && sp.code_key.bytes().all(ime_core::t9::is_t9_digit)
        })
    }

    /// 九宫格音节筛选栏点选某个音节：未锁定时锁定该区间为指定音节，再次点选已锁定音节则解锁
    pub fn select_t9_syllable(
        &mut self,
        syllable: &str,
        start: usize,
        end: usize,
    ) -> CandidateWindowViewModel {
        let n = self.input_buffer.len();
        if !self.is_t9_composing() || syllable.is_empty() || start >= end || end > n {
            return self.build_view_model();
        }
        let canon = ime_core::pinyin::canonical_syllable(syllable).to_string();
        if self
            .t9_locked_syllables
            .get(&start)
            .is_some_and(|(le, ls)| *le == end && ls == &canon)
        {
            self.t9_locked_syllables.remove(&start);
            self.t9_soft_anchors
                .retain(|&s, &mut (e, _)| e <= start || s >= end);
            if self.t9_locked_syllables.is_empty() {
                self.t9_soft_anchors.clear();
            }
            self.t9_sidebar_hint_pos = Some(start);
        } else {
            // 仅在存在可用字词路径时允许锁定完整音节，杜绝锁定空音节（如 `nun`、基础词库单输 `lve`/`nve`/`rua`）后无字可解
            let is_initial_lock = ime_core::t9::is_t9_initial_prefix_lock(&canon);
            if !is_initial_lock
                && !ime_core::t9::t9_complete_syllable_has_lexicon_path(
                    &self.input_buffer,
                    start,
                    end,
                    &canon,
                    &self.core.lexicon,
                )
            {
                return self.build_view_model();
            }
            // 用户点选修正非首音节（`start > 0`）时，将 `0..start` 区间内当前已展示且未锁定的前缀音节记入软锚定偏好：
            // 避免新锁定的中间音节与前段裸数字拼出高频跨界词（如 `放回自己吧` 锁 `gui` 突变成 `当归自己吧`、`比例篱笆` 锁 `ji` 变成 `刺激篱笆`）；
            // 若用户随后主动点击前序音节改音，下方 `retain` 会自动解除对应区间的软锚定，零阻碍。
            if start > 0 {
                for sp in &self.last_syllable_spans {
                    if sp.end <= start && sp.start < sp.end {
                        let already_locked = self
                            .t9_locked_syllables
                            .iter()
                            .any(|(&ls, &(le, _))| sp.start < le && sp.end > ls);
                        let already_pinned = self
                            .pinned_segments
                            .iter()
                            .any(|(&ps, &(pe, _))| sp.start < pe && sp.end > ps);
                        let overlaps_anchor = self
                            .t9_soft_anchors
                            .iter()
                            .any(|(&as_s, &(as_e, _))| sp.start < as_e && sp.end > as_s);
                        if !already_locked && !already_pinned && !overlaps_anchor {
                            let sp_canon = ime_core::pinyin::canonical_syllable(
                                sp.code_key.trim_matches('\''),
                            );
                            if !sp_canon.is_empty()
                                && ime_core::pinyin::is_valid_or_alias_syllable(sp_canon)
                            {
                                self.t9_soft_anchors
                                    .insert(sp.start, (sp.end, sp_canon.to_string()));
                            }
                        }
                    }
                }
            }
            self.t9_soft_anchors
                .retain(|&s, &mut (e, _)| e <= start || s >= end);
            self.t9_locked_syllables
                .retain(|&s, &mut (e, _)| e <= start || s >= end);
            self.t9_locked_syllables.insert(start, (end, canon));
            self.pinned_segments
                .retain(|&s, &mut (e, _)| e <= start || s >= end);
            if is_initial_lock {
                self.t9_sidebar_hint_pos = Some(start);
            } else {
                self.t9_sidebar_hint_pos = Some(end.min(n));
                if self.cursor_syllable_mode && self.cursor_pos >= start && self.cursor_pos < end {
                    self.cursor_syllable_mode = false;
                    self.cursor_pos = n;
                }
            }
        }
        self.current_page = 0;
        self.selected_candidate_index = 0;
        self.full_sentence_selected = false;
        self.recompute_candidates();
        self.build_view_model()
    }

    /// 空闲态结合光标前上文（Bigram + 个人习惯 + 高频起手词）预测可直接点选的联想词列表；
    /// 当已挂载进程内本地模型且处于空闲态时，立即返回 Bigram 首帧并在后台异步完成前 8 项长度归一化重排，
    /// 完成后通过既有 `async_notify_callback` 通知界面刷新（再次调用即命中缓存零延迟返回）。
    pub fn predict_idle_candidates(&self, limit: usize) -> Vec<String> {
        if limit == 0 {
            return Vec::new();
        }
        let ctx = self.context_before_cursor();
        let fetch_limit = limit.max(ime_ai::SCORING_POOL_MAX);
        let base = self.core.predict_next_words(ctx, fetch_limit);
        if self.input_buffer.is_empty() && base.len() >= 2 {
            let protected = usize::from(self.core.has_user_next_word_habit(ctx, &base[0]));
            if let Some(reranked) = self.ai.rerank_next_words_async(ctx, &base, protected) {
                return reranked.into_iter().take(limit).collect();
            }
        }
        base.into_iter().take(limit).collect()
    }

    /// 空闲态下一词异步重排是否仍在等待后台本地模型返回
    pub fn idle_next_words_ai_pending(&self) -> bool {
        self.ai.inprocess_next_words_pending()
    }

    /// 直接设置应用场景（iOS 没有前台进程名，由宿主按输入框类型等自行决定）。
    /// 与 `on_foreground_process_changed` 不同，不清空上文；组合中会立即按新场景重算候选
    pub fn set_scene(&mut self, scene: AppScene) {
        if self.active_scene == scene {
            return;
        }
        self.active_scene = scene;
        if !self.input_buffer.is_empty() {
            self.recompute_candidates();
        }
    }

    /// 设置每页候选数（至少为 1）。组合中会重新分页，并尽量保持当前高亮的候选仍然是高亮项
    pub fn set_page_size(&mut self, page_size: usize) {
        let page_size = page_size.max(1);
        if page_size == self.page_size {
            return;
        }
        let global = self.current_page * self.page_size + self.selected_candidate_index;
        self.page_size = page_size;
        self.current_page = global / page_size;
        self.selected_candidate_index = global % page_size;
    }

    /// 由宿主提供光标前文本作为解码与 AI 重排的上文（取末尾 64 个字符，与上屏历史的长度上限一致）。
    /// 一旦设置，即使为空串也会取代 `committed_history`（文本框确实是空的）；
    /// 之后每次上屏的文字会同步追加到它后面，直到宿主再次调用本方法或 `clear_context_before_cursor`。
    /// 不会立即重算当前候选；需要时调用 `refresh_candidates`
    pub fn set_context_before_cursor(&mut self, text: &str) {
        self.host_context = Some(Self::tail_chars(text, HISTORY_MAX_CHARS));
    }

    /// 撤销宿主提供的上文，回到使用会话自己的上屏历史
    pub fn clear_context_before_cursor(&mut self) {
        self.host_context = None;
    }

    /// 解码与重排实际使用的上文：宿主提供的光标前文本优先，否则是会话自己的上屏历史
    pub fn context_before_cursor(&self) -> &str {
        self.host_context
            .as_deref()
            .unwrap_or(&self.committed_history)
    }

    /// 选定当前页内第 `visible_idx` 个候选（从 0 起，与数字键 `1-9` 等价，但不限于 9 个）。
    /// 无组合时放行；下标超出当前页时只刷新视图，不做任何改动
    pub fn select_visible_candidate(&mut self, visible_idx: usize) -> KeyAction {
        if self.input_buffer.is_empty() {
            return KeyAction::PassThrough;
        }
        self.full_sentence_selected = false;
        if visible_idx >= self.visible_candidate_count() {
            return KeyAction::EatAndUpdateUi(self.build_view_model());
        }
        self.commit_candidate_at_visible_index(visible_idx)
    }

    /// 选定候选列表中第 `global_idx` 个候选（跨页的全局下标，从 0 起）。
    /// 无组合时放行；下标越界时只刷新视图
    pub fn select_candidate(&mut self, global_idx: usize) -> KeyAction {
        if self.input_buffer.is_empty() {
            return KeyAction::PassThrough;
        }
        self.full_sentence_selected = false;
        self.commit_candidate_global_index(global_idx)
    }

    /// 取字符串末尾至多 `max_chars` 个字符
    fn tail_chars(text: &str, max_chars: usize) -> String {
        let total = text.chars().count();
        if total <= max_chars {
            return text.to_string();
        }
        text.chars().skip(total - max_chars).collect()
    }

    fn predict_ghost(&self) -> Option<String> {
        if !self.ghost_text_enabled {
            return None;
        }
        self.ai
            .local_engine
            .predict_next_ghost_text(self.context_before_cursor(), self.active_scene)
    }

    /// 计算当前光标 `cursor_pos` 对应的活跃音节下标
    /// 规则：光标位于某音节「前端或内部」时归属该音节（`|shi`、`s|hi`、`sh|i` 均高亮 `shi`），
    /// 与左方向键「按音节跳到音节最前端」配合：按 ← 跳到 `|shi` 即显示 `shi` 起始的候选词；
    /// 光标处于整串末尾（音节模式下）时归属最后一个音节。
    pub fn active_syllable_index(&self) -> Option<usize> {
        if self.input_buffer.is_empty() || self.last_syllable_spans.is_empty() {
            return None;
        }
        if self.touch_syllable_editing && self.touch_edit_range.is_some() {
            return None;
        }
        if self.last_op_was_pinyin_edit {
            if self.touch_syllable_editing || self.pinned_segments.is_empty() {
                return None;
            }
            let unpinned_start = self.first_unpinned_offset();
            if unpinned_start >= self.input_buffer.len() {
                return None;
            }
            return self
                .last_syllable_spans
                .iter()
                .position(|s| s.start <= unpinned_start && unpinned_start < s.end)
                .or_else(|| {
                    self.last_syllable_spans
                        .iter()
                        .position(|s| s.start >= unpinned_start)
                });
        }
        if !self.cursor_syllable_mode && self.cursor_pos >= self.input_buffer.len() {
            return None;
        }
        let pos = self.cursor_pos;
        if let Some(idx) = self
            .last_syllable_spans
            .iter()
            .position(|s| s.start <= pos && pos < s.end)
        {
            return Some(idx);
        }
        // 光标落在音节分隔符 `'` 上：归属其后的音节；落在末尾：归属最后一个音节
        self.last_syllable_spans
            .iter()
            .position(|s| s.start >= pos)
            .or(Some(self.last_syllable_spans.len() - 1))
    }

    /// 触屏模式下，当前高亮的是用户自己点的音节（不是选完字自动跳过去的，也不是改拼音后推出来的）
    fn on_tapped_syllable(&self) -> bool {
        self.touch_syllable_editing
            && self.touch_edit_range.is_none()
            && self.cursor_syllable_mode
            && !self.cursor_auto_advanced
            && !self.last_op_was_pinyin_edit
            && self.active_syllable_index().is_some()
    }

    /// 触屏模式下当前点选音节占用的字节数（双拼是换成的全拼的字母数）；未点选音节时返回 0。
    /// 用于判断继续输入字母改写该音节后是否超过总长度上限。
    pub fn tapped_syllable_byte_len(&self) -> usize {
        if !self.on_tapped_syllable() {
            return 0;
        }
        self.active_syllable_index()
            .and_then(|i| self.last_syllable_spans.get(i))
            .map_or(0, |s| self.pinyin_of_keys(s.start.min(s.end), s.end).len())
    }

    /// 光标左侧最近的音节起点（用于 ← 键按整音节跳跃）
    fn previous_syllable_start(&self, pos: usize) -> Option<usize> {
        self.last_syllable_spans
            .iter()
            .map(|s| s.start)
            .filter(|&s| s < pos)
            .max()
    }

    /// 鼠标点击预编辑栏中的第 `syl_idx` 个拼音音节（可选传入音节内部子偏移 `inner_byte_offset`）
    pub fn click_pinyin_syllable(&mut self, syl_idx: usize, inner_byte_offset: Option<usize>) {
        let Some(span) = self.last_syllable_spans.get(syl_idx).cloned() else {
            return;
        };
        let already_on_this_syl = self.active_syllable_index() == Some(syl_idx);
        let is_last = syl_idx + 1 == self.last_syllable_spans.len();
        if already_on_this_syl {
            if let Some(rel) = inner_byte_offset {
                // 再次点击同一音节：把光标放到点击处的字母间，仍停留在该音节内
                let max_pos = if is_last { span.end } else { span.end.saturating_sub(1) };
                self.cursor_pos = (span.start + rel).clamp(span.start, max_pos.max(span.start));
            } else {
                self.cursor_pos = span.start;
            }
        } else {
            // 首次点击某音节：光标置于该音节最前端（如 `|zuo`），展示 `zuo` 起始的候选词
            self.cursor_pos = span.start;
        }
        self.touch_edit_range = None;
        self.cursor_syllable_mode = true;
        self.cursor_auto_advanced = false;
        self.last_op_was_pinyin_edit = false;
        self.had_auto_prefix_lock = false;
        self.full_sentence_selected = false;
        self.current_page = 0;
        self.selected_candidate_index = 0;
        self.recompute_candidates();
    }

    /// 鼠标点击回到整句模式（或按 End 键跳回拼音末尾）
    pub fn return_cursor_to_end(&mut self) {
        self.cursor_pos = self.input_buffer.len();
        self.touch_edit_range = None;
        self.cursor_syllable_mode = false;
        self.cursor_auto_advanced = false;
        self.last_op_was_pinyin_edit = false;
        self.had_auto_prefix_lock = false;
        self.full_sentence_selected = false;
        self.current_page = 0;
        self.selected_candidate_index = 0;
        self.recompute_candidates();
    }

    /// 返回从 `from_pos` 起第一个还没选定的字母位置（若直至句尾均已锁定则返回 `self.input_buffer.len()`）。
    /// 锁定段和分词符可以交替出现（`xi'an` 两个字都锁定），要一直跳到真正没选的字母
    pub fn next_unpinned_offset_from(&self, from_pos: usize) -> usize {
        let n = self.input_buffer.len();
        let mut pos = from_pos.min(n);
        while pos < n {
            let pinned = self.pinned_segments.iter().find(|(&s, &(e, _))| s <= pos && pos < e);
            pos = match pinned {
                Some((_, &(end, _))) => end.min(n),
                None if self.input_buffer.as_bytes()[pos] == b'\'' => pos + 1,
                None => break,
            };
        }
        pos
    }

    /// 返回从句首 0 起连续已锁定前缀之后的第一个未锁定字节位置
    pub fn first_unpinned_offset(&self) -> usize {
        self.next_unpinned_offset_from(0)
    }

    /// 将已手动锁定的中文片段与剩余原始英文字母拼接（用于按 Enter 或 Shift 直接上屏时保留已锁定的词块）
    fn format_raw_with_pins(&self) -> String {
        if self.pinned_segments.is_empty() {
            return self.input_buffer.clone();
        }
        self.raw_segments_with_pins().iter().map(|s| s.text.as_str()).collect()
    }

    /// 锁定的词块和没选的字母照原样上屏，不学习
    fn commit_raw_with_pins(&mut self) -> KeyAction {
        let raw = self.format_raw_with_pins();
        self.reset_input_state();
        self.append_history(&raw);
        KeyAction::EatAndCommit {
            committed_text: raw,
            ghost_text: None,
        }
    }

    /// 锁定的词块和它们之间没选的字母，按顺序。
    /// 挨着锁定词块的分词符只是把它和旁边隔开，不是要打的字，去掉；字母之间的照原样
    fn raw_segments_with_pins(&self) -> Vec<SegmentSpan> {
        let n = self.input_buffer.len();
        let mut pins: Vec<(usize, usize, &str)> = self
            .pinned_segments
            .iter()
            .filter_map(|(&s, (e, txt))| {
                let s = s.min(n);
                let e = (*e).min(n);
                (s < e).then_some((s, e, txt.as_str()))
            })
            .collect();
        pins.sort_by_key(|&(s, _, _)| s);
        let mut out: Vec<SegmentSpan> = Vec::new();
        let push_letters = |out: &mut Vec<SegmentSpan>, start: usize, end: usize| {
            let raw = &self.input_buffer[start..end];
            let letters = raw.trim_matches('\'');
            if !letters.is_empty() {
                let start = start + (raw.len() - raw.trim_start_matches('\'').len());
                out.push(SegmentSpan {
                    start,
                    end: start + letters.len(),
                    text: letters.to_string(),
                    code_key: letters.to_string(),
                });
            }
        };
        let mut pos = 0usize;
        for (s, e, txt) in pins {
            if s < pos {
                continue;
            }
            push_letters(&mut out, pos, s);
            out.push(SegmentSpan {
                start: s,
                end: e,
                text: txt.to_string(),
                code_key: self.input_buffer[s..e].to_string(),
            });
            pos = e;
        }
        push_letters(&mut out, pos, n);
        out
    }

    /// 解码一条候选也没有时的兜底：锁定的字加照敲的字母。还有字母没上屏，候选栏就不能是空的。
    /// 选它和按回车一样
    fn raw_candidate(&self) -> Candidate {
        let spans = self.raw_segments_with_pins();
        Candidate {
            text: self.format_raw_with_pins(),
            preedit: spans.iter().map(|s| s.code_key.as_str()).collect::<Vec<_>>().join(" "),
            consumed_len: self.input_buffer.len(),
            l1_cost: 100.0,
            final_score: 0.0,
            ai_boosted: false,
            tag: UNDECODED_TAG.to_string(),
            pronunciation_hint: None,
            segments: spans.iter().map(|s| s.text.clone()).collect(),
            segment_spans: spans.clone(),
            syllable_spans: spans,
            l1_colloc_bonus: 0.0,
            l1_inferred_colloc_bonus: 0.0,
            l1_grammar_evidence: 0.0,
            l1_reading_penalty: 0.0,
            l1_change_cost: 0.0,
            trigram_score: None,
        }
    }

    /// 候选栏里是不是只有兜底候选
    fn shows_raw_candidate(&self) -> bool {
        self.current_candidates.first().is_some_and(|c| c.tag == UNDECODED_TAG)
    }

    /// 当在位置 `pos` 插入 `delta` 字节时，平移 `pos` 之后的已锁定分词块，并清除被插入点切开的锁定块
    fn shift_pins_on_insert(&mut self, pos: usize, delta: usize) {
        self.shift_breaks_on_insert(pos, delta);
        // 新字母可能接在前一个音节后面（`xia` + `n`），那个字不算；选定了的不会变
        let pins = &self.pinned_segments;
        let is_picked = |s: &SegmentSpan| pins.iter().any(|(&start, (end, _))| start <= s.start && *end == pos);
        self.shown_at_pick.retain(|s| s.end < pos || pos <= s.start || (s.end == pos && is_picked(s)));
        for s in self.shown_at_pick.iter_mut().filter(|s| pos <= s.start) {
            s.start += delta;
            s.end += delta;
        }
        let mut next = HashMap::new();
        for (&s, &(e, ref txt)) in &self.pinned_segments {
            if e <= pos {
                next.insert(s, (e, txt.clone()));
            } else if s >= pos {
                next.insert(s + delta, (e + delta, txt.clone()));
            }
            // 若 s < pos && e > pos，说明用户在锁定词内部插入了新拼音字母，自动解除该词锁定以便重新解码
        }
        self.pinned_segments = next;
        let mut next_locks = HashMap::new();
        for (&s, &(e, ref syl)) in &self.t9_locked_syllables {
            if e <= pos {
                next_locks.insert(s, (e, syl.clone()));
            } else if s >= pos {
                next_locks.insert(s + delta, (e + delta, syl.clone()));
            }
        }
        self.t9_locked_syllables = next_locks;
        let mut next_anchors = HashMap::new();
        for (&s, &(e, ref syl)) in &self.t9_soft_anchors {
            if e <= pos {
                next_anchors.insert(s, (e, syl.clone()));
            } else if s >= pos {
                next_anchors.insert(s + delta, (e + delta, syl.clone()));
            }
        }
        self.t9_soft_anchors = next_anchors;
        let mut next_hints = HashMap::new();
        for (&p, &hint) in &self.t9_touch_hints {
            if p < pos {
                next_hints.insert(p, hint);
            } else {
                next_hints.insert(p + delta, hint);
            }
        }
        self.t9_touch_hints = next_hints;
        self.t9_sidebar_hint_pos = None;
    }

    /// 当删除位置 `del_idx` 处的 1 个字节时，平移其后的已锁定分词块，并解除包含被删字母的锁定块
    fn shift_pins_on_delete(&mut self, del_idx: usize) {
        self.shift_breaks_on_delete(del_idx);
        self.shown_at_pick.retain(|s| s.end <= del_idx || del_idx < s.start);
        for s in self.shown_at_pick.iter_mut().filter(|s| del_idx < s.start) {
            s.start -= 1;
            s.end -= 1;
        }
        let mut next = HashMap::new();
        for (&s, &(e, ref txt)) in &self.pinned_segments {
            if e <= del_idx {
                next.insert(s, (e, txt.clone()));
            } else if s > del_idx {
                next.insert(s - 1, (e - 1, txt.clone()));
            }
        }
        self.pinned_segments = next;
        let mut next_locks = HashMap::new();
        for (&s, &(e, ref syl)) in &self.t9_locked_syllables {
            if e <= del_idx {
                next_locks.insert(s, (e, syl.clone()));
            } else if s > del_idx {
                next_locks.insert(s - 1, (e - 1, syl.clone()));
            }
        }
        self.t9_locked_syllables = next_locks;
        let mut next_anchors = HashMap::new();
        for (&s, &(e, ref syl)) in &self.t9_soft_anchors {
            if e <= del_idx {
                next_anchors.insert(s, (e, syl.clone()));
            } else if s > del_idx {
                next_anchors.insert(s - 1, (e - 1, syl.clone()));
            }
        }
        self.t9_soft_anchors = next_anchors;
        let mut next_hints = HashMap::new();
        for (&p, &hint) in &self.t9_touch_hints {
            if p < del_idx {
                next_hints.insert(p, hint);
            } else if p > del_idx {
                next_hints.insert(p - 1, hint);
            }
        }
        self.t9_touch_hints = next_hints;
        self.t9_sidebar_hint_pos = None;
    }

    fn reset_input_state(&mut self) {
        // 每次输入结束（上屏、取消、删空）都经过这里：把这次输入期间学到的东西交给个人词库的写盘线程。
        // 学习接口本身只改内存，所以一次输入不管学了几条，至多在这里取一份快照；没有改动时是空操作
        self.core.flush_user_dict();
        self.input_buffer.clear();
        self.cursor_pos = 0;
        self.touch_edit_range = None;
        self.cursor_syllable_mode = false;
        self.cursor_auto_advanced = false;
        self.last_op_was_pinyin_edit = false;
        self.had_auto_prefix_lock = false;
        self.full_sentence_selected = false;
        self.current_candidates.clear();
        self.pinned_segments.clear();
        self.t9_locked_syllables.clear();
        self.t9_soft_anchors.clear();
        self.t9_sidebar_hint_pos = None;
        self.t9_touch_hints.clear();
        self.pending_t9_touch_hint = None;
        self.last_t9_syllables.clear();
        self.shown_at_pick.clear();
        self.key_breaks.clear();
        self.english_keys.clear();
        self.unchanged_units.clear();
        self.inserted_key = None;
        self.reading = None;
        self.last_full_sentence.clear();
        self.last_full_segments.clear();
        self.last_syllable_spans.clear();
        self.current_page = 0;
        self.selected_candidate_index = 0;
    }

    fn visible_candidate_count(&self) -> usize {
        let start = self.current_page * self.page_size;
        let end = (start + self.page_size).min(self.current_candidates.len());
        end.saturating_sub(start)
    }

    /// 处理单次按键事件
    pub fn process_key(&mut self, key: VirtualKey) -> KeyAction {
        match key {
            VirtualKey::Shift => {
                // Shift 键切换中/英模式；若当前有未上屏编码，全拼将已锁定中文+剩余原样字母上屏，九宫格将当前整句上屏（绝不吐出原始数字编码）
                if !self.input_buffer.is_empty() {
                    if self.is_t9_composing() {
                        if !self.is_t9_raw_digit_fallback(
                            &self.last_full_sentence,
                            &self.last_full_segments,
                        ) {
                            let action = self.commit_full_sentence();
                            self.english_passthrough_mode = true;
                            return action;
                        }
                        self.reset_input_state();
                        self.english_passthrough_mode = true;
                        return KeyAction::EatAndUpdateUi(self.build_view_model());
                    }
                    let raw = self.format_raw_with_pins();
                    self.reset_input_state();
                    self.english_passthrough_mode = true;
                    return KeyAction::EatAndCommit {
                        committed_text: raw,
                        ghost_text: None,
                    };
                }
                self.english_passthrough_mode = !self.english_passthrough_mode;
                KeyAction::PassThrough
            }
            VirtualKey::Char(ch) => {
                if self.english_passthrough_mode {
                    return KeyAction::PassThrough;
                }
                self.pending_ghost_text = None;
                self.full_sentence_selected = false;
                // 触屏模式下点选某个错误音节（如把 mei 输成 nei 后点选 nei）再按字母键时，
                // 直接删除被选中的音节，在原处改写新输入的拼音内容，并记录改写区间供界面持续高亮。
                // 新字母先插在这个音节后面，再删掉它：两边原来有没有分界（见 `key_breaks`）才各是各的，不会并成一处
                let mut overwritten = None;
                if ch != '\'' && self.on_tapped_syllable() {
                    if let Some(syl_span) = self
                        .active_syllable_index()
                        .and_then(|i| self.last_syllable_spans.get(i).cloned())
                    {
                        let start = syl_span.start.min(self.input_buffer.len());
                        let end = syl_span.end.min(self.input_buffer.len()).max(start);
                        self.cursor_pos = end;
                        self.begin_touch_edit(start, end);
                        overwritten = Some(start..end);
                    }
                }
                // 若光标是因选定前缀词（如在 `wolaiceshi` 中选定「我来」）而自动推进到下一个未锁定音节 `|ce`，
                // 此时用户继续敲击新拼音字母（如 `yixia`）应当追加在整串末尾（变成 `wolaiceshiyixia`），
                // 而保持「我来」锁定与 `|ce` 焦点不变！
                if self.cursor_auto_advanced {
                    self.touch_edit_range = None;
                    let end_pos = self.input_buffer.len();
                    self.input_buffer.insert(end_pos, ch);
                    self.shift_pins_on_insert(end_pos, ch.len_utf8());
                    if let Some(hint) = self.pending_t9_touch_hint.take() {
                        self.t9_touch_hints.insert(end_pos, hint);
                    }
                    self.last_op_was_pinyin_edit = false;
                    self.current_page = 0;
                    self.selected_candidate_index = 0;
                    self.recompute_candidates();
                    return KeyAction::EatAndUpdateUi(self.build_view_model());
                }
                let mut pos = self.cursor_pos.min(self.input_buffer.len());
                let delta = ch.len_utf8();
                let was_in_middle = pos < self.input_buffer.len();
                self.input_buffer.insert(pos, ch);
                self.shift_pins_on_insert(pos, delta);
                if let Some(hint) = self.pending_t9_touch_hint.take() {
                    self.t9_touch_hints.insert(pos, hint);
                }
                let started_touch_overwrite = overwritten.is_some();
                if let Some(old) = overwritten {
                    pos = old.start;
                    self.input_buffer.drain(old.clone());
                    for del_idx in old.rev() {
                        self.shift_pins_on_delete(del_idx);
                    }
                }
                self.cursor_pos = pos + delta;
                if self.touch_syllable_editing {
                    if started_touch_overwrite {
                        self.touch_edit_range = Some((pos, pos + delta));
                    } else if let Some((s, e)) = self.touch_edit_range {
                        if pos >= s && pos <= e {
                            self.touch_edit_range = Some((s, e + delta));
                        } else {
                            self.touch_edit_range = None;
                        }
                    }
                } else {
                    self.touch_edit_range = None;
                }
                if self.cursor_pos >= self.input_buffer.len() && !was_in_middle {
                    self.cursor_syllable_mode = false;
                    self.last_op_was_pinyin_edit = false;
                } else {
                    self.last_op_was_pinyin_edit = true;
                }
                self.current_page = 0;
                self.selected_candidate_index = 0;
                self.recompute_candidates();
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::Backspace => {
                if self.input_buffer.is_empty() {
                    self.pending_ghost_text = None;
                    return KeyAction::PassThrough;
                }
                self.full_sentence_selected = false;
                // 触屏：点着音节按退格——「选中谁，修改谁」：
                // 1) 若该音节已有选定锁定的字，先撤销该词块的选字，光标留在这个音节上；
                // 2) 若该音节未锁定，则从被选中音节自身的末尾字母开始删除（如选中 men 按退格先删 n 变成 me），
                //    并保持该改写区间的蓝色高亮，而不是误删前一个音节的末尾字母或误撤前一个音节的锁定。
                if self.on_tapped_syllable() {
                    let syllable = self
                        .active_syllable_index()
                        .and_then(|i| self.last_syllable_spans.get(i).cloned());
                    let covering = syllable.as_ref().and_then(|syl| {
                        self.pinned_segments
                            .iter()
                            .find(|(&s, &(e, _))| s <= syl.start && syl.start < e)
                            .map(|(&s, _)| (s, syl.start))
                    });
                    if let Some((pin_start, syllable_start)) = covering {
                        self.pinned_segments.remove(&pin_start);
                        self.touch_edit_range = None;
                        self.cursor_pos = syllable_start;
                        self.current_page = 0;
                        self.selected_candidate_index = 0;
                        self.recompute_candidates();
                        return KeyAction::EatAndUpdateUi(self.build_view_model());
                    }
                    if let Some(syl) = syllable {
                        let start = syl.start.min(self.input_buffer.len());
                        let end = syl.end.min(self.input_buffer.len());
                        if start < end {
                            let was_in_middle = end < self.input_buffer.len();
                            let del_idx = end - 1;
                            self.begin_touch_edit(start, end);
                            self.input_buffer.remove(del_idx);
                            self.shift_pins_on_delete(del_idx);
                            self.cursor_pos = del_idx;
                            self.touch_edit_range = Some((start, del_idx));
                            self.current_page = 0;
                            self.selected_candidate_index = 0;
                            if self.input_buffer.is_empty() {
                                self.reset_input_state();
                                return KeyAction::EatAndUpdateUi(self.build_view_model());
                            }
                            if self.cursor_pos >= self.input_buffer.len() && !was_in_middle {
                                self.cursor_syllable_mode = false;
                                self.last_op_was_pinyin_edit = false;
                            } else {
                                self.last_op_was_pinyin_edit = true;
                            }
                            self.recompute_candidates();
                            return KeyAction::EatAndUpdateUi(self.build_view_model());
                        }
                    }
                }
                let pos = self.cursor_pos.min(self.input_buffer.len());
                // 若当前光标左侧紧挨着一个已手动选定锁定的分词块（如选定「我来」后光标位于 `|ce`），
                // 或光标因先选后方音节而自动跳回句首 0（`cursor_auto_advanced`）时，
                // 按退格键首先解除最近锁定词块并退回其起点（若从前缀锁定解除后已无锁定词则回到句尾）
                if let Some((&pin_start, _)) = self
                    .pinned_segments
                    .iter()
                    .find(|(_, &(e, _))| e == pos)
                    .or_else(|| {
                        if pos == 0 && self.cursor_auto_advanced {
                            self.pinned_segments.iter().max_by_key(|(&s, _)| s)
                        } else {
                            None
                        }
                    })
                {
                    let pin_start = pin_start;
                    self.pinned_segments.remove(&pin_start);
                    if self.pinned_segments.is_empty() {
                        if pos == 0 && pin_start > 0 {
                            self.cursor_pos = pin_start;
                            self.cursor_syllable_mode = true;
                        } else {
                            self.cursor_pos = self.input_buffer.len();
                            self.cursor_syllable_mode = false;
                        }
                        self.cursor_auto_advanced = false;
                    } else {
                        self.cursor_pos = pin_start;
                        self.cursor_syllable_mode = true;
                        self.cursor_auto_advanced = true;
                    }
                    self.touch_edit_range = None;
                    self.last_op_was_pinyin_edit = false;
                    self.current_page = 0;
                    self.selected_candidate_index = 0;
                    self.recompute_candidates();
                    return KeyAction::EatAndUpdateUi(self.build_view_model());
                }
                if pos == 0 {
                    // 光标已在最左端 0，无左侧字符可删
                    return KeyAction::EatAndUpdateUi(self.build_view_model());
                }
                let was_in_middle = pos < self.input_buffer.len() || self.cursor_syllable_mode;
                let del_idx = pos - 1;
                self.input_buffer.remove(del_idx);
                self.shift_pins_on_delete(del_idx);
                self.cursor_pos = del_idx;
                if let Some((s, e)) = self.touch_edit_range {
                    if del_idx >= s && del_idx < e {
                        self.touch_edit_range = Some((s, e - 1));
                    } else {
                        self.touch_edit_range = None;
                    }
                }
                self.current_page = 0;
                self.selected_candidate_index = 0;
                if self.input_buffer.is_empty() {
                    self.reset_input_state();
                    return KeyAction::EatAndUpdateUi(self.build_view_model());
                }
                if self.cursor_pos >= self.input_buffer.len() && !was_in_middle {
                    self.cursor_syllable_mode = false;
                    self.last_op_was_pinyin_edit = false;
                } else {
                    self.last_op_was_pinyin_edit = true;
                }
                self.recompute_candidates();
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::Delete => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                self.full_sentence_selected = false;
                let pos = self.cursor_pos.min(self.input_buffer.len());
                if pos < self.input_buffer.len() {
                    self.input_buffer.remove(pos);
                    self.shift_pins_on_delete(pos);
                    if let Some((s, e)) = self.touch_edit_range {
                        if pos >= s && pos < e {
                            self.touch_edit_range = Some((s, e - 1));
                        } else if pos < s {
                            self.touch_edit_range = Some((s - 1, e - 1));
                        } else {
                            self.touch_edit_range = None;
                        }
                    }
                    self.last_op_was_pinyin_edit = true;
                    self.current_page = 0;
                    self.selected_candidate_index = 0;
                    if self.input_buffer.is_empty() {
                        self.reset_input_state();
                        return KeyAction::EatAndUpdateUi(self.build_view_model());
                    }
                    self.recompute_candidates();
                }
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::Escape => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                self.reset_input_state();
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::Up => {
                if self.input_buffer.is_empty() || self.current_candidates.is_empty() {
                    return KeyAction::PassThrough;
                }
                if self.full_sentence_selected {
                    // 已在「整句」行时保持不动
                } else if self.selected_candidate_index > 0 {
                    self.selected_candidate_index -= 1;
                } else if self.current_page > 0 {
                    self.current_page -= 1;
                    let cnt = self.visible_candidate_count();
                    self.selected_candidate_index = cnt.saturating_sub(1);
                } else if !self.last_full_sentence.is_empty() {
                    // 当处于第 1 页第 1 个候选词时，按上方向键 `↑` 向上跳选到正上方的「整句」行，按空格即可整句上屏！
                    self.full_sentence_selected = true;
                }
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::Down => {
                if self.input_buffer.is_empty() || self.current_candidates.is_empty() {
                    return KeyAction::PassThrough;
                }
                if self.full_sentence_selected {
                    // 从「整句」行按 `↓` 回到下方第 1 个候选词
                    self.full_sentence_selected = false;
                    self.selected_candidate_index = 0;
                    return KeyAction::EatAndUpdateUi(self.build_view_model());
                }
                let cnt = self.visible_candidate_count();
                if self.selected_candidate_index + 1 < cnt {
                    self.selected_candidate_index += 1;
                } else {
                    let max_page =
                        self.current_candidates.len().saturating_sub(1) / self.page_size;
                    if self.current_page < max_page {
                        self.current_page += 1;
                        self.selected_candidate_index = 0;
                    }
                    // 已在最后一项时保持不动
                }
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::Left | VirtualKey::CtrlLeft => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                // ← 键按整个音节向前跳，并总是停在音节最前端（如 `wo|shi` → `wo|shi` 的 `|shi` → `|wo`）；
                // 触屏原处改写某段拼音时蓝框高亮落在 `[edit_start, edit_end)`，从 `edit_start` 向左跨到前一个音节
                let pos = if let Some((edit_start, _)) = self.touch_edit_range {
                    edit_start.min(self.input_buffer.len())
                } else if !self.cursor_syllable_mode && self.cursor_pos >= self.input_buffer.len() {
                    self.input_buffer.len()
                } else {
                    self.cursor_pos.min(self.input_buffer.len())
                };
                let target = if self.last_syllable_spans.is_empty() {
                    Some(pos.saturating_sub(1))
                } else {
                    self.previous_syllable_start(pos).or(Some(0))
                };
                if let Some(t) = target {
                    self.cursor_pos = t;
                }
                self.touch_edit_range = None;
                self.cursor_syllable_mode = true;
                self.cursor_auto_advanced = false;
                self.last_op_was_pinyin_edit = false;
                self.full_sentence_selected = false;
                self.current_page = 0;
                self.selected_candidate_index = 0;
                self.recompute_candidates();
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::Right => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                // → 键逐个字母向后移动，便于在音节内部精确改错
                if self.cursor_pos < self.input_buffer.len() {
                    self.cursor_pos += 1;
                }
                if self.cursor_pos >= self.input_buffer.len() {
                    // 光标回到拼音最右端末尾，恢复整句首选模式
                    self.cursor_syllable_mode = false;
                } else {
                    self.cursor_syllable_mode = true;
                }
                self.touch_edit_range = None;
                self.last_op_was_pinyin_edit = false;
                self.cursor_auto_advanced = false;
                self.full_sentence_selected = false;
                self.current_page = 0;
                self.selected_candidate_index = 0;
                self.recompute_candidates();
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::CtrlRight => {
                if self.input_buffer.is_empty() || self.last_syllable_spans.is_empty() {
                    return KeyAction::PassThrough;
                }
                // Ctrl + → 跳到下一个音节的最前端；已在最后一个音节时回到整句末尾。
                // 若处于触屏原处改写（`touch_edit_range`）或句中增删拼音状态（`active_syllable_index == None` 但光标未在句尾），
                // 则从改写段右端或当前光标向右定位紧邻的下一个音节，避免一键跳到整句末尾跳过中间音节。
                match self.active_syllable_index() {
                    Some(idx) if idx + 1 < self.last_syllable_spans.len() => {
                        self.cursor_pos = self.last_syllable_spans[idx + 1].start;
                        self.cursor_syllable_mode = true;
                    }
                    None if self.touch_edit_range.is_some()
                        || self.cursor_pos < self.input_buffer.len() =>
                    {
                        let next_start = if let Some((_, edit_end)) = self.touch_edit_range {
                            self.last_syllable_spans
                                .iter()
                                .find(|s| s.start >= edit_end)
                                .map(|s| s.start)
                        } else if self.touch_syllable_editing {
                            self.last_syllable_spans
                                .iter()
                                .find(|s| s.start >= self.cursor_pos)
                                .map(|s| s.start)
                        } else {
                            self.last_syllable_spans
                                .iter()
                                .find(|s| s.start > self.cursor_pos)
                                .map(|s| s.start)
                        };
                        if let Some(t) = next_start {
                            self.cursor_pos = t;
                            self.cursor_syllable_mode = true;
                        } else {
                            self.cursor_pos = self.input_buffer.len();
                            self.cursor_syllable_mode = false;
                        }
                    }
                    _ => {
                        self.cursor_pos = self.input_buffer.len();
                        self.cursor_syllable_mode = false;
                    }
                }
                self.touch_edit_range = None;
                self.cursor_auto_advanced = false;
                self.last_op_was_pinyin_edit = false;
                self.full_sentence_selected = false;
                self.current_page = 0;
                self.selected_candidate_index = 0;
                self.recompute_candidates();
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::Home => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                self.cursor_pos = self
                    .last_syllable_spans
                    .first()
                    .map(|s| s.start)
                    .unwrap_or(0);
                self.touch_edit_range = None;
                self.cursor_syllable_mode = true;
                self.cursor_auto_advanced = false;
                self.last_op_was_pinyin_edit = false;
                self.full_sentence_selected = false;
                self.current_page = 0;
                self.selected_candidate_index = 0;
                self.recompute_candidates();
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::End => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                self.return_cursor_to_end();
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::Space => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                // 若已通过按上方向键 `↑` 高亮选中了「整句」行，按空格直接将整句上屏；
                // 否则提交当前高亮选中的候选词（与界面视觉高亮完全一致）
                if self.full_sentence_selected && !self.last_full_sentence.is_empty() {
                    return self.commit_full_sentence();
                }
                self.commit_candidate_at_visible_index(self.selected_candidate_index)
            }
            VirtualKey::Digit(d) => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                self.full_sentence_selected = false;
                let idx = (d as usize).saturating_sub(1);
                if idx < self.page_size {
                    self.commit_candidate_at_visible_index(idx)
                } else {
                    KeyAction::EatAndUpdateUi(self.build_view_model())
                }
            }
            VirtualKey::Enter => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                if self.is_t9_composing() {
                    if !self.is_t9_raw_digit_fallback(
                        &self.last_full_sentence,
                        &self.last_full_segments,
                    ) {
                        return self.commit_full_sentence();
                    }
                    // 九宫格兜底：无有效中文候选时保持当前组合供用户续输、解锁或退格，绝不静默提交内部数字编码
                    return KeyAction::EatAndUpdateUi(self.build_view_model());
                }
                if self.full_sentence_selected && !self.last_full_sentence.is_empty() {
                    return self.commit_full_sentence();
                }
                // 回车键直接将当前已锁定的前缀词与剩余原始英文字母串一并上屏
                self.commit_raw_with_pins()
            }
            VirtualKey::Tab => {
                // 如果当前无输入缓冲但存在 AI 预测的 Ghost Text，按 Tab 键一键上屏补全！
                if self.input_buffer.is_empty() {
                    if let Some(ghost) = self.pending_ghost_text.take() {
                        self.append_history(&ghost);
                        return KeyAction::EatAndCommit {
                            committed_text: ghost,
                            ghost_text: None,
                        };
                    }
                    return KeyAction::PassThrough;
                }
                // 如果正在输入，按 Tab 直接跳选列表中的第一个纯英文候选（方便快速切英文）
                if let Some(eng_pos) = self
                    .current_candidates
                    .iter()
                    .position(|c| c.text.is_ascii())
                {
                    return self.commit_candidate_global_index(eng_pos);
                }
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::PageDown => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                self.full_sentence_selected = false;
                let max_page = self.current_candidates.len().saturating_sub(1) / self.page_size;
                if self.current_page < max_page {
                    self.current_page += 1;
                    self.selected_candidate_index = 0;
                }
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::PageUp => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                self.full_sentence_selected = false;
                self.current_page = self.current_page.saturating_sub(1);
                self.selected_candidate_index = 0;
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::Other(_) => KeyAction::PassThrough,
        }
    }

    /// 计算九宫格音节筛选栏的聚焦起点（优先跟随用户点选的音节；否则跳至首个未选词且未锁定的数字位；
    /// 若全部数字均已被音节锁定，则停在最后一个已锁定音节处，便于用户直接切换或解锁）
    fn t9_sidebar_focus_pos(&self) -> usize {
        if let Some(idx) = self.active_syllable_index() {
            if let Some(sp) = self.last_syllable_spans.get(idx) {
                return sp.start;
            }
        }
        let n = self.input_buffer.len();
        let bytes = self.input_buffer.as_bytes();
        let scan_from = |start_at: usize| -> Option<usize> {
            let mut pos = start_at.min(n);
            while pos < n {
                if bytes[pos] == b'\'' {
                    pos += 1;
                    continue;
                }
                if let Some((_, &(e, _))) = self
                    .pinned_segments
                    .iter()
                    .find(|(&s, &(e, _))| s <= pos && pos < e)
                {
                    pos = e.min(n);
                    continue;
                }
                if let Some((_, &(e, ref syl))) = self
                    .t9_locked_syllables
                    .iter()
                    .find(|(&s, &(e, _))| s <= pos && pos < e)
                {
                    // 声母前缀锁（如 `w` / `zh`）保持当前焦点，方便续输后看到展开出的完整音节并升级锁定或点按解锁；
                    // 完整音节锁（如 `ni` / `hao`）才自动推进到下一个未锁定音节
                    if ime_core::t9::is_t9_initial_prefix_lock(ime_core::pinyin::canonical_syllable(
                        syl,
                    )) {
                        return Some(pos);
                    }
                    pos = e.min(n);
                    continue;
                }
                return Some(pos);
            }
            None
        };
        if let Some(hint) = self.t9_sidebar_hint_pos {
            if let Some(found) = scan_from(hint) {
                return found;
            }
        }
        if let Some(found) = scan_from(0) {
            return found;
        }
        self.t9_locked_syllables
            .keys()
            .copied()
            .max()
            .unwrap_or(0)
    }

    /// 供个人词库学习使用的带边界拼音串（保留合法音节分隔 `'`，如 `"fan'gan"`、`"fang'an"`、`"zhe'dan"`）；
    /// 传给 `UserDict::record_commit_at_ex` 时会同步写入规范化检索键与精确音节边界 `syllable_code`。
    fn learning_syllable_code_for_span(
        &self,
        start: usize,
        end: usize,
        preedit_hint: Option<&str>,
        syllable_spans_hint: Option<&[SegmentSpan]>,
    ) -> String {
        if let Some(spans) = syllable_spans_hint {
            let parts: Vec<String> = spans
                .iter()
                .filter(|sp| sp.start >= start && sp.end <= end)
                .map(|sp| {
                    sp.code_key
                        .chars()
                        .filter(|c| c.is_ascii_alphabetic() || *c == '\'')
                        .map(|c| c.to_ascii_lowercase())
                        .collect::<String>()
                })
                .filter(|s| !s.is_empty())
                .collect();
            if parts.len() >= 2 {
                return parts.join("'");
            }
        }
        if let Some(hint) = preedit_hint {
            if hint.contains('\'') || hint.contains(' ') {
                let parts: Vec<String> = hint
                    .split(|c: char| c == '\'' || c.is_whitespace())
                    .map(|p| {
                        p.chars()
                            .filter(|c| c.is_ascii_alphabetic())
                            .map(|c| c.to_ascii_lowercase())
                            .collect::<String>()
                    })
                    .filter(|s| !s.is_empty())
                    .collect();
                if parts.len() >= 2 {
                    return parts.join("'");
                }
            }
        }
        if !self.last_syllable_spans.is_empty() {
            let parts: Vec<String> = self
                .last_syllable_spans
                .iter()
                .filter(|sp| sp.start >= start && sp.end <= end)
                .map(|sp| {
                    sp.code_key
                        .chars()
                        .filter(|c| c.is_ascii_alphabetic() || *c == '\'')
                        .map(|c| c.to_ascii_lowercase())
                        .collect::<String>()
                })
                .filter(|s| !s.is_empty())
                .collect();
            if parts.len() >= 2 {
                return parts.join("'");
            }
        }
        self.learning_code_for_span(start, end, preedit_hint)
    }

    /// 供个人词库学习使用的纯净小写拼音串：双拼是换成的全拼；九宫格模式下从解码后的音节表或候选 `preedit` 提取真实拼音（不把数字串写进词库）
    fn learning_code_for_span(&self, start: usize, end: usize, preedit_hint: Option<&str>) -> String {
        if !self.is_t9_composing() {
            return self.pinyin_of_keys(start, end).to_string();
        }
        if let Some(hint) = preedit_hint {
            let clean: String = hint
                .chars()
                .filter(|c| c.is_ascii_alphabetic())
                .map(|c| c.to_ascii_lowercase())
                .collect();
            if !clean.is_empty() {
                return clean;
            }
        }
        let mut out = String::new();
        for sp in &self.last_syllable_spans {
            if sp.start >= start && sp.end <= end {
                for c in sp.code_key.chars() {
                    if c.is_ascii_alphabetic() {
                        out.push(c.to_ascii_lowercase());
                    }
                }
            }
        }
        out
    }

    /// 用户改过的整句不在候选里（当时是一段段拼出来的）：照当时的分段把每一段都锁定，再解码一次拼回来。
    /// 九宫格下用户锁定了音节时不拼，免得越过锁定的读音
    fn rebuild_corrected_sentence(
        &self,
        choice: &SentenceChoice,
        typed: TypedPinyin<'_>,
        context: &str,
    ) -> Option<Candidate> {
        if !self.t9_locked_syllables.is_empty() || !typed.fits_sentence(choice, &self.core.lexicon) {
            return None;
        }
        let pins = choice.pins()?;
        let decoded = if self.is_t9_composing() {
            self.core.decode_t9_with_pins_anchors_and_touches(
                &self.input_buffer,
                self.active_scene,
                context,
                &pins,
                &self.t9_locked_syllables,
                &self.t9_soft_anchors,
                &self.t9_touch_hints,
            )
        } else {
            self.core.decode_with_pins(typed, self.active_scene, context, &pins)
        };
        let n = typed.len();
        decoded.candidates.into_iter().find(|c| c.consumed_len == n && c.text == choice.text)
    }

    pub fn recompute_candidates(&mut self) {
        self.cursor_pos = self.cursor_pos.min(self.input_buffer.len());
        let reading = self.read_keys();
        self.reading = reading.clone();
        // 双拼：从这里到 AI 排完序，位置都是换成的全拼的字母位置
        let typed = shuangpin::typed_pinyin(reading.as_ref(), &self.input_buffer);
        let context: &str = self
            .host_context
            .as_deref()
            .unwrap_or(&self.committed_history);
        let is_t9 = self.is_t9_composing();
        let l1 = if is_t9 {
            self.core.decode_t9_with_pins_anchors_and_touches(
                &self.input_buffer,
                self.active_scene,
                context,
                self.picks_in_letters(None),
                &self.t9_locked_syllables,
                &self.t9_soft_anchors,
                &self.t9_touch_hints,
            )
        } else {
            self.core.decode_with_pins(
                typed,
                self.active_scene,
                context,
                self.picks_in_letters(reading.as_ref()),
            )
        };
        let user_dict = &self.core.user_dict;
        let top_pinyin_owned: String = if is_t9 {
            l1.candidates
                .first()
                .map(|c| {
                    c.preedit
                        .chars()
                        .filter(|ch| ch.is_ascii_alphabetic())
                        .map(|ch| ch.to_ascii_lowercase())
                        .collect::<String>()
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| self.input_buffer.clone())
        } else {
            typed.to_string()
        };
        let code = top_pinyin_owned.as_str();
        let mut l1_candidates = l1.candidates;
        // 用户敲这些键时改过的整句
        let mut corrected: Option<&SentenceChoice> = None;
        if self.context_memory_enabled && self.pinned_segments.is_empty() {
            let n = typed.len();
            corrected = user_dict.sentence_choice(&typed);
            let position_of = |list: &[Candidate], text: &str| list.iter().position(|c| c.consumed_len == n && c.text == text);
            if let Some(choice) = corrected.filter(|choice| position_of(&l1_candidates, &choice.text).is_none()) {
                l1_candidates.extend(self.rebuild_corrected_sentence(choice, typed, context));
            }
            // 用户曾在同样的上文末尾为这串拼音改选过：直接把那个词放到首位
            let same_context = if is_t9 {
                // 九宫格下按各合法全长候选自身的拼音读音（如 `zhedan` / `nadan` / `xiantianqi`）匹配上文纠正记忆：
                // 1) 仅从已通过当前显式分词与音节锁定校验的 `l1_candidates` 中挑选，绝不越过锁定音节；
                // 2) 若多条异读候选都曾在该上文改选过，取全局序号 `seq` 最新的一条晋升首位。
                let mut best_ctx_hit: Option<(usize, u64)> = None;
                for (pos, c) in l1_candidates.iter().enumerate() {
                    if c.consumed_len != n || c.preedit.is_empty() {
                        continue;
                    }
                    let cand_code: String = c
                        .preedit
                        .chars()
                        .filter(|ch| ch.is_ascii_alphabetic())
                        .map(|ch| ch.to_ascii_lowercase())
                        .collect();
                    if cand_code.is_empty() {
                        continue;
                    }
                    if let Some(entry) = user_dict.context_choice_entry(context, &cand_code) {
                        if entry.text == c.text
                            && best_ctx_hit.is_none_or(|(_, best_seq)| entry.seq > best_seq)
                        {
                            best_ctx_hit = Some((pos, entry.seq));
                        }
                    }
                }
                best_ctx_hit.map(|(pos, _)| pos)
            } else {
                user_dict.context_choice(context, code).and_then(|text| position_of(&l1_candidates, text))
            };
            // 换了上文（或者根本没有上文）：整句照样先排首位。有上文时大模型会带着这份记忆再裁决一次
            let hit = same_context.map(|pos| (pos, "[记忆·上文]")).or_else(|| {
                let pos = position_of(&l1_candidates, &corrected?.text)?;
                Some((pos, "[记忆·整句]"))
            });
            if let Some((pos, tag)) = hit {
                let mut item = l1_candidates.remove(pos);
                item.tag = tag.to_string();
                item.final_score = 150.0;
                let top_text = item.text.clone();
                l1_candidates.insert(0, item);
                l1_candidates.retain(|c| c.tag != "[联想补全]" || c.text.starts_with(&top_text));
            }
        }
        // T9 下为每个全长候选保留其自身规范化拼音读音，确保端侧大模型也能读到跨读音候选的真实个人记忆先验
        let t9_code_by_text: HashMap<String, String> = if is_t9 {
            let n = self.input_buffer.len();
            let mut map = HashMap::new();
            for c in &l1_candidates {
                if c.consumed_len == n && !c.preedit.is_empty() && !map.contains_key(&c.text) {
                    let norm: String = c
                        .preedit
                        .chars()
                        .filter(|ch| ch.is_ascii_alphabetic())
                        .map(|ch| ch.to_ascii_lowercase())
                        .collect();
                    if !norm.is_empty() {
                        map.insert(c.text.clone(), norm);
                    }
                }
            }
            map
        } else {
            HashMap::new()
        };
        // 简拼与末尾半音节前缀匹配到的全部记录（同一个词的几条都要，见 `user_memory`）：调度器第一次要某个候选的个人记忆时才查，
        // 每次重算至多查一次
        let jianpin: std::cell::OnceCell<Vec<UserWordRecord>> = std::cell::OnceCell::new();
        let memory = |text: &str| {
            let eff_code = if is_t9 {
                t9_code_by_text.get(text).map(|s| s.as_str()).unwrap_or(code)
            } else {
                code
            };
            let recalled = jianpin.get_or_init(|| {
                let typed = if is_t9 { code.into() } else { typed };
                typed.recalled_records(user_dict, &self.core.lexicon)
            });
            let word = user_memory(user_dict, eff_code, text, recalled);
            let sentence = match corrected {
                Some(choice) if choice.text == text => UserMemory { boost: choice.boost(), explicit: true },
                Some(choice) if ignoring_person(&choice.text) == ignoring_person(text) => {
                    UserMemory { boost: choice.boost() - OTHER_PERSON_BOOST_GAP, explicit: true }
                }
                _ => UserMemory::default(),
            };
            if sentence.prior() > word.prior() { sentence } else { word }
        };
        let l2 = self.ai.rerank_with_user_priors(
            code,
            context,
            self.active_scene,
            l1_candidates,
            &memory,
        );
        let mut ranked = l2.candidates;
        if let Some(reading) = &reading {
            shuangpin::to_key_positions(&mut ranked, reading, 0);
            self.place_typed_english(reading, &mut ranked);
        }
        if ranked.is_empty() && !self.input_buffer.is_empty() {
            ranked.push(self.raw_candidate());
        }
        if let Some(first) = ranked.first() {
            self.last_full_sentence = first.text.clone();
            self.last_full_segments = first.segment_spans.clone();
            self.last_syllable_spans = first.syllable_spans.clone();
        } else {
            self.last_full_sentence.clear();
            self.last_full_segments.clear();
            self.last_syllable_spans.clear();
        }
        if is_t9 {
            let focus_pos = self.t9_sidebar_focus_pos();
            let preferred = self
                .last_syllable_spans
                .iter()
                .find(|sp| sp.start == focus_pos)
                .map(|sp| sp.code_key.as_str());
            self.last_t9_syllables = self.core.t9_candidate_syllables(
                &self.input_buffer,
                focus_pos,
                preferred,
                &self.t9_locked_syllables,
            );
        } else {
            self.last_t9_syllables.clear();
        }

        // 若光标移动到了某个拼音音节上，则候选词列表自动联动为该音节起始的候选词（与主流输入法一致）
        if let Some(syl_idx) = self.active_syllable_index() {
            if let Some(syl_span) = self.last_syllable_spans.get(syl_idx).cloned() {
                let prev_entry: Option<(usize, String)> = if syl_span.start > 0 {
                    self.pinned_segments
                        .iter()
                        .filter(|(_, (end, _))| *end <= syl_span.start)
                        .max_by_key(|(_, (end, _))| *end)
                        .map(|(&s, (_, txt))| (s, txt.clone()))
                        .or_else(|| {
                            self.last_full_segments
                                .iter()
                                .filter(|s| s.end <= syl_span.start)
                                .max_by_key(|s| s.end)
                                .map(|s| (s.start, s.text.clone()))
                        })
                } else {
                    None
                };
                let earlier_entry: Option<(String, String)> = prev_entry
                    .as_ref()
                    .filter(|(_, pw)| ime_core::decoder::is_prepredicate_modifier_adverb(pw))
                    .and_then(|(p_start, _)| {
                        if *p_start == 0 {
                            return None;
                        }
                        self.pinned_segments
                            .iter()
                            .filter(|(_, (end, _))| *end <= *p_start)
                            .max_by_key(|(_, (end, _))| *end)
                            .map(|(&s, &(e, ref txt))| {
                                (txt.clone(), self.pinyin_of_keys(s, e).to_string())
                            })
                            .or_else(|| {
                                self.last_full_segments
                                    .iter()
                                    .filter(|s| s.end <= *p_start)
                                    .max_by_key(|s| s.end)
                                    .map(|s| (s.text.clone(), s.code_key.clone()))
                            })
                    });
                let mut local_cands = if is_t9 {
                    self.core.query_t9_segment_alternatives_with_context_and_hint(
                        &self.input_buffer,
                        syl_span.start,
                        syl_span.end,
                        prev_entry.as_ref().map(|(_, pw)| pw.as_str()),
                        earlier_entry
                            .as_ref()
                            .map(|(ew, ec)| (ew.as_str(), Some(ec.as_str()))),
                        &self.t9_locked_syllables,
                        Some((syl_span.text.as_str(), syl_span.code_key.as_str())),
                    )
                } else {
                    let start = self.pinyin_position(syl_span.start);
                    let end = self.pinyin_position(syl_span.end);
                    let mut found = self.core.query_segment_alternatives_with_context(
                        typed,
                        start,
                        end,
                        prev_entry.as_ref().map(|(_, pw)| pw.as_str()),
                        earlier_entry
                            .as_ref()
                            .map(|(ew, ec)| (ew.as_str(), Some(ec.as_str()))),
                    );
                    if let Some(reading) = &reading {
                        shuangpin::to_key_positions(&mut found, reading, start);
                        self.push_typed_letters(syl_span.start, syl_span.end, &mut found);
                    }
                    found
                };
                if !self.pinned_segments.is_empty() {
                    local_cands.retain(|c| {
                        let c_end = c
                            .segment_spans
                            .last()
                            .map(|s| s.end)
                            .unwrap_or(syl_span.end);
                        !self
                            .pinned_segments
                            .iter()
                            .any(|(&ps, _)| ps > syl_span.start && ps < c_end)
                    });
                }
                self.follow_person_shown(syl_span.start, &mut local_cands);
                let n = self.input_buffer.len();
                // 当用户已选定至少一个词块（`!self.pinned_segments.is_empty()`）、当前音节之前已无未选音节（`first_unpinned >= syl_span.start`）时，
                // 将从当前音节直到句尾的合成句（如选定「我来」后的「测试一下」，或先选定后方音节跳回句首后的完整合成句）排在第 1 位，
                // 其后依次为当前音节起始的多字词组与单字。只剩一个音节也一样：显示着「先回答」，选定「先回」再按空格，上屏的不能是「先回大」
                if !self.pinned_segments.is_empty() && self.first_unpinned_offset() >= syl_span.start {
                    let suffix_syls: Vec<SegmentSpan> = self
                        .last_syllable_spans
                        .iter()
                        .filter(|s| s.start >= syl_span.start)
                        .cloned()
                        .collect();
                    let suffix_segs: Vec<SegmentSpan> = if self
                        .last_full_segments
                        .iter()
                        .any(|s| s.start == syl_span.start)
                    {
                        self.last_full_segments
                            .iter()
                            .filter(|s| s.start >= syl_span.start)
                            .cloned()
                            .collect()
                    } else if let Some(split_seg) = self
                        .last_full_segments
                        .iter()
                        .find(|s| s.start < syl_span.start && s.end > syl_span.start)
                    {
                        let mut segs: Vec<SegmentSpan> = suffix_syls
                            .iter()
                            .filter(|s| s.end <= split_seg.end)
                            .cloned()
                            .collect();
                        segs.extend(
                            self.last_full_segments
                                .iter()
                                .filter(|s| s.start >= split_seg.end)
                                .cloned(),
                        );
                        segs
                    } else {
                        suffix_syls.clone()
                    };
                    let suffix_text = Self::format_segment_spans(&suffix_segs);
                    if !suffix_text.is_empty() {
                        if let Some(pos) = local_cands.iter().position(|c| {
                            c.text == suffix_text
                                && c.segment_spans.last().map(|s| s.end).unwrap_or(0) >= n
                        }) {
                            if pos > 0 {
                                let item = local_cands.remove(pos);
                                local_cands.insert(0, item);
                            }
                        } else {
                            let suffix_preedit = suffix_syls
                                .iter()
                                .map(|s| s.code_key.as_str())
                                .collect::<Vec<_>>()
                                .join("'");
                            local_cands.insert(
                                0,
                                Candidate {
                                    text: suffix_text.clone(),
                                    preedit: suffix_preedit,
                                    consumed_len: n,
                                    l1_cost: 0.1,
                                    final_score: 140.0,
                                    ai_boosted: false,
                                    tag: "[余下整句]".to_string(),
                                    pronunciation_hint: None,
                                    segments: suffix_segs.iter().map(|s| s.text.clone()).collect(),
                                    segment_spans: suffix_segs.clone(),
                                    syllable_spans: suffix_syls.clone(),
                                    l1_colloc_bonus: 0.0,
                                    l1_inferred_colloc_bonus: 0.0,
                                    l1_grammar_evidence: 0.0,
                                    l1_reading_penalty: 0.0,
                                    l1_change_cost: 0.0,
                                    trigram_score: None,
                                },
                            );
                        }
                        if suffix_segs.len() >= 3 {
                            let sub_segs = suffix_segs[..suffix_segs.len() - 1].to_vec();
                            let sub_text = Self::format_segment_spans(&sub_segs);
                            let sub_end = sub_segs.last().unwrap().end;
                            let overlaps_pin = self
                                .pinned_segments
                                .iter()
                                .any(|(&ps, &(pe, _))| ps < sub_end && pe > syl_span.start);
                            if !overlaps_pin
                                && !sub_text.is_empty()
                                && !local_cands.iter().any(|c| c.text == sub_text)
                            {
                                let sub_syls: Vec<SegmentSpan> = suffix_syls
                                    .iter()
                                    .filter(|s| s.end <= sub_end)
                                    .cloned()
                                    .collect();
                                let sub_preedit = sub_syls
                                    .iter()
                                    .map(|s| s.code_key.as_str())
                                    .collect::<Vec<_>>()
                                    .join("'");
                                local_cands.insert(
                                    1.min(local_cands.len()),
                                    Candidate {
                                        text: sub_text,
                                        preedit: sub_preedit,
                                        consumed_len: sub_end.saturating_sub(syl_span.start),
                                        l1_cost: 0.2,
                                        final_score: 138.0,
                                        ai_boosted: false,
                                        tag: "[前缀选词]".to_string(),
                                        pronunciation_hint: None,
                                        segments: sub_segs.iter().map(|s| s.text.clone()).collect(),
                                        segment_spans: sub_segs,
                                        syllable_spans: sub_syls,
                                        l1_colloc_bonus: 0.0,
                                        l1_inferred_colloc_bonus: 0.0,
                                        l1_grammar_evidence: 0.0,
                                        l1_reading_penalty: 0.0,
                                        l1_change_cost: 0.0,
                                        trigram_score: None,
                                    },
                                );
                            }
                        }
                    }
                }
                if !local_cands.is_empty() {
                    self.current_candidates = local_cands;
                    self.last_ai_hint = format!(
                        "光标位于音节 '{}' (第 {}/{} 音节) —— 可继续向后选词，或按退格撤销锁定/修改拼音",
                        syl_span.code_key,
                        syl_idx + 1,
                        self.last_syllable_spans.len()
                    );
                    return;
                }
            }
        }

        self.current_candidates = ranked;
        self.last_ai_hint = l2.active_semantic_hint;
        // 表情放在 AI 重排之后：不进打分池；句中逐段选词（有固定的词块）时不插
        if self.emoji_candidates_enabled && self.pinned_segments.is_empty() {
            emoji::insert_emoji_candidates(&mut self.current_candidates, self.input_buffer.len());
        }
    }

    /// 点开一个音节以后，只差「他」「她」「它」的几个候选，先放和上面整句一样的那个。
    ///
    /// 三个字同音，这段拼音分不出指谁，整句已经定过了（上文、个人记忆、大模型都看过）；这里的先后却只是词库碰巧收了哪个：
    /// 有「它能」没有「他能」，显示着「他能」按空格就上屏「它能」。词库没收的那个照整句补上
    fn follow_person_shown(&self, start: usize, candidates: &mut Vec<Candidate>) {
        let mut at = 0;
        while at < candidates.len() {
            let end = candidates[at].segment_spans.last().map_or(start, |s| s.end);
            let within = |spans: &[SegmentSpan]| -> Vec<SegmentSpan> {
                spans.iter().filter(|s| s.start >= start && s.end <= end).cloned().collect()
            };
            let syllables = within(&self.last_syllable_spans);
            let shown: String = syllables.iter().map(|s| s.text.as_str()).collect();
            let text = &candidates[at].text;
            if *text != shown && ignoring_person(text) == ignoring_person(&shown) {
                let known = candidates.iter().position(|c| c.text == shown && c.segment_spans.last().is_some_and(|s| s.end == end));
                match known {
                    Some(known) if known < at => {}
                    Some(known) => candidates[at..=known].rotate_right(1),
                    None => {
                        let words = within(&self.last_full_segments);
                        let is_whole = words.iter().map(|s| s.text.as_str()).collect::<String>() == shown;
                        let segment_spans = if is_whole { words } else { syllables.clone() };
                        let added = Candidate {
                            text: shown,
                            segments: segment_spans.iter().map(|s| s.text.clone()).collect(),
                            segment_spans,
                            syllable_spans: syllables,
                            ..candidates[at].clone()
                        };
                        candidates.insert(at, added);
                    }
                }
            }
            at += 1;
        }
    }

    /// 马上要锁定一个词块：记下显示着的整句（`shown_at_pick`）。已经锁定的地方留着选之前的字
    fn remember_shown(&mut self) {
        let pins = &self.pinned_segments;
        let is_pinned = |s: &SegmentSpan| pins.iter().any(|(&start, (end, _))| start < s.end && s.start < *end);
        self.shown_at_pick.retain(is_pinned);
        self.shown_at_pick.extend(self.last_syllable_spans.iter().filter(|s| !is_pinned(s)).cloned());
    }

    /// 锁定的词块里有没有和选之前显示的不同的
    fn picks_changed_text(&self) -> bool {
        self.pinned_segments.iter().any(|(&start, (end, text))| !Self::spells(&self.shown_at_pick, start, *end, text))
    }

    /// `shown` 在拼音 `[start, end)` 上的字拼起来（忽略显示用空格）是不是 `text`。
    /// 选定这样的词，只是接受了整句里原来的字
    fn spells(shown: &[SegmentSpan], start: usize, end: usize, text: &str) -> bool {
        let shown = shown.iter().filter(|s| start <= s.start && s.end <= end).map(|s| s.text.as_str());
        strip_whitespace(&shown.collect::<String>()) == strip_whitespace(text)
    }

    fn format_segment_spans(spans: &[SegmentSpan]) -> String {
        let mut out = String::new();
        let mut prev_is_ascii: Option<bool> = None;
        for sp in spans {
            if sp.text.is_empty() {
                continue;
            }
            let curr_is_ascii = sp.text.is_ascii();
            if let Some(prev_ascii) = prev_is_ascii {
                if prev_ascii != curr_is_ascii || (prev_ascii && curr_is_ascii) {
                    out.push(' ');
                }
            }
            out.push_str(&sp.text);
            prev_is_ascii = Some(curr_is_ascii);
        }
        out
    }

    /// 当后台异步大模型返回结果或设置变更时，刷新当前候选列表并返回最新视图模型
    pub fn refresh_candidates(&mut self) -> CandidateWindowViewModel {
        if !self.input_buffer.is_empty() {
            self.recompute_candidates();
        }
        self.build_view_model()
    }

    /// 后台大模型异步仲裁完成后的刷新：
    /// 若用户此时正在翻页、用 ↑↓ 选中了非首项或选中了整句行，则不立即重排，
    /// 避免候选在用户按数字键的瞬间突然变动导致选错词（结果已写入缓存，下一次击键自然生效）。
    pub fn refresh_candidates_after_ai(&mut self) -> CandidateWindowViewModel {
        let user_is_navigating = self.current_page > 0
            || self.selected_candidate_index > 0
            || self.full_sentence_selected;
        if !self.input_buffer.is_empty() && !user_is_navigating {
            self.recompute_candidates();
        }
        self.build_view_model()
    }

    /// 动态应用并保存 AI 模型与模糊音配置
    pub fn apply_persistent_config(&mut self, cfg: &ImePersistentConfig) {
        self.core.fuzzy_config = cfg.fuzzy_config.clone();
        self.ai.cloud_client.config = cfg.ai_config.clone();
        if !self.input_buffer.is_empty() {
            self.recompute_candidates();
        }
    }

    /// 直接将当前实时合成的整句首选上屏
    pub fn commit_full_sentence(&mut self) -> KeyAction {
        if self.last_full_sentence.is_empty()
            || self.is_t9_raw_digit_fallback(&self.last_full_sentence, &self.last_full_segments)
        {
            return KeyAction::EatAndUpdateUi(self.build_view_model());
        }
        if self.shows_raw_candidate() {
            return self.commit_raw_with_pins();
        }
        let full_text = self.last_full_sentence.clone();
        let typed_english = self.typed_english_code(&full_text, 0, self.input_buffer.len());
        let full_code = typed_english
            .clone()
            .unwrap_or_else(|| self.learning_code_for_span(0, self.input_buffer.len(), None));
        let full_syl_code = typed_english.unwrap_or_else(|| {
            self.learning_syllable_code_for_span(0, self.input_buffer.len(), None, None)
        });
        let has_pins = !self.pinned_segments.is_empty();
        // 主动改选：选定的词里有和原来显示的不同的。只是逐段接受了显示的结果（选了前缀「我来」再按空格），与空格上屏没有区别
        let changed_by_user = self.picks_changed_text();
        self.ai.invalidate_cache_for_pinyin(&full_code);
        self.ai.invalidate_cache_for_pinyin(self.pinyin());
        let full_segments = self.last_full_segments.clone();
        // 仅在用户从句首起主动逐段选字造词（`!had_auto_prefix_lock` 且总长 <= 4 字）或单段短词（<= 4 字）时将整串记入词表；
        // 若用户只是把光标移到句中改字（自动锁定了前面未选的默认前缀）或输入多段长句，则只学习相邻词块的二元搭配（Bigram），
        // 避免把一次句中改字（如在 `gan jue |ying gai` 中把 `ying` 选为「影」合成「感觉影该」）误造成高权重四字词而污染后续输入！
        let full_char_cnt = full_text.chars().count();
        if !full_code.is_empty()
            && ((has_pins && !self.had_auto_prefix_lock && full_char_cnt <= 4)
                || (!has_pins && full_segments.len() <= 1 && full_char_cnt <= 4))
        {
            self.core
                .commit_candidate_ex(&full_syl_code, &full_text, None, changed_by_user);
        }
        if changed_by_user {
            self.learn_correction(&full_code, &full_text, &full_segments);
        }
        if has_pins {
            for pair in full_segments.windows(2) {
                self.core.learn_bigram(&pair[0].text, &pair[1].text);
            }
        }
        for seg in &full_segments {
            let (start, end) = (self.pinyin_position(seg.start), self.pinyin_position(seg.end));
            if start < end && end <= full_code.len() {
                let seg_code = &full_code[start..end];
                if seg_code != full_code {
                    self.ai.invalidate_cache_for_pinyin(seg_code);
                }
            }
        }
        self.reset_input_state();
        self.append_history(&full_text);

        let ghost = self.predict_ghost();
        self.pending_ghost_text = ghost.clone();

        KeyAction::EatAndCommit {
            committed_text: full_text,
            ghost_text: ghost,
        }
    }

    /// 用户没要显示的首选，这串拼音定下来的是 `text`（点选的，或者一段段拼出来的）：
    /// 记住在这段上文下是它；够长的整句另外不分上文记一份
    fn learn_correction(&mut self, code: &str, text: &str, segments: &[SegmentSpan]) {
        if !self.context_memory_enabled || code.is_empty() {
            return;
        }
        let context = self.context_before_cursor().to_string();
        self.core.learn_context_choice(&context, code, text);
        let segments = segments
            .iter()
            .map(|s| {
                let char_count = s.text.chars().filter(|c| !c.is_whitespace()).count();
                (self.pinyin_position(s.start), self.pinyin_position(s.end), char_count)
            })
            .collect();
        let keys = self.pinyin().to_string();
        self.core.learn_sentence_choice(&keys, text, segments);
    }

    fn commit_candidate_at_visible_index(&mut self, visible_idx: usize) -> KeyAction {
        let global_idx = self.current_page * self.page_size + visible_idx;
        self.commit_candidate_global_index(global_idx)
    }

    fn commit_candidate_global_index(&mut self, global_idx: usize) -> KeyAction {
        if global_idx >= self.current_candidates.len() {
            return KeyAction::EatAndUpdateUi(self.build_view_model());
        }
        let chosen = self.current_candidates[global_idx].clone();
        if self.is_t9_raw_digit_fallback(&chosen.text, &chosen.segment_spans) {
            return KeyAction::EatAndUpdateUi(self.build_view_model());
        }
        if chosen.tag == UNDECODED_TAG {
            return self.commit_raw_with_pins();
        }
        if chosen.tag == emoji::EMOJI_TAG {
            // 表情只上屏，不记进个人词库，也不学搭配
            self.reset_input_state();
            self.append_history(&chosen.text);
            let ghost = self.predict_ghost();
            self.pending_ghost_text = ghost.clone();
            return KeyAction::EatAndCommit {
                committed_text: chosen.text,
                ghost_text: ghost,
            };
        }
        if chosen.tag == "[联想补全]" || chosen.tag == "[记忆联想]" {
            // 搭配补全或更长短语的简拼记忆联想（如输入 `zhedan` 点选 `这单生意`、输入 `ssm` 点选 `是什么印章`）：
            // 整词直接上屏，按词条自身的完整拼音编码记入个人词频，绝不污染原短编码的首选
            let full_pinyin: String = chosen
                .preedit
                .chars()
                .filter(|c| c.is_ascii_alphabetic())
                .map(|c| c.to_ascii_lowercase())
                .collect();
            self.ai.invalidate_cache_for_pinyin(self.pinyin());
            if !full_pinyin.is_empty() && chosen.text.chars().count() <= 6 {
                self.ai.invalidate_cache_for_pinyin(&full_pinyin);
                self.core
                    .commit_candidate_ex(&full_pinyin, &chosen.text, None, true);
            }
            self.reset_input_state();
            self.append_history(&chosen.text);
            let ghost = self.predict_ghost();
            self.pending_ghost_text = ghost.clone();
            return KeyAction::EatAndCommit {
                committed_text: chosen.text,
                ghost_text: ghost,
            };
        }
        let n = self.input_buffer.len();
        let span_start = chosen.segment_spans.first().map(|s| s.start).unwrap_or(0);
        let span_end = chosen
            .segment_spans
            .last()
            .map(|s| s.end)
            .unwrap_or(chosen.consumed_len)
            .min(n);
        // 开头和末尾的分词符不是没选的字母：候选盖住它们之间的全部字母，就是整句
        let first_letter = n - self.input_buffer.trim_start_matches('\'').len();
        let last_letter = self.input_buffer.trim_end_matches('\'').len();

        // 统一渐进分词锁定逻辑（无论在句尾选中「[前缀选词]」还是将光标置于某音节选词）：
        // 若选中的是局部词块（前面或后面还有字母），则将该词块锁定在 `pinned_segments` 中：
        // - 若全部音节均已选定（`first_unpinned >= n`），立即合成完整句子一并上屏！
        // - 若所选词块前方仍有未选音节（`first_unpinned < span_start`），立即跳回前方首个未选音节供用户选字；
        // - 否则向后推进到下一个未选音节（如选定「我来」后从 `ce shi yi xia` 开始）！
        if self.active_syllable_index().is_some() || span_start > first_letter || span_end < last_letter {
            let picked_on_tapped_syllable = self.on_tapped_syllable();
            let mut auto_preserved_t9_siblings = false;
            if !chosen.segment_spans.is_empty() {
                // 选的就是整句里这一段原来的字（如选前缀「我来」、改了前面的字之后按空格接受后面的「失败」）：
                // 只是接受了显示的结果，按空格上屏记，不算主动改选
                let accepts_shown = Self::spells(&self.last_syllable_spans, span_start, span_end, &chosen.text);
                self.remember_shown();
                if span_start > 0 && self.first_unpinned_offset() < span_start {
                    self.had_auto_prefix_lock = true;
                }
                // 九宫格点选简拼中间的某个单键字（如 `256 -> 不可能` 中点 `k` 改选「看」或「咯」）：
                // 自动保底保留同句中未被改选覆盖的其他单键简拼字（如 `0..1 -> 不`、`2..3 -> 能`），
                // 防止重解剩余孤立单键 `2`/`6` 时误变回零声母「啊」「吗」破坏原句前后字
                if picked_on_tapped_syllable && self.is_t9_composing() {
                    let siblings: Vec<SegmentSpan> = self
                        .last_syllable_spans
                        .iter()
                        .filter(|sp| {
                            sp.end.saturating_sub(sp.start) == 1
                                && !sp.text.is_empty()
                                && !sp.text.is_ascii()
                                && (sp.end <= span_start || sp.start >= span_end)
                                && !self
                                    .pinned_segments
                                    .iter()
                                    .any(|(&ps, &(pe, _))| ps < sp.end && pe > sp.start)
                        })
                        .cloned()
                        .collect();
                    if !siblings.is_empty() {
                        auto_preserved_t9_siblings = true;
                        self.had_auto_prefix_lock = true;
                        for sp in siblings {
                            self.pinned_segments
                                .insert(sp.start, (sp.end, sp.text));
                        }
                    }
                }
                for seg in &chosen.segment_spans {
                    let s_start = seg.start.min(n);
                    let s_end = seg.end.min(n);
                    if s_start >= s_end {
                        continue;
                    }
                    self.pinned_segments
                        .retain(|&s, &mut (e, _)| e <= s_start || s >= s_end);
                    self.pinned_segments
                        .insert(s_start, (s_end, seg.text.clone()));
                }
                let typed_english = self.typed_english_code(&chosen.text, span_start, span_end);
                let slice_code = typed_english.clone().unwrap_or_else(|| {
                    self.learning_code_for_span(span_start, span_end, Some(&chosen.preedit))
                });
                let slice_syl_code = typed_english.unwrap_or_else(|| {
                    self.learning_syllable_code_for_span(
                        span_start,
                        span_end,
                        Some(&chosen.preedit),
                        Some(&chosen.syllable_spans),
                    )
                });
                let prev_word = self
                    .last_full_segments
                    .iter()
                    .find(|s| s.end == span_start)
                    .map(|s| s.text.clone())
                    .or_else(|| {
                        self.pinned_segments
                            .iter()
                            .find(|(_, &(e, _))| e == span_start)
                            .map(|(_, (_, txt))| txt.clone())
                    });
                let is_single_syllable = chosen.text.chars().count() <= 1
                    || self.reading.is_none()
                        && (ime_core::pinyin::is_valid_or_alias_syllable(&slice_code) || slice_code.len() <= 1);
                if is_single_syllable {
                    // 句中单字改选：只学习「上一个词 + 这个字」的搭配，不全局提升该字，
                    // 避免一次把 `de` 选成「得」后所有句子里的「的」都变成「得」
                    if let Some(prev) = prev_word.as_deref() {
                        self.core.learn_bigram(prev, &chosen.text);
                    }
                } else if !slice_code.is_empty()
                    && (chosen.segment_spans.len() == 1
                        || (!self.had_auto_prefix_lock && chosen.text.chars().count() <= 6))
                {
                    self.core.commit_candidate_ex(
                        &slice_syl_code,
                        &chosen.text,
                        prev_word.as_deref(),
                        !accepts_shown,
                    );
                }
                self.ai.invalidate_cache_for_pinyin(&slice_code);
                self.ai.invalidate_cache_for_pinyin(self.pinyin());
            }

            let first_unpinned = self.first_unpinned_offset();
            // 触屏在点的音节上选字：只有选到句尾、整句也都由用户亲自选定了才直接上屏
            if first_unpinned >= n
                && !auto_preserved_t9_siblings
                && (!picked_on_tapped_syllable || span_end >= n)
            {
                self.recompute_candidates();
                return self.commit_full_sentence();
            }
            if picked_on_tapped_syllable {
                // 回到整句（保留选定的字），不自动跳到别的音节：首选是 AI 按这次选字重新排过的整句
                self.return_cursor_to_end();
                return KeyAction::EatAndUpdateUi(self.build_view_model());
            }

            let next_pos = if first_unpinned < span_start {
                first_unpinned
            } else {
                let forward = self.next_unpinned_offset_from(span_end);
                if forward < n {
                    forward
                } else {
                    first_unpinned
                }
            };

            self.cursor_pos = next_pos;
            self.touch_edit_range = None;
            self.cursor_syllable_mode = true;
            self.cursor_auto_advanced = true;
            self.last_op_was_pinyin_edit = false;
            self.full_sentence_selected = false;
            self.current_page = 0;
            self.selected_candidate_index = 0;
            self.recompute_candidates();
            return KeyAction::EatAndUpdateUi(self.build_view_model());
        }

        let typed_english = self.typed_english_code(&chosen.text, 0, n);
        let consumed_code = typed_english
            .clone()
            .unwrap_or_else(|| self.learning_code_for_span(0, n, Some(&chosen.preedit)));
        let consumed_syl_code = typed_english.unwrap_or_else(|| {
            self.learning_syllable_code_for_span(
                0,
                n,
                Some(&chosen.preedit),
                Some(&chosen.syllable_spans),
            )
        });
        // 按选词来学（只有一段或不超过 6 个字的整句也记下，多段时再学相邻词块的搭配和其中的词；
        // 不然只记 4 个字以内的单段词）：没要首选；或者有锁定词块（回到整句后选整句）
        let learn_as_choice = global_idx > 0 || !self.pinned_segments.is_empty();
        // 记录里算不算主动改选：没要首选；或者锁定的词块里有和原来显示的不同的。
        // 都相同，说明只是逐段接受了显示的结果：照样按选词来学，只是不算主动改选
        let is_explicit = global_idx > 0 || self.picks_changed_text();

        if is_explicit {
            self.learn_correction(&consumed_code, &chosen.text, &chosen.segment_spans);
        }

        self.ai.invalidate_cache_for_pinyin(&consumed_code);
        self.ai.invalidate_cache_for_pinyin(self.pinyin());

        let chosen_char_cnt = chosen.text.chars().count();
        if !consumed_code.is_empty()
            && ((learn_as_choice && (chosen_char_cnt <= 6 || chosen.segment_spans.len() <= 1))
                || (!learn_as_choice && chosen.segment_spans.len() <= 1 && chosen_char_cnt <= 4))
        {
            self.core
                .commit_candidate_ex(&consumed_syl_code, &chosen.text, None, is_explicit);
        }
        if chosen.segment_spans.len() > 1 && learn_as_choice {
            for pair in chosen.segment_spans.windows(2) {
                self.core.learn_bigram(&pair[0].text, &pair[1].text);
            }
            for span in &chosen.segment_spans {
                let seg_chars = span.text.chars().count();
                let is_particle_compound =
                    seg_chars >= 3 && span.text.ends_with(['的', '了', '着', '过']);
                if (2..=4).contains(&seg_chars)
                    && !is_particle_compound
                    && span.start < span.end
                    && span.end <= self.input_buffer.len()
                {
                    let seg_code = self.learning_code_for_span(
                        span.start,
                        span.end,
                        Some(&span.code_key),
                    );
                    let seg_syl_code = self.learning_syllable_code_for_span(
                        span.start,
                        span.end,
                        Some(&span.code_key),
                        Some(&chosen.syllable_spans),
                    );
                    if !seg_code.is_empty() && seg_code != consumed_code {
                        self.core
                            .commit_candidate_ex(&seg_syl_code, &span.text, None, false);
                        self.ai.invalidate_cache_for_pinyin(&seg_code);
                    }
                }
            }
        }

        self.reset_input_state();
        self.append_history(&chosen.text);

        let ghost = self.predict_ghost();
        self.pending_ghost_text = ghost.clone();

        KeyAction::EatAndCommit {
            committed_text: chosen.text,
            ghost_text: ghost,
        }
    }

    fn append_history(&mut self, text: &str) {
        self.committed_history.push_str(text);
        if self.committed_history.chars().count() > HISTORY_MAX_CHARS {
            let chars: Vec<char> = self.committed_history.chars().collect();
            self.committed_history = chars[chars.len() - HISTORY_MAX_CHARS..].iter().collect();
        }
        // 宿主提供了光标前文本时，上屏的文字紧接在它后面，保持上文新鲜直到宿主下次刷新
        if let Some(ctx) = self.host_context.as_mut() {
            ctx.push_str(text);
            if ctx.chars().count() > HISTORY_MAX_CHARS {
                *ctx = Self::tail_chars(ctx, HISTORY_MAX_CHARS);
            }
        }
    }

    pub fn build_view_model(&self) -> CandidateWindowViewModel {
        if self.input_buffer.is_empty() {
            return CandidateWindowViewModel {
                visible: false,
                ghost_text_preview: self.pending_ghost_text.clone(),
                ..Default::default()
            };
        }
        let start = self.current_page * self.page_size;
        let visible_candidates = self.shown_candidates(start, start + self.page_size).into_owned();
        let selected_idx = if visible_candidates.is_empty() {
            0
        } else {
            self.selected_candidate_index
                .min(visible_candidates.len() - 1)
        };
        let active_syl = self.active_syllable_index();
        let preedit = if !self.last_syllable_spans.is_empty() {
            self.last_syllable_spans
                .iter()
                .map(|s| s.code_key.as_str())
                .collect::<Vec<_>>()
                .join("'")
        } else {
            self.pinyin().to_string()
        };

        let mut full_sentence_parts: Vec<(String, bool)> = Vec::new();
        if self.last_syllable_spans.is_empty() || self.pinned_segments.is_empty() {
            if !self.last_full_sentence.is_empty() {
                full_sentence_parts.push((self.last_full_sentence.clone(), false));
            }
        } else {
            let full = self.last_full_sentence.as_str();
            let mut byte_cursor = 0usize;
            // 选定的是字，不一定是整个词：按字分
            for seg in &self.last_syllable_spans {
                if seg.text.is_empty() {
                    continue;
                }
                let is_pinned = self
                    .pinned_segments
                    .iter()
                    .any(|(&s, &(e, _))| seg.start >= s && seg.end <= e);
                if let Some(rel) = full[byte_cursor..].find(&seg.text) {
                    let prefix_gap = &full[byte_cursor..byte_cursor + rel];
                    if !prefix_gap.is_empty() {
                        let gap_pinned = is_pinned
                            && full_sentence_parts.last().is_some_and(|last| last.1);
                        if let Some(last) = full_sentence_parts.last_mut() {
                            if last.1 == gap_pinned {
                                last.0.push_str(prefix_gap);
                            } else {
                                full_sentence_parts.push((prefix_gap.to_string(), gap_pinned));
                            }
                        } else {
                            full_sentence_parts.push((prefix_gap.to_string(), false));
                        }
                    }
                    let seg_end = byte_cursor + rel + seg.text.len();
                    let piece = &full[byte_cursor + rel..seg_end];
                    if let Some(last) = full_sentence_parts.last_mut() {
                        if last.1 == is_pinned {
                            last.0.push_str(piece);
                        } else {
                            full_sentence_parts.push((piece.to_string(), is_pinned));
                        }
                    } else {
                        full_sentence_parts.push((piece.to_string(), is_pinned));
                    }
                    byte_cursor = seg_end;
                } else if let Some(last) = full_sentence_parts.last_mut() {
                    if last.1 == is_pinned {
                        last.0.push_str(&seg.text);
                    } else {
                        full_sentence_parts.push((seg.text.clone(), is_pinned));
                    }
                } else {
                    full_sentence_parts.push((seg.text.clone(), is_pinned));
                }
            }
            if byte_cursor < full.len() {
                let tail = &full[byte_cursor..];
                if let Some(last) = full_sentence_parts.last_mut() {
                    last.0.push_str(tail);
                } else {
                    full_sentence_parts.push((tail.to_string(), false));
                }
            }
        }

        let edited_byte_range = self.touch_edit_range.and_then(|(s, e)| {
            let n = self.input_buffer.len();
            let (s, e) = (self.shown_position(s.min(n)), self.shown_position(e.min(n)));
            (s < e).then_some((s, e))
        });

        CandidateWindowViewModel {
            visible: true,
            preedit_text: preedit,
            page_index: self.current_page,
            page_size: self.page_size,
            total_candidates: self.current_candidates.len(),
            visible_candidates,
            selected_candidate_index: selected_idx,
            full_sentence_selected: self.full_sentence_selected,
            active_scene_label: self.active_scene.label().to_string(),
            ai_semantic_hint: self.last_ai_hint.clone(),
            ghost_text_preview: None,
            composed_full_sentence: self.last_full_sentence.clone(),
            full_sentence_parts,
            syllable_spans: self.shown_spans(&self.last_syllable_spans),
            top_segments: self.shown_spans(&self.last_full_segments),
            cursor_byte_pos: self.shown_position(self.cursor_pos),
            active_syllable_index: active_syl,
            edited_byte_range,
            t9_syllables: self.last_t9_syllables.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_lexicon::CompiledLexicon;
    use std::path::PathBuf;

    #[test]
    fn test_tsf_key_session_workflow_and_ghost_text() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let core = ImeCoreEngine::new(lexicon);
        let ai = DualModeAiOrchestrator::default();
        let mut session = KeySession::new(core, ai);

        // 模拟切换到 VS Code 进程
        session.on_foreground_process_changed("Code.exe");
        assert_eq!(session.active_scene, AppScene::CodeEditor);

        // 模拟逐字母敲击 "wozaiyongrust"
        for ch in "wozaiyongrust".chars() {
            let act = session.process_key(VirtualKey::Char(ch));
            assert!(matches!(act, KeyAction::EatAndUpdateUi(_)));
        }

        // 按空格键首选上屏 -> 应输出 "我在用 Rust" 并触发 AI Ghost Text 预测
        let commit_act = session.process_key(VirtualKey::Space);
        match commit_act {
            KeyAction::EatAndCommit {
                committed_text,
                ghost_text,
            } => {
                assert_eq!(committed_text, "我在用 Rust");
                assert!(ghost_text.is_some());
            }
            _ => panic!("Expected EatAndCommit"),
        }

        // 紧接着按 Tab 键一键采纳 AI Ghost Text 续写
        let tab_act = session.process_key(VirtualKey::Tab);
        assert!(matches!(
            tab_act,
            KeyAction::EatAndCommit {
                committed_text,
                ..
            } if committed_text.contains("输入法")
        ));
    }

    #[test]
    fn test_pinyin_cursor_navigation_typo_edit_and_syllable_selection() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let core = ImeCoreEngine::new(lexicon);
        let ai = DualModeAiOrchestrator::default();
        let mut session = KeySession::new(core, ai);
        session.active_scene = AppScene::CodeEditor;

        // 1. 测试句中拼音输错回退修改：将 "wozaiyongrustxieapi" 故意输错成 "wozaiyongrustxirapi" (xie -> xir)
        for ch in "wozaiyongrustxirapi".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        // ← 键按整音节跳：每次都落在某个音节的最前端
        let syl_starts: Vec<usize> = session.last_syllable_spans.iter().map(|s| s.start).collect();
        session.process_key(VirtualKey::Left);
        assert_eq!(session.cursor_pos, *syl_starts.last().unwrap());
        assert_eq!(
            session.active_syllable_index(),
            Some(syl_starts.len() - 1),
            "光标在音节最前端时应高亮该音节"
        );
        // 继续按 ← 直到越过错误字母 'r'（byte 15），再用 → 逐字母移动到 'r' 之后（byte 16）
        while session.cursor_pos > 15 {
            let before = session.cursor_pos;
            session.process_key(VirtualKey::Left);
            assert!(syl_starts.contains(&session.cursor_pos));
            assert!(session.cursor_pos < before);
        }
        while session.cursor_pos < 16 {
            session.process_key(VirtualKey::Right);
        }
        assert_eq!(session.cursor_pos, 16);
        // 按退格删除错误字母 'r'，再输入正确字母 'e'
        session.process_key(VirtualKey::Backspace);
        session.process_key(VirtualKey::Char('e'));
        assert_eq!(session.input_buffer, "wozaiyongrustxieapi");
        assert_eq!(session.last_full_sentence, "我在用 Rust 写 API");
        // 修改完句中拼音后，默认焦点在当前音节候选词上；按 ↑ 键选中「整句」行，按空格将修正后的整句上屏！
        assert!(!session.build_view_model().full_sentence_selected);
        session.process_key(VirtualKey::Up);
        assert!(session.build_view_model().full_sentence_selected);
        let commit_act = session.process_key(VirtualKey::Space);
        assert_eq!(
            commit_act,
            KeyAction::EatAndCommit {
                committed_text: "我在用 Rust 写 API".to_string(),
                ghost_text: None,
            }
        );

        // 1b. 测试用户真实场景：误输 "youxiaojiao"，按 ← 跳到 |jiao 后按退格删掉 xiao 的 'o' 变成 "youxiajiao"：
        // 此时默认焦点仍在 jiao 的候选词（1 叫），按 ↑ 键可向上选中「整句 右下角」，按 ↓ 键可退回 `1 叫`，按 ↑ 再按空格即输出「右下角」！
        for ch in "youxiaojiao".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        session.process_key(VirtualKey::Left); // 跳到 |jiao
        session.process_key(VirtualKey::Backspace); // 删掉 xiao 末尾的 'o'
        let vm_yxj = session.build_view_model();
        assert_eq!(session.input_buffer, "youxiajiao");
        assert_eq!(vm_yxj.composed_full_sentence, "右下角");
        assert!(!vm_yxj.full_sentence_selected);
        assert_eq!(vm_yxj.selected_candidate_index, 0);
        // 按 ↑ 选中「整句 右下角」
        session.process_key(VirtualKey::Up);
        assert!(session.build_view_model().full_sentence_selected);
        // 按 ↓ 退回下方第 1 候选词
        session.process_key(VirtualKey::Down);
        assert!(!session.build_view_model().full_sentence_selected);
        assert_eq!(session.build_view_model().selected_candidate_index, 0);
        // 再次按 ↑ 选中「整句 右下角」并按空格上屏
        session.process_key(VirtualKey::Up);
        assert!(session.build_view_model().full_sentence_selected);
        let commit_yxj = session.process_key(VirtualKey::Space);
        assert_eq!(
            commit_yxj,
            KeyAction::EatAndCommit {
                committed_text: "右下角".to_string(),
                ghost_text: None,
            }
        );

        // 2. 测试光标移动到某个拼音音节上，选词列表联动对应并局部换词：
        for ch in "woshiyongclaudedeapizuochengxu".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        // 点击第 1 个音节 "shi" (wo'shi'yong 的 shi, index = 1)
        session.click_pinyin_syllable(1, None);
        assert_eq!(session.active_syllable_index(), Some(1));
        let vm = session.build_view_model();
        // 此时候选列表应自动切换为从 "shi" 出发的候选词（含 "使用", "是用", "是"...）
        assert!(vm.visible_candidates.iter().any(|c| c.text == "是用" || c.text == "是"));
        let pos = vm
            .visible_candidates
            .iter()
            .position(|c| c.text == "是用" || c.text == "是")
            .unwrap();
        session.process_key(VirtualKey::Digit((pos + 1) as u8));
        let vm_after = session.build_view_model();
        // 选定后整句更新为 "我是用 Claude 的 API 做程序"，且光标自动推进到后续未锁定音节
        assert_eq!(vm_after.composed_full_sentence, "我是用 Claude 的 API 做程序");
        assert!(vm_after.full_sentence_parts.iter().any(|(_, pinned)| *pinned));
        let final_commit = session.process_key(VirtualKey::Space);
        assert_eq!(
            final_commit,
            KeyAction::EatAndCommit {
                committed_text: "我是用 Claude 的 API 做程序".to_string(),
                ghost_text: None,
            }
        );

        // 3. 测试「我来测试一下」(wolaiceshiyixia) 渐进选词：
        // 选定「我来」→ 整句中「我来」高亮标记为已锁定、备选中不再出现「我来」、光标与备选从 ce shi yi xia 开始 → 选定「测试」→ 选定「一下」完成整句上屏
        for ch in "wolaiceshiyixia".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        let vm_init = session.build_view_model();
        let wolai_idx = vm_init
            .visible_candidates
            .iter()
            .position(|c| c.text == "我来")
            .expect("Expected '我来' in initial prefix candidates");
        session.process_key(VirtualKey::Digit((wolai_idx + 1) as u8));

        let vm_step1 = session.build_view_model();
        // 整句预览中「我来」应标记为已选定 (is_pinned = true)，余下「测试一下」为未选定 (false)
        assert_eq!(
            vm_step1.full_sentence_parts,
            vec![("我来".to_string(), true), ("测试一下".to_string(), false)]
        );
        // 光标应推进到 `ce` (byte 5, 第 3 个音节 index = 2)
        assert_eq!(vm_step1.cursor_byte_pos, 5);
        assert_eq!(vm_step1.active_syllable_index, Some(2));
        // 已选定的「我来」或「我」绝不应再出现在备选列表中，且备选应从 ce shi yi xia 开始（包含「测试一下」「测试」等）
        assert!(!vm_step1.visible_candidates.iter().any(|c| c.text.starts_with('我')));
        assert_eq!(vm_step1.visible_candidates[0].text, "测试一下");
        let ceshi_idx = vm_step1
            .visible_candidates
            .iter()
            .position(|c| c.text == "测试")
            .expect("Expected '测试' in candidates starting at ce");
        session.process_key(VirtualKey::Digit((ceshi_idx + 1) as u8));

        let vm_step2 = session.build_view_model();
        // 此时「我来测试」均已锁定高亮，光标推进到 `yi` (byte 10, index = 4)
        assert_eq!(
            vm_step2.full_sentence_parts,
            vec![("我来测试".to_string(), true), ("一下".to_string(), false)]
        );
        assert_eq!(vm_step2.cursor_byte_pos, 10);
        assert_eq!(vm_step2.active_syllable_index, Some(4));
        assert!(!vm_step2.visible_candidates.iter().any(|c| c.text == "测试"));
        assert_eq!(vm_step2.visible_candidates[0].text, "一下");

        // 再选定「一下」到达句尾，自动将完整句子「我来测试一下」上屏！
        let step3_act = session.process_key(VirtualKey::Digit(1));
        assert_eq!(
            step3_act,
            KeyAction::EatAndCommit {
                committed_text: "我来测试一下".to_string(),
                ghost_text: None,
            }
        );

        // 5. 测试在 "wolaiceshi" 中选定前缀「我来」后继续追加输入 "yixia"，新字母应追加到句尾且保持「我来」锁定与 |ce 焦点
        for ch in "wolaiceshi".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        let wolai_idx2 = session
            .build_view_model()
            .visible_candidates
            .iter()
            .position(|c| c.text == "我来")
            .unwrap();
        session.process_key(VirtualKey::Digit((wolai_idx2 + 1) as u8));
        for ch in "yixia".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        let vm_append = session.build_view_model();
        assert_eq!(
            vm_append.full_sentence_parts,
            vec![("我来".to_string(), true), ("测试一下".to_string(), false)]
        );
        assert_eq!(vm_append.cursor_byte_pos, 5);
        assert_eq!(vm_append.visible_candidates[0].text, "测试一下");
        session.process_key(VirtualKey::Escape);

        // 6. 测试双字前缀选词必须全部排在单字之前（如输入 "nizaifansipaichayixia"，"你在"/"你再"/"拟在" 均排在 "你"/"尼"/"泥" 之前）
        for ch in "nizaifansipaichayixia".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        let all_texts: Vec<String> = session
            .current_candidates
            .iter()
            .map(|c| c.text.clone())
            .collect();
        let pos_nizai1 = all_texts.iter().position(|t| t == "你在").expect("Expected '你在'");
        let pos_nizai2 = all_texts.iter().position(|t| t == "你再").expect("Expected '你再'");
        let pos_nizai3 = all_texts.iter().position(|t| t == "拟在").expect("Expected '拟在'");
        let pos_ni_char = all_texts.iter().position(|t| t == "你").expect("Expected '你'");
        assert!(
            pos_nizai1 < pos_ni_char && pos_nizai2 < pos_ni_char && pos_nizai3 < pos_ni_char,
            "Expected all 2-char prefix words ('你在','你再','拟在') before single-char '你', got: {:?}",
            all_texts
        );
        // 且第一页即可直接选到「你再反思排查一下」或「你再」
        let page1_texts: Vec<String> = session
            .build_view_model()
            .visible_candidates
            .into_iter()
            .map(|c| c.text)
            .collect();
        assert!(
            page1_texts.iter().any(|t| t == "你再反思排查一下" || t == "你再"),
            "Expected '你再反思排查一下' or '你再' on Page 1, got: {:?}",
            page1_texts
        );
        session.process_key(VirtualKey::Escape);

        // 7a. 测试句中改错拼音（如把 `zaojia` 改为 `zaijia`，或把 `ganjieyinggai` 改为 `ganjueyinggai`）后：
        // - 当尚未手动锁定任何词块时，修改拼音后候选栏必须从句首展示（如 `1 在家  2 在  3 再...` / `1 感觉应该  2 感觉...`），
        //   绝不能因为光标停在音节边界而跳去高亮后方音节（如 `|jia` 或 `|ying`）导致前面的字无法选择！
        for ch in "zaojia".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        session.process_key(VirtualKey::Left); // 跳到 |jia（即 zao 末尾 byte 3）
        session.process_key(VirtualKey::Backspace); // 删 'o'
        session.process_key(VirtualKey::Char('i')); // 补 'i' -> zai|jia
        let vm_zj_edit = session.build_view_model();
        assert_eq!(session.input_buffer, "zaijia");
        assert_eq!(vm_zj_edit.cursor_byte_pos, 3);
        assert_eq!(vm_zj_edit.active_syllable_index, None);
        assert_eq!(vm_zj_edit.visible_candidates[0].text, "在家");
        let from_start: Vec<&str> =
            session.current_candidates.iter().take(7).map(|c| c.text.as_str()).collect();
        assert!(
            from_start.contains(&"在") && from_start.contains(&"再"),
            "修改句中拼音后，句首的单字『在』与『再』应紧跟在整词后面，实际: {from_start:?}"
        );
        session.process_key(VirtualKey::Escape);

        for ch in "ganjieyinggai".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        session.process_key(VirtualKey::Left); // 跳到 |gai
        session.process_key(VirtualKey::Left); // 跳到 |ying（即 jie 末尾 byte 6）
        session.process_key(VirtualKey::Backspace); // 删 'e'
        session.process_key(VirtualKey::Backspace); // 删 'i'
        session.process_key(VirtualKey::Char('u'));
        session.process_key(VirtualKey::Char('e'));
        let vm_gj_edit = session.build_view_model();
        assert_eq!(session.input_buffer, "ganjueyinggai");
        assert_eq!(vm_gj_edit.cursor_byte_pos, 6);
        assert_eq!(vm_gj_edit.active_syllable_index, None);
        assert_eq!(vm_gj_edit.visible_candidates[0].text, "感觉应该");
        assert_eq!(vm_gj_edit.visible_candidates[1].text, "感觉");
        assert_eq!(
            vm_gj_edit.full_sentence_parts,
            vec![("感觉应该".to_string(), false)]
        );

        // 7b. 测试按 ← 方向键跳到后方/句中音节选字时，前面尚未选过的音节绝不能被强制跳过，
        // 选完当前音节后光标必须自动跳回前方首个未选音节，让用户可以直接选择前面的字！
        session.process_key(VirtualKey::Escape);
        for ch in "zaijia".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        session.process_key(VirtualKey::Left); // 跳到 |jia
        let vm_zj_left = session.build_view_model();
        assert_eq!(vm_zj_left.active_syllable_index, Some(1));
        assert_eq!(vm_zj_left.visible_candidates[0].text, "家");
        assert_eq!(
            vm_zj_left.full_sentence_parts,
            vec![("在家".to_string(), false)],
            "仅移動光标到 |jia 尚未选字时，前面未选的『在』不应伪装成已选绿框"
        );
        let jia_idx = vm_zj_left
            .visible_candidates
            .iter()
            .position(|c| c.text == "加")
            .expect("Expected '加' in jia candidates");
        session.process_key(VirtualKey::Digit((jia_idx + 1) as u8));
        // 选定后方 `jia -> 加` 后，前方 `zai` 尚未选择，光标必须立即跳回 0 (`|zai`) 供用户选择前面的字！「加」带出「再加」
        let vm_zj_after_jia = session.build_view_model();
        assert_eq!(vm_zj_after_jia.active_syllable_index, Some(0));
        assert_eq!(
            vm_zj_after_jia.full_sentence_parts,
            vec![("再".to_string(), false), ("加".to_string(), true)]
        );
        assert_eq!(vm_zj_after_jia.visible_candidates[0].text, "再加");
        let zai_idx = vm_zj_after_jia
            .visible_candidates
            .iter()
            .position(|c| c.text == "再")
            .expect("Expected '再' in zai candidates after pinning '加'");
        let commit_zj = session.process_key(VirtualKey::Digit((zai_idx + 1) as u8));
        assert_eq!(
            commit_zj,
            KeyAction::EatAndCommit {
                committed_text: "再加".to_string(),
                ghost_text: None,
            }
        );

        // 再测试四音节 `ganjueyinggai`：按 ← 跳到句中 `|ying` 选定单字『影』后，
        // 光标跳回句首 `|gan` 供选前面的『感觉』，选定『感觉』后再自动跳到末尾未选的 `|gai`！
        for ch in "ganjueyinggai".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        session.process_key(VirtualKey::Left); // |gai
        session.process_key(VirtualKey::Left); // |ying
        let vm_gj = session.build_view_model();
        assert_eq!(vm_gj.active_syllable_index, Some(2));
        assert_eq!(vm_gj.visible_candidates[0].text, "应该");
        let ying_char_idx = vm_gj
            .visible_candidates
            .iter()
            .position(|c| c.text == "影")
            .expect("Expected '影' in ying candidates");
        session.process_key(VirtualKey::Digit((ying_char_idx + 1) as u8));
        let vm_gj_after_ying = session.build_view_model();
        assert_eq!(
            vm_gj_after_ying.active_syllable_index,
            Some(0),
            "在 |ying 选定『影』后，由于前方 gan jue 未选，光标应跳回句首 |gan (Some(0))"
        );
        assert_eq!(
            vm_gj_after_ying.full_sentence_parts,
            vec![
                ("感觉".to_string(), false),
                ("影".to_string(), true),
                ("该".to_string(), false),
            ]
        );
        assert_eq!(vm_gj_after_ying.visible_candidates[0].text, "感觉影该");
        assert_eq!(vm_gj_after_ying.visible_candidates[1].text, "感觉");
        // 选定第 2 项『感觉』后，由于中间『影』已锁定，光标应直接跳到末尾未选的 |gai (Some(3))
        session.process_key(VirtualKey::Digit(2));
        let vm_gj_after_ganjue = session.build_view_model();
        assert_eq!(vm_gj_after_ganjue.active_syllable_index, Some(3));
        assert_eq!(
            vm_gj_after_ganjue.full_sentence_parts,
            vec![("感觉影".to_string(), true), ("该".to_string(), false)]
        );
        // 验证回退重选已锁定音节：按 ← 回到已锁定的 |ying 或 |jue 时，候选列表绝不能被清空，仍可重选！
        session.process_key(VirtualKey::Left); // |ying (已锁定为『影』)
        let vm_reselect_ying = session.build_view_model();
        assert_eq!(vm_reselect_ying.active_syllable_index, Some(2));
        assert!(
            !vm_reselect_ying.visible_candidates.is_empty()
                && vm_reselect_ying
                    .visible_candidates
                    .iter()
                    .any(|c| c.text == "应" || c.text == "影"),
            "回退到已锁定音节 |ying 时候选列表不应为空，实际: {:?}",
            vm_reselect_ying
                .visible_candidates
                .iter()
                .map(|c| &c.text)
                .collect::<Vec<_>>()
        );
        session.process_key(VirtualKey::CtrlRight); // 回到 |gai (Some(3))
        assert_eq!(session.build_view_model().active_syllable_index, Some(3));
        // 再按空格选定最后一个音节『该』，合成整句『感觉影该』上屏
        let commit_gj = session.process_key(VirtualKey::Space);
        assert_eq!(
            commit_gj,
            KeyAction::EatAndCommit {
                committed_text: "感觉影该".to_string(),
                ghost_text: None,
            }
        );
        // 关键防污染验证：因光标移到句中 |ying 改选单字而合成的『感觉影该』绝不能被误记为高优四字词，
        // 再次输入 "ganjueyinggai" 时，首选整句与第 1 候选必须依然是『感觉应该』！
        for ch in "ganjueyinggai".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        let vm_gj_retype = session.build_view_model();
        assert_eq!(vm_gj_retype.visible_candidates[0].text, "感觉应该");
        session.process_key(VirtualKey::Escape);
    }

    #[test]
    fn test_up_down_selection_user_memory_and_fuzzy_error_correction() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let core = ImeCoreEngine::new(lexicon);
        let ai = DualModeAiOrchestrator::default();
        let mut session = KeySession::new(core, ai);

        // 1. 测试上下方向键 (Up / Down) 选词与输入记忆自动晋升首选词：
        // 输入 "wode"，默认第 1 候选为 "我的"
        for ch in "wode".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        let vm0 = session.build_view_model();
        assert_eq!(vm0.selected_candidate_index, 0);
        assert_eq!(vm0.visible_candidates[0].text, "我的");
        let third_cand = vm0.visible_candidates[2].text.clone();
        assert_ne!(third_cand, "我的");

        // 按两下 Down 键高亮第 3 候选，再按一下 Up 键再按一下 Down 键验证上下切换
        session.process_key(VirtualKey::Down);
        assert_eq!(session.build_view_model().selected_candidate_index, 1);
        session.process_key(VirtualKey::Down);
        assert_eq!(session.build_view_model().selected_candidate_index, 2);
        session.process_key(VirtualKey::Up);
        assert_eq!(session.build_view_model().selected_candidate_index, 1);
        session.process_key(VirtualKey::Down);
        assert_eq!(session.build_view_model().selected_candidate_index, 2);

        // 按空格键提交当前高亮的第 3 候选
        let act = session.process_key(VirtualKey::Space);
        assert_eq!(
            act,
            KeyAction::EatAndCommit {
                committed_text: third_cand.clone(),
                ghost_text: None,
            }
        );

        // 再次输入 "wode"，刚才主动选择的词应凭借输入记忆直接晋升为第 1 首选词！
        for ch in "wode".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        let vm_after_mem = session.build_view_model();
        assert_eq!(vm_after_mem.visible_candidates[0].text, third_cand);
        assert!(vm_after_mem.visible_candidates[0].tag.contains("记忆"));
        session.process_key(VirtualKey::Escape);

        // 2. 测试平翘舌、前后鼻音与拼写手误纠错能力：
        // (a) 平翘舌 + 前后鼻音同时输错："zengde" -> 候选应包含 "真的"
        for ch in "zengde".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        let vm_zengde = session.build_view_model();
        assert!(
            vm_zengde.visible_candidates.iter().any(|c| c.text == "真的"),
            "Expected '真的' in candidates for 'zengde', got: {:?}",
            vm_zengde
                .visible_candidates
                .iter()
                .map(|c| (&c.text, &c.tag))
                .collect::<Vec<_>>()
        );
        session.process_key(VirtualKey::Escape);

        // (b) 平翘舌 + 前后鼻音同时输错："cenxu" -> 候选应包含 "程序"
        for ch in "cenxu".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        let vm_cenxu = session.build_view_model();
        assert!(
            vm_cenxu.visible_candidates.iter().any(|c| c.text == "程序"),
            "Expected '程序' in candidates for 'cenxu', got: {:?}",
            vm_cenxu
                .visible_candidates
                .iter()
                .map(|c| (&c.text, &c.tag))
                .collect::<Vec<_>>()
        );
        session.process_key(VirtualKey::Escape);

        // (c) 常见键盘顺序倒置手误："beijign" (ign -> ing) -> 候选应包含 "北京"
        for ch in "beijign".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        let vm_beijign = session.build_view_model();
        assert!(
            vm_beijign.visible_candidates.iter().any(|c| c.text == "北京"),
            "Expected '北京' in candidates for 'beijign', got: {:?}",
            vm_beijign
                .visible_candidates
                .iter()
                .map(|c| (&c.text, &c.tag))
                .collect::<Vec<_>>()
        );
        session.process_key(VirtualKey::Escape);

        // (d) 构词前缀「反」+「重力」与「这个词」会话级分步选词验证：
        for ch in "fanzhongli".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        let vm_fzl = session.build_view_model();
        assert_eq!(vm_fzl.visible_candidates[0].text, "反重力");
        // 用户主动选定首音节单字「反」，光标自动推进到 `|zhong li`，此时第 1 候选必须为「重力」且包含「中立」
        let fan_idx = session
            .current_candidates
            .iter()
            .position(|c| c.text == "反")
            .expect("Expected '反' among the candidates of fanzhongli");
        assert!(fan_idx < 7, "单字「反」应紧跟在多字候选后面: {fan_idx}");
        session.select_candidate(fan_idx);
        let vm_after_fan = session.build_view_model();
        assert_eq!(vm_after_fan.visible_candidates[0].text, "重力");
        assert!(vm_after_fan.visible_candidates.iter().any(|c| c.text == "中立"));
        session.process_key(VirtualKey::Escape);

        for ch in "zhegeci".chars() {
            session.process_key(VirtualKey::Char(ch));
        }
        let vm_zgc = session.build_view_model();
        assert_eq!(vm_zgc.visible_candidates[0].text, "这个词");
        session.process_key(VirtualKey::Escape);
    }

    // ------------------------------------------------------------------
    // 触屏键盘入口的测试
    // ------------------------------------------------------------------

    fn new_test_session() -> KeySession {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        KeySession::new(ImeCoreEngine::new(lexicon), DualModeAiOrchestrator::default())
    }

    fn type_str(session: &mut KeySession, s: &str) {
        for ch in s.chars() {
            session.process_key(VirtualKey::Char(ch));
        }
    }

    /// 在点的音节上换一个字，返回换成了什么
    fn pick_another_char(session: &mut KeySession, syllable: usize) -> String {
        let shown = session.last_syllable_spans[syllable].text.clone();
        session.click_pinyin_syllable(syllable, None);
        let is_other = |c: &&Candidate| c.text.chars().count() == 1 && c.text != shown;
        let other = session.current_candidates.iter().find(is_other).unwrap().text.clone();
        pick_on_syllable(session, syllable, &other);
        other
    }

    /// 在点的音节上选第一个叫 `text` 的候选
    fn pick_on_syllable(session: &mut KeySession, syllable: usize, text: &str) -> KeyAction {
        session.click_pinyin_syllable(syllable, None);
        assert_eq!(session.active_syllable_index(), Some(syllable));
        let idx = session
            .current_candidates
            .iter()
            .position(|c| c.text == text)
            .unwrap_or_else(|| panic!("音节 {syllable} 的候选里没有「{text}」"));
        session.select_candidate(idx)
    }

    /// 点第 `syllable` 个音节，重敲 `keys`，每敲一个键都检查：候选栏不空，首选盖住整串、含有全部锁定的字
    fn retype_and_check(session: &mut KeySession, syllable: usize, keys: &str) {
        session.click_pinyin_syllable(syllable, None);
        for ch in keys.chars() {
            session.process_key(VirtualKey::Char(ch));
            let state = format!("{} 锁定 {:?}", session.input_buffer, session.pinned_segments);
            let top = session.current_candidates.first().unwrap_or_else(|| panic!("候选栏空了：{state}"));
            assert_eq!(top.consumed_len, session.input_buffer.len(), "首选「{}」没盖住整串：{state}", top.text);
            assert_eq!(top.text, session.last_full_sentence);
            for (_, text) in session.pinned_segments.values() {
                assert!(top.text.contains(text.as_str()), "首选「{}」丢了锁定的「{text}」：{state}", top.text);
            }
            assert!(!session.is_t9_composing() || !top.text.bytes().any(|b| b.is_ascii_digit()), "{}：{state}", top.text);
        }
    }

    #[test]
    fn test_retyping_in_front_of_a_locked_word_keeps_candidates() {
        // 新敲的字母和锁定段开头正好拼成一个音节（d + ai、z + hao、zh + ao、w + o……），也照样有整句
        for (typed, locked, text, new) in [
            ("woaini", 1, "爱", "da"),
            ("woaini", 1, "爱", "bei"),
            ("woaini", 1, "爱", "zhen"),
            ("nihaoma", 1, "好", "zuo"),
            ("tamenhen", 1, "们", "wo"),
            ("jintiantian", 1, "天", "s"),
        ] {
            let mut session = new_test_session();
            session.touch_syllable_editing = true;
            type_str(&mut session, typed);
            pick_on_syllable(&mut session, locked, text);
            retype_and_check(&mut session, 0, new);
        }
        // 九宫格
        for new in ["32", "2", "94264", "7", "6", "4", "5", "8"] {
            let mut session = new_test_session();
            session.touch_syllable_editing = true;
            session.set_t9_mode(true);
            type_str(&mut session, "962464");
            pick_on_syllable(&mut session, 1, "爱");
            retype_and_check(&mut session, 0, new);
        }
    }

    #[test]
    fn test_one_letter_between_two_locked_words_keeps_candidates() {
        for (t9, typed, new) in [(false, "woaini", "dbmzh"), (false, "nihaoai", "dbzhtx"), (true, "962464", "923456789")] {
            for ch in new.chars() {
                let mut session = new_test_session();
                session.touch_syllable_editing = true;
                session.set_t9_mode(t9);
                type_str(&mut session, typed);
                for syllable in [0, 2] {
                    session.click_pinyin_syllable(syllable, None);
                    let span = session.last_syllable_spans[syllable].clone();
                    let pick = session.current_candidates.iter().position(|c| {
                        c.text.chars().count() == 1 && c.segment_spans.last().is_some_and(|s| s.end == span.end)
                    });
                    session.select_candidate(pick.unwrap());
                }
                assert_eq!(session.pinned_segments.len(), 2);
                retype_and_check(&mut session, 1, &ch.to_string());
            }
        }
    }

    #[test]
    fn test_typing_in_front_of_a_locked_word_after_home_keeps_candidates() {
        // Mac：选了前面的词，按 Home，在最前面敲字母
        for letters in ["x", "b", "zh", "d"] {
            let mut session = new_test_session();
            type_str(&mut session, "anquanma");
            let pick = session.current_candidates.iter().position(|c| c.text == "安全").unwrap();
            session.select_candidate(pick);
            session.process_key(VirtualKey::Home);
            for ch in letters.chars() {
                session.process_key(VirtualKey::Char(ch));
                assert!(!session.current_candidates.is_empty(), "{}", session.input_buffer);
                assert!(session.last_full_sentence.contains("安全"), "{}", session.last_full_sentence);
            }
        }
    }

    #[test]
    fn test_letters_waiting_always_show_a_candidate() {
        // 锁定段互相交叠，解码走不通（界面上做不出来）：还是有一条照原样的，选它和按回车一样
        for (t9, typed, raw) in [(false, "woaini", "我ini"), (true, "962464", "我464")] {
            let stuck = || {
                let mut session = new_test_session();
                session.set_t9_mode(t9);
                type_str(&mut session, typed);
                session.pinned_segments = HashMap::from([(0, (3, "我".to_string())), (2, (6, "爱你".to_string()))]);
                session.recompute_candidates();
                assert_eq!(session.current_candidates.len(), 1);
                assert_eq!(session.current_candidates[0].text, raw);
                session
            };
            let records = stuck().core.user_dict.records.len();
            for key in [VirtualKey::Space, VirtualKey::Enter, VirtualKey::Shift] {
                let mut session = stuck();
                let action = session.process_key(key);
                assert!(matches!(&action, KeyAction::EatAndCommit { committed_text, .. } if committed_text == raw), "{action:?}");
                assert_eq!(session.core.user_dict.records.len(), records, "照原样上屏的不学习");
            }
            let action = stuck().commit_full_sentence();
            assert!(matches!(&action, KeyAction::EatAndCommit { committed_text, .. } if committed_text == raw), "{action:?}");
        }
    }

    /// 选第一个只盖 `[start, end)` 的单字，返回选的字和结果
    fn pick_char(session: &mut KeySession, start: usize, end: usize) -> (String, KeyAction) {
        let is_it = |c: &Candidate| {
            c.text.chars().count() == 1
                && !c.text.is_ascii()
                && c.segment_spans.first().is_some_and(|s| s.start == start)
                && c.segment_spans.last().is_some_and(|s| s.end == end)
        };
        let idx = session.current_candidates.iter().position(is_it).expect("单字候选");
        let text = session.current_candidates[idx].text.clone();
        (text, session.select_candidate(idx))
    }

    #[test]
    fn test_choosing_word_by_word_across_separators_commits() {
        for (t9, touch, typed, words) in [
            (false, false, "xi'an", vec![(0, 2), (3, 5)]),
            (false, true, "xi'an", vec![(0, 2), (3, 5)]),
            (false, false, "xi''an", vec![(0, 2), (4, 6)]),
            (false, false, "'xi'an'", vec![(1, 3), (4, 6)]),
            (false, false, "xi'an'ren", vec![(0, 2), (3, 5), (6, 9)]),
            (true, true, "94'26", vec![(0, 2), (3, 5)]),
        ] {
            let mut session = new_test_session();
            session.touch_syllable_editing = touch;
            session.set_t9_mode(t9);
            type_str(&mut session, typed);
            let mut picked = String::new();
            for (i, &(start, end)) in words.iter().enumerate() {
                let (text, action) = pick_char(&mut session, start, end);
                picked += &text;
                match action {
                    KeyAction::EatAndCommit { committed_text, .. } => {
                        assert_eq!(i + 1, words.len(), "{typed} 选到第 {} 个就上屏了", i + 1);
                        assert_eq!(committed_text, picked, "{typed}");
                    }
                    other => {
                        assert!(i + 1 < words.len(), "{typed} 全选完了没有上屏：{other:?}");
                        // 下一步的候选从下一个没选的字母开始
                        assert_eq!(session.first_unpinned_offset(), words[i + 1].0, "{typed}");
                    }
                }
            }
            assert!(!session.is_composing(), "{typed}");
        }
    }

    #[test]
    fn test_a_leading_separator_does_not_block_the_commit() {
        for (t9, typed) in [(false, "nihao"), (true, "64426")] {
            let mut session = new_test_session();
            session.touch_syllable_editing = true;
            session.set_t9_mode(t9);
            type_str(&mut session, typed);
            session.click_pinyin_syllable(0, None);
            session.process_key(VirtualKey::Char('\''));
            assert_eq!(session.input_buffer, format!("'{typed}"));
            assert_eq!(session.current_candidates[0].text, "你好");
            let action = session.process_key(VirtualKey::Space);
            assert!(matches!(&action, KeyAction::EatAndCommit { committed_text, .. } if committed_text == "你好"), "{action:?}");
        }
    }

    #[test]
    fn test_a_sentence_with_separators_at_the_ends_is_learned_once() {
        let learned = |t9: bool, typed: &str| {
            let mut session = new_test_session();
            session.set_t9_mode(t9);
            type_str(&mut session, typed);
            session.process_key(VirtualKey::Space);
            assert!(!session.is_composing(), "{typed}");
            let records = session.core.user_dict.records.values();
            records.map(|r| (r.text.clone(), r.code_key.clone(), r.commit_count, r.explicit_count)).collect::<Vec<_>>()
        };
        for (t9, letters) in [(false, "nihao"), (true, "64426")] {
            let plain = learned(t9, letters);
            assert_eq!(plain, [("你好".to_string(), "nihao".to_string(), 1, 0)]);
            for typed in [format!("'{letters}"), format!("{letters}'")] {
                assert_eq!(learned(t9, &typed), plain, "{typed}");
            }
        }
    }

    #[test]
    fn test_enter_drops_separators_next_to_locked_words() {
        let enter = |typed: &str, words: &[(usize, usize)]| {
            let mut session = new_test_session();
            type_str(&mut session, typed);
            let picked: Vec<String> = words.iter().map(|&(s, e)| pick_char(&mut session, s, e).0).collect();
            match session.process_key(VirtualKey::Enter) {
                KeyAction::EatAndCommit { committed_text, .. } => (committed_text, picked),
                other => panic!("{other:?}"),
            }
        };
        let (text, picked) = enter("xi'an", &[(0, 2)]);
        assert_eq!(text, format!("{}an", picked[0]));
        let (text, picked) = enter("xi'an'ren", &[(0, 2), (3, 5)]);
        assert_eq!(text, format!("{}{}ren", picked[0], picked[1]));
        // 字母之间的照原样
        let (text, picked) = enter("xi'an'ren", &[(0, 2)]);
        assert_eq!(text, format!("{}an'ren", picked[0]));
        assert_eq!(enter("xi'an", &[]).0, "xi'an");
    }

    #[test]
    fn test_touch_pick_on_a_tapped_syllable_returns_to_the_sentence() {
        let mut session = new_test_session();
        session.touch_syllable_editing = true;
        type_str(&mut session, "tademingzijiaoyangjiaye");
        let n = session.input_buffer.len();

        // 点 jiao 选「叫」：回到整句，不跳到句首的 ta；首选是保留了「叫」的整句
        let action = pick_on_syllable(&mut session, 4, "叫");
        assert!(matches!(action, KeyAction::EatAndUpdateUi(_)));
        let vm = session.build_view_model();
        assert_eq!(vm.active_syllable_index, None, "选完字不自动选中别的音节");
        assert!(vm.composed_full_sentence.contains('叫'), "{}", vm.composed_full_sentence);
        assert_eq!(session.current_candidates[0].consumed_len, n, "首选是整句");
        assert!(session.current_candidates[0].text.contains('叫'));
        assert!(vm.full_sentence_parts.iter().any(|(text, pinned)| *pinned && text.contains('叫')));

        // 再点 jiao、按退格：撤销那里的选字，光标留在 jiao 上，拼音不变
        session.click_pinyin_syllable(4, None);
        let action = session.process_key(VirtualKey::Backspace);
        assert!(matches!(action, KeyAction::EatAndUpdateUi(_)));
        assert!(session.pinned_segments.is_empty(), "{:?}", session.pinned_segments);
        assert_eq!(session.input_buffer, "tademingzijiaoyangjiaye");
        assert_eq!(session.active_syllable_index(), Some(4));

        // 点着没选定的音节（yang）按退格：从被选中的 yang 末尾字母 g 开始删除，不误删前一个音节 jiao 的 o
        session.click_pinyin_syllable(5, None);
        session.process_key(VirtualKey::Backspace);
        assert_eq!(session.input_buffer, "tademingzijiaoyanjiaye");
        assert_eq!(session.build_view_model().edited_byte_range, Some((14, 17)));
    }

    #[test]
    fn test_touch_backspace_on_tapped_syllable_deletes_within_that_syllable_and_snapshot_restores() {
        let mut session = new_test_session();
        session.touch_syllable_editing = true;

        // 1. 选中 men 按退格：依次删 n -> e -> m（不删前面 ta 的 a，也不撤销前面 ta 的选定字），中间重输继续标蓝
        type_str(&mut session, "nihaotamenzaizheli");
        pick_on_syllable(&mut session, 2, "她"); // 锁定 ta (5..7) -> 「她」
        session.click_pinyin_syllable(3, None); // 选中 men (7..10)
        assert_eq!(session.last_syllable_spans[3].code_key, "men");

        // 第 1 次退格：删掉 men 末尾的 n -> me，且前面的「她」锁定不受影响
        session.process_key(VirtualKey::Backspace);
        assert_eq!(session.input_buffer, "nihaotamezaizheli");
        assert_eq!(session.pinned_segments.get(&5).map(|(_, t)| t.as_str()), Some("她"));
        assert_eq!(session.build_view_model().edited_byte_range, Some((7, 9)));

        // 在 me 后接输 i -> mei，保持蓝色改写区间 (7, 10)
        type_str(&mut session, "i");
        assert_eq!(session.input_buffer, "nihaotameizaizheli");
        assert_eq!(session.build_view_model().edited_byte_range, Some((7, 10)));

        // 连按 3 次退格把 mei 删空 -> nihaotazaizheli，改写区间为空（None），「她」仍在
        for _ in 0..3 {
            session.process_key(VirtualKey::Backspace);
        }
        assert_eq!(session.input_buffer, "nihaotazaizheli");
        assert_eq!(session.build_view_model().edited_byte_range, None);
        assert_eq!(session.pinned_segments.get(&5).map(|(_, t)| t.as_str()), Some("她"));

        // 2. 快照导出与恢复：保留拼音缓冲、已选定词块、点选/改写高亮状态；
        //    快照会落盘，不带光标前的上文（隐私），恢复前由宿主按当前输入框设置上文
        session.set_context_before_cursor("前文内容");
        type_str(&mut session, "men");
        assert_eq!(session.build_view_model().edited_byte_range, Some((7, 10)));
        let snap = session.composition_snapshot().expect("正在输入时应有快照");
        assert_eq!(snap.host_context, None, "快照不应带上文");

        let mut restored = new_test_session();
        restored.touch_syllable_editing = true;
        restored.set_context_before_cursor("新输入框的上文");
        let vm = restored.restore_composition_snapshot(snap).expect("快照应当成功恢复");
        assert_eq!(restored.input_buffer, "nihaotamenzaizheli");
        assert_eq!(restored.context_before_cursor(), "新输入框的上文");
        assert_eq!(vm.edited_byte_range, Some((7, 10)));
        assert!(vm.composed_full_sentence.contains('她'));
    }

    #[test]
    fn test_touch_pick_reaching_the_end_commits_when_everything_is_chosen() {
        let mut session = new_test_session();
        session.touch_syllable_editing = true;
        type_str(&mut session, "nihao");
        // 先选前面的音节：回到整句，不上屏
        let first = pick_on_syllable(&mut session, 0, "你");
        assert!(matches!(first, KeyAction::EatAndUpdateUi(_)));
        assert_eq!(session.active_syllable_index(), None);
        // 再选最后一个音节：选到句尾、整句都选定了，直接上屏
        let last = pick_on_syllable(&mut session, 1, "好");
        assert!(
            matches!(&last, KeyAction::EatAndCommit { committed_text, .. } if committed_text == "你好"),
            "{last:?}"
        );
    }

    #[test]
    fn test_touch_typing_on_tapped_syllable_overwrites_that_syllable() {
        let mut session = new_test_session();
        session.touch_syllable_editing = true;

        // 1. 句中改写：把 mei 输错成 nei（zhong guo nei you e u v），点选 nei 后输入 mei，
        //    nei 被删除并在原处改写为 mei（zhong guo mei you e u v）
        type_str(&mut session, "zhongguoneiyoueuv");
        assert_eq!(session.last_syllable_spans[2].code_key, "nei");
        session.click_pinyin_syllable(2, None);
        assert_eq!(session.active_syllable_index(), Some(2));
        type_str(&mut session, "mei");
        assert_eq!(session.input_buffer, "zhongguomeiyoueuv");
        let codes: Vec<&str> = session
            .last_syllable_spans
            .iter()
            .map(|s| s.code_key.as_str())
            .collect();
        assert_eq!(codes[..4], ["zhong", "guo", "mei", "you"]);
        let vm = session.build_view_model();
        assert_eq!(vm.active_syllable_index, None, "改写完成后回到整句候选");
        assert_eq!(vm.edited_byte_range, Some((8, 11)), "改写区间精确对应 mei 的字节范围");
        assert!(
            vm.composed_full_sentence.starts_with("中国没有"),
            "整句应以『中国没有』开头，实际: {}",
            vm.composed_full_sentence
        );
        assert!(
            vm.visible_candidates[0].text.starts_with("中国没有"),
            "第 1 候选应为修正后的整句，实际: {:?}",
            vm.visible_candidates[0].text
        );
        session.cancel_composition();

        // 1b. 单音节改写为多音节（nihaowozaizheli 点选 wo 改写为 tamen）：
        //     edited_byte_range 覆盖 ta 与 men 两个音节，退格/重输动态伸缩，再点 ta 可进入该处选词
        type_str(&mut session, "nihaowozaizheli");
        session.click_pinyin_syllable(2, None);
        assert_eq!(session.build_view_model().edited_byte_range, None);
        type_str(&mut session, "tamen");
        assert_eq!(session.input_buffer, "nihaotamenzaizheli");
        let vm_multi = session.build_view_model();
        assert_eq!(vm_multi.active_syllable_index, None);
        assert_eq!(vm_multi.edited_byte_range, Some((5, 10)));
        assert_eq!(vm_multi.composed_full_sentence, "你好他们在这里");
        assert_eq!(vm_multi.syllable_spans[2].code_key, "ta");
        assert_eq!(vm_multi.syllable_spans[2].text, "他");
        assert_eq!(vm_multi.syllable_spans[3].code_key, "men");
        assert_eq!(vm_multi.syllable_spans[3].text, "们");

        // 退格删掉 n -> edited_byte_range 缩为 (5, 9)；删空改写区后为 None，接着重输仍继续标蓝
        session.process_key(VirtualKey::Backspace);
        assert_eq!(session.build_view_model().edited_byte_range, Some((5, 9)));
        for _ in 0..4 {
            session.process_key(VirtualKey::Backspace);
        }
        assert_eq!(session.input_buffer, "nihaozaizheli");
        assert_eq!(session.build_view_model().edited_byte_range, None);
        type_str(&mut session, "tamen");
        assert_eq!(session.build_view_model().edited_byte_range, Some((5, 10)));

        // 再点改写出来的 ta（index 2）：清除改写区间，进入 ta 处的候选词选择（如选「她们」）
        session.click_pinyin_syllable(2, None);
        let vm_tap_edited = session.build_view_model();
        assert_eq!(vm_tap_edited.edited_byte_range, None);
        assert_eq!(vm_tap_edited.active_syllable_index, Some(2));
        session.cancel_composition();

        // 2. 句首与句尾音节改写，且长度可长可短
        type_str(&mut session, "neiyou");
        session.click_pinyin_syllable(0, None);
        type_str(&mut session, "mei");
        assert_eq!(session.input_buffer, "meiyou");
        assert_eq!(session.build_view_model().edited_byte_range, Some((0, 3)));
        assert_eq!(session.build_view_model().visible_candidates[0].text, "没有");
        session.cancel_composition();

        type_str(&mut session, "nihaowo");
        session.click_pinyin_syllable(2, None);
        type_str(&mut session, "tamen");
        assert_eq!(session.input_buffer, "nihaotamen");
        assert_eq!(session.active_syllable_index(), None);
        assert_eq!(session.build_view_model().edited_byte_range, Some((5, 10)));
        session.cancel_composition();

        // 3. 前后已有选定词块时改写中间音节：前后选定均保持正确偏移，且候选仍为整句（不跳回句首音节）
        type_str(&mut session, "tademingzineiyangjiaye");
        pick_on_syllable(&mut session, 0, "她");
        pick_on_syllable(&mut session, 5, "杨");
        // 点选中间输错的 nei (index 4) 改写为 jiao（长度从 3 字节变为 4 字节）
        session.click_pinyin_syllable(4, None);
        type_str(&mut session, "jiao");
        assert_eq!(session.input_buffer, "tademingzijiaoyangjiaye");
        let vm_pinned = session.build_view_model();
        assert_eq!(vm_pinned.active_syllable_index, None);
        assert!(
            vm_pinned.composed_full_sentence.starts_with("她")
                && vm_pinned.composed_full_sentence.contains('杨'),
            "前后锁定的『她』与『杨』均应保留，实际: {}",
            vm_pinned.composed_full_sentence
        );
        session.cancel_composition();

        // 4. 点选一个已选定的音节直接输入新拼音：自动解除该音节的锁定并改写拼音
        type_str(&mut session, "nihao");
        pick_on_syllable(&mut session, 1, "号");
        session.click_pinyin_syllable(1, None);
        type_str(&mut session, "ma");
        assert_eq!(session.input_buffer, "nima");
        assert!(session.pinned_segments.is_empty());
        session.cancel_composition();

        // 5. 未开启触屏模式（桌面版）：点击音节后敲字母照旧在光标处插入，不删除原音节
        let mut desktop = new_test_session();
        type_str(&mut desktop, "nihao");
        desktop.click_pinyin_syllable(1, None);
        type_str(&mut desktop, "m");
        assert_eq!(desktop.input_buffer, "nimhao");
    }

    #[test]
    fn test_keyboard_pick_on_a_syllable_still_moves_to_the_first_unchosen_one() {
        // 不开触屏模式（Windows 版）：在句中音节上选完字，光标照旧跳到前面第一个没选的音节
        let mut session = new_test_session();
        type_str(&mut session, "tademingzijiaoyangjiaye");
        pick_on_syllable(&mut session, 4, "叫");
        assert_eq!(session.active_syllable_index(), Some(0));
    }

    #[test]
    fn test_emoji_candidates_follow_words_and_commit_without_learning() {
        // 默认关闭：Windows 版的候选不变
        let mut session = new_test_session();
        type_str(&mut session, "mao");
        assert!(session.current_candidates.iter().all(|c| c.tag != emoji::EMOJI_TAG));
        session.cancel_composition();

        session.emoji_candidates_enabled = true;
        type_str(&mut session, "mao");
        let texts: Vec<String> = session.current_candidates.iter().map(|c| c.text.clone()).collect();
        let cat = texts.iter().position(|t| t == "猫").expect("候选里应有「猫」");
        assert_eq!(session.current_candidates[cat + 1].text, "🐈", "{texts:?}");
        assert_eq!(session.current_candidates[cat + 1].tag, emoji::EMOJI_TAG);
        assert_ne!(session.current_candidates[0].tag, emoji::EMOJI_TAG, "首选永远是词");

        // 选中表情：只上屏表情，个人词库里没有它
        let action = session.select_candidate(cat + 1);
        match action {
            KeyAction::EatAndCommit { committed_text, .. } => assert_eq!(committed_text, "🐈"),
            other => panic!("应上屏表情：{other:?}"),
        }
        assert!(!session.is_composing());
        assert_eq!(session.core.user_dict.user_boost("mao", "🐈"), 0.0);
        assert_eq!(session.core.user_dict.explicit_choice_count("mao", "🐈"), 0);

        // 空格照常上屏首选的词
        type_str(&mut session, "mao");
        let top = session.current_candidates[0].text.clone();
        match session.process_key(VirtualKey::Space) {
            KeyAction::EatAndCommit { committed_text, .. } => assert_eq!(committed_text, top),
            other => panic!("空格应上屏首选：{other:?}"),
        }

        // 句中逐段选词时（有固定的词块）不插表情
        type_str(&mut session, "maoyi");
        session.pinned_segments.insert(0, (3, "贸".to_string()));
        session.recompute_candidates();
        assert!(session.current_candidates.iter().all(|c| c.tag != emoji::EMOJI_TAG));
    }

    #[test]
    fn test_is_composing_and_cancel_composition() {
        let mut session = new_test_session();
        assert!(!session.is_composing());
        type_str(&mut session, "nihao");
        assert!(session.is_composing());
        assert!(!session.current_candidates.is_empty());
        session.process_key(VirtualKey::Left);
        session.pending_ghost_text = Some("x".to_string());

        session.cancel_composition();
        assert!(!session.is_composing());
        assert!(session.input_buffer.is_empty());
        assert!(session.current_candidates.is_empty());
        assert_eq!(session.cursor_pos, 0);
        assert!(!session.cursor_syllable_mode);
        assert!(session.pinned_segments.is_empty());
        assert!(session.pending_ghost_text.is_none());
        assert!(!session.build_view_model().visible);
        // 取消后可以立即开始新的组合，且不上屏任何东西
        assert!(session.committed_history.is_empty());
        type_str(&mut session, "wo");
        assert!(session.is_composing());
        // 无组合时取消是幂等的
        session.cancel_composition();
        session.cancel_composition();
        assert!(!session.is_composing());
    }

    #[test]
    fn test_set_scene_directly() {
        let mut session = new_test_session();
        assert_eq!(session.active_scene, AppScene::General);
        session.committed_history = "上文".to_string();
        session.set_scene(AppScene::Chat);
        assert_eq!(session.active_scene, AppScene::Chat);
        // 与 on_foreground_process_changed 不同：不清空上文
        assert_eq!(session.committed_history, "上文");

        // 组合中设置场景会立即重算并反映在视图上
        type_str(&mut session, "nihao");
        session.set_scene(AppScene::CodeEditor);
        assert_eq!(session.active_scene, AppScene::CodeEditor);
        let vm = session.build_view_model();
        assert_eq!(vm.active_scene_label, AppScene::CodeEditor.label());
        assert!(!vm.visible_candidates.is_empty());
    }

    #[test]
    fn test_set_page_size_repaginates() {
        let mut session = new_test_session();
        type_str(&mut session, "shi");
        assert_eq!(session.build_view_model().page_size, 5);
        assert!(session.current_candidates.len() > 12, "shi 应有足够多的候选");

        session.set_page_size(9);
        let vm = session.build_view_model();
        assert_eq!(vm.page_size, 9);
        assert_eq!(vm.visible_candidates.len(), 9);
        assert_eq!(vm.visible_candidates[0].text, session.current_candidates[0].text);

        // 翻到第 2 页后改页大小：高亮的候选保持不变
        session.process_key(VirtualKey::PageDown);
        session.process_key(VirtualKey::Down);
        let before = {
            let vm = session.build_view_model();
            vm.visible_candidates[vm.selected_candidate_index].text.clone()
        };
        session.set_page_size(4);
        let vm = session.build_view_model();
        assert_eq!(vm.page_size, 4);
        assert_eq!(
            vm.visible_candidates[vm.selected_candidate_index].text,
            before
        );

        // 0 被夹到 1，不会除零
        session.set_page_size(0);
        assert_eq!(session.page_size, 1);
        assert_eq!(session.build_view_model().visible_candidates.len(), 1);
        session.process_key(VirtualKey::PageDown);
        session.process_key(VirtualKey::Down);
    }

    #[test]
    fn test_select_visible_candidate_and_global_index() {
        let mut session = new_test_session();

        // 无组合：放行
        assert_eq!(session.select_visible_candidate(0), KeyAction::PassThrough);
        assert_eq!(session.select_candidate(0), KeyAction::PassThrough);

        // 当前页第 0 项与空格首选等价
        type_str(&mut session, "ni");
        let first = session.current_candidates[0].text.clone();
        match session.select_visible_candidate(0) {
            KeyAction::EatAndCommit { committed_text, .. } => assert_eq!(committed_text, first),
            other => panic!("expected commit, got {other:?}"),
        }
        assert!(!session.is_composing());

        // 页内下标越界：只刷新视图，组合保持
        type_str(&mut session, "ni");
        let n_vis = session.build_view_model().visible_candidates.len();
        assert!(matches!(
            session.select_visible_candidate(n_vis),
            KeyAction::EatAndUpdateUi(_)
        ));
        assert!(session.is_composing());
        // 全局下标越界同样如此
        let total = session.current_candidates.len();
        assert!(matches!(
            session.select_candidate(total),
            KeyAction::EatAndUpdateUi(_)
        ));
        assert!(session.is_composing());

        // 翻到第 2 页，页内下标 1 对应全局下标 page_size + 1，与数字键 2 一致
        session.process_key(VirtualKey::PageDown);
        let expect = session.current_candidates[session.page_size + 1].text.clone();
        let mut by_digit = new_test_session();
        type_str(&mut by_digit, "ni");
        by_digit.process_key(VirtualKey::PageDown);
        let digit_act = by_digit.process_key(VirtualKey::Digit(2));
        let visible_act = session.select_visible_candidate(1);
        assert_eq!(visible_act, digit_act);
        match visible_act {
            KeyAction::EatAndCommit { committed_text, .. } => assert_eq!(committed_text, expect),
            other => panic!("expected commit, got {other:?}"),
        }

        // 全局下标直接选第 7 项（跨页），与按页内下标选结果一致
        let mut g = new_test_session();
        type_str(&mut g, "ni");
        let expect7 = g.current_candidates[7].text.clone();
        match g.select_candidate(7) {
            KeyAction::EatAndCommit { committed_text, .. } => assert_eq!(committed_text, expect7),
            other => panic!("expected commit, got {other:?}"),
        }

        // 页大小大于 9 时，数字键够不到的页内候选可以用下标选到
        let mut big = new_test_session();
        type_str(&mut big, "shi");
        big.set_page_size(12);
        let expect10 = big.current_candidates[10].text.clone();
        match big.select_visible_candidate(10) {
            KeyAction::EatAndCommit { committed_text, .. } => assert_eq!(committed_text, expect10),
            other => panic!("expected commit, got {other:?}"),
        }
    }

    #[test]
    fn test_select_candidate_partial_pins_segment_like_digit_key() {
        // 选定局部词块（句中某段）时与数字键一样只锁定该词块，组合继续
        let mut a = new_test_session();
        let mut b = new_test_session();
        type_str(&mut a, "wolaiceshiyixia");
        type_str(&mut b, "wolaiceshiyixia");
        let act_a = a.process_key(VirtualKey::Digit(2));
        let act_b = b.select_visible_candidate(1);
        assert_eq!(act_a, act_b);
        assert_eq!(a.pinned_segments, b.pinned_segments);
        assert_eq!(a.input_buffer, b.input_buffer);
    }

    #[test]
    fn test_host_context_replaces_committed_history() {
        // 1. 路由：上屏历史为 A、宿主上文为 B 时，行为与「上屏历史为 B」完全一致
        let mut with_history = new_test_session();
        with_history.committed_history = "我在用".to_string();
        let mut with_host = new_test_session();
        with_host.committed_history = "完全无关的历史".to_string();
        with_host.set_context_before_cursor("我在用");
        assert_eq!(with_host.context_before_cursor(), "我在用");
        for inp in ["wozaiyongrust", "gongzuo", "xianzaizaiyanjiuyixia"] {
            type_str(&mut with_history, inp);
            type_str(&mut with_host, inp);
            assert_eq!(
                with_history.current_candidates, with_host.current_candidates,
                "input {inp}"
            );
            with_history.cancel_composition();
            with_host.cancel_composition();
        }

        // 2. Ghost Text 用的也是宿主上文：上屏历史里是「傅里」，宿主说前文是别的 -> 没有联想；
        //    宿主说前文是「傅里」 -> 选「叶」后联想出「级数展开」
        let commit_ye = |s: &mut KeySession| -> KeyAction {
            type_str(s, "ye");
            let pos = s
                .current_candidates
                .iter()
                .position(|c| c.text == "叶")
                .expect("ye 候选应包含 叶");
            s.select_candidate(pos)
        };
        let mut other = new_test_session();
        other.committed_history = "傅里".to_string();
        other.set_context_before_cursor("今天天气不错");
        match commit_ye(&mut other) {
            KeyAction::EatAndCommit { ghost_text, .. } => assert!(ghost_text.is_none()),
            act => panic!("expected commit, got {act:?}"),
        }
        let mut fourier = new_test_session();
        fourier.set_context_before_cursor("傅里");
        match commit_ye(&mut fourier) {
            KeyAction::EatAndCommit { ghost_text, .. } => {
                assert_eq!(ghost_text.as_deref(), Some("级数展开"))
            }
            act => panic!("expected commit, got {act:?}"),
        }
        // 上屏的文字同步追加到宿主上文，直到宿主再次刷新
        assert_eq!(fourier.context_before_cursor(), "傅里叶");
        // 会话自己的历史也照常记录（Windows 路径不受影响）
        assert_eq!(fourier.committed_history, "叶");

        // 3. 空串也算「提供了」：不回退到上屏历史
        let mut empty = new_test_session();
        empty.committed_history = "傅里".to_string();
        empty.set_context_before_cursor("");
        assert_eq!(empty.context_before_cursor(), "");
        match commit_ye(&mut empty) {
            KeyAction::EatAndCommit { ghost_text, .. } => assert!(ghost_text.is_none()),
            act => panic!("expected commit, got {act:?}"),
        }

        // 4. 过长的上文只保留末尾 64 个字符
        let long: String = "字".repeat(100) + "尾";
        let mut s = new_test_session();
        s.set_context_before_cursor(&long);
        assert_eq!(s.context_before_cursor().chars().count(), 64);
        assert!(s.context_before_cursor().ends_with('尾'));

        // 5. 清除后回到上屏历史；焦点应用切换同样清除宿主上文
        s.committed_history = "历史".to_string();
        s.clear_context_before_cursor();
        assert_eq!(s.context_before_cursor(), "历史");
        s.set_context_before_cursor("宿主");
        s.on_foreground_process_changed("Code.exe");
        assert_eq!(s.context_before_cursor(), "");
    }

    #[test]
    fn test_context_memory_remembers_an_explicit_override_for_that_context_only() {
        let correct_in = |s: &mut KeySession, context: &str, pinyin: &str, want: &str| -> usize {
            s.set_context_before_cursor(context);
            type_str(s, pinyin);
            let pos = s
                .current_candidates
                .iter()
                .position(|c| c.text == want)
                .unwrap_or_else(|| panic!("{pinyin} 的候选应包含 {want}"));
            match s.select_candidate(pos) {
                KeyAction::EatAndCommit { committed_text, .. } => assert_eq!(committed_text, want),
                act => panic!("expected commit, got {act:?}"),
            }
            pos
        };
        let top_in = |s: &mut KeySession, context: &str, pinyin: &str| -> Candidate {
            s.set_context_before_cursor(context);
            type_str(s, pinyin);
            let top = s.current_candidates[0].clone();
            s.cancel_composition();
            top
        };

        // 默认关闭（Windows 版行为不变）：改选只形成上文无关的个人记忆
        let mut off = new_test_session();
        assert!(!off.context_memory_enabled);
        let pos = correct_in(&mut off, "我对天发誓这是我的", "shiyan", "誓言");
        assert!(pos > 0, "「誓言」本来不是首选");
        assert!(off.core.user_dict.context_choices.is_empty());
        assert!(!top_in(&mut off, "我对天发誓这是我的", "shiyan").tag.contains("上文"));

        // 打开之后：同样的上文末尾直接把它排到首位，标签是 [记忆·上文]
        let mut on = new_test_session();
        on.context_memory_enabled = true;
        correct_in(&mut on, "我对天发誓这是我的", "shiyan", "誓言");
        assert_eq!(
            on.core.user_dict.context_choice("我对天发誓这是我的", "shiyan"),
            Some("誓言")
        );
        let same = top_in(&mut on, "我对天发誓这是我的", "shiyan");
        assert_eq!(same.text, "誓言");
        assert_eq!(same.tag, "[记忆·上文]");
        // 末尾 3 个字符相同的另一句话也算
        assert_eq!(top_in(&mut on, "这是我的", "shiyan").tag, "[记忆·上文]");

        // 在另一段上文里把同一串拼音改选成别的词：两段上文各记各的
        correct_in(&mut on, "今天化学课我们做了一个", "shiyan", "实验");
        let chem = top_in(&mut on, "今天化学课我们做了一个", "shiyan");
        assert_eq!(chem.text, "实验");
        assert_eq!(chem.tag, "[记忆·上文]");
        let oath = top_in(&mut on, "我对天发誓这是我的", "shiyan");
        assert_eq!(oath.text, "誓言");
        assert_eq!(oath.tag, "[记忆·上文]");
        // 没见过的上文不受这两条记录影响（首选由上文无关的个人记忆和词频决定）
        let elsewhere = top_in(&mut on, "这个结论还需要通过", "shiyan");
        assert_ne!(elsewhere.tag, "[记忆·上文]");

        // 用空格接受首选不会新增记录；首选就是记住的词时也不会
        let before = on.core.user_dict.context_choices.len();
        on.set_context_before_cursor("这个结论还需要通过");
        type_str(&mut on, "shiyan");
        assert!(matches!(on.process_key(VirtualKey::Space), KeyAction::EatAndCommit { .. }));
        on.set_context_before_cursor("我对天发誓这是我的");
        type_str(&mut on, "shiyan");
        assert!(matches!(on.process_key(VirtualKey::Space), KeyAction::EatAndCommit { .. }));
        assert_eq!(on.core.user_dict.context_choices.len(), before);

        // 上文不足 2 个字符：不记
        let mut short = new_test_session();
        short.context_memory_enabled = true;
        correct_in(&mut short, "我", "shiyan", "誓言");
        assert!(short.core.user_dict.context_choices.is_empty());
    }

    /// 在 `context` 后面敲 `keys`，把整句 `want` 定下来：在候选里就直接点；不在就从左到右，每次点能接上的最长一段
    fn settle_on(s: &mut KeySession, context: &str, keys: &str, want: &str) {
        s.set_context_before_cursor(context);
        type_str(s, keys);
        let mut rest = want.to_string();
        while s.is_composing() {
            let whole = s.current_candidates.iter().position(|c| c.text == want && c.consumed_len == keys.len());
            let next = whole.or_else(|| {
                (0..s.current_candidates.len())
                    .filter(|&i| rest.starts_with(&s.current_candidates[i].text))
                    .max_by_key(|&i| s.current_candidates[i].text.len())
            });
            let index = next.unwrap_or_else(|| panic!("「{want}」还差「{rest}」，候选里没有能接上的"));
            rest = rest.trim_start_matches(&s.current_candidates[index].text).to_string();
            s.select_candidate(index);
        }
        assert!(s.committed_history.ends_with(want), "上屏的是 {}", s.committed_history);
    }

    /// 在 `context` 后面敲 `keys` 时的首选：文字和标签
    fn top_after(s: &mut KeySession, context: &str, keys: &str) -> (String, String) {
        s.set_context_before_cursor(context);
        type_str(s, keys);
        let top = s.current_candidates[0].clone();
        s.cancel_composition();
        (top.text, top.tag)
    }

    #[test]
    fn test_a_corrected_sentence_comes_first_the_next_time() {
        for (t9, keys) in [(false, "womenxiacizaitaolunshiyan"), (true, "9663694224924826586744926")] {
            let mut s = new_test_session();
            s.t9_mode = t9;
            s.context_memory_enabled = true;
            let shown = top_after(&mut s, "", keys).0;
            // 点选列表里的另一句
            type_str(&mut s, keys);
            let picked = s
                .current_candidates
                .iter()
                .find(|c| c.consumed_len == keys.len() && c.text != shown && c.text.chars().count() >= 7)
                .unwrap_or_else(|| panic!("候选里应有另一个整句"))
                .text
                .clone();
            s.cancel_composition();
            settle_on(&mut s, "", keys, &picked);
            let remembered = (picked.clone(), "[记忆·整句]".to_string());
            assert_eq!(top_after(&mut s, "", keys), remembered);
            // 换了上文也记得（这里没有装模型）；敲的键不同就不算
            assert_eq!(top_after(&mut s, "你说得对，", keys), remembered);
            assert_ne!(top_after(&mut s, "", &keys[..keys.len() - 1]).1, "[记忆·整句]");

            // 一段段拼出列表里没有的一句：以后也排在首位，而且只算一次改动
            let pieced = "我们下次再讨论誓言";
            type_str(&mut s, keys);
            assert!(s.current_candidates.iter().all(|c| c.text != pieced), "这一句要靠拼");
            s.cancel_composition();
            settle_on(&mut s, "", keys, pieced);
            assert_eq!(top_after(&mut s, "", keys), (pieced.to_string(), "[记忆·整句]".to_string()));
            assert_eq!(s.core.user_dict.sentence_choices.len(), 1);
            assert_eq!(s.core.user_dict.sentence_choice(keys).unwrap().count, 1);
            // 长句不进词表
            assert!(s.core.user_dict.records.values().all(|r| r.text != pieced));

            // 按空格接受它不算又改了一次；同样的上文另有记录时，以那条为准
            type_str(&mut s, keys);
            assert!(matches!(s.process_key(VirtualKey::Space), KeyAction::EatAndCommit { .. }));
            assert_eq!(s.core.user_dict.sentence_choice(keys).unwrap().count, 1);
            settle_on(&mut s, "你说得对，", keys, &picked);
            settle_on(&mut s, "", keys, pieced);
            assert_eq!(top_after(&mut s, "你说得对，", keys), (picked.clone(), "[记忆·上文]".to_string()));
            assert_eq!(top_after(&mut s, "", keys).0, pieced);

            // 关掉之后不用、也不记
            s.context_memory_enabled = false;
            assert_ne!(top_after(&mut s, "", keys).1, "[记忆·整句]");
            settle_on(&mut s, "", keys, &picked);
            assert_eq!(s.core.user_dict.sentence_choice(keys).unwrap().text, pieced);
        }
    }

    #[test]
    fn test_a_sentence_corrected_by_tapping_a_syllable_is_remembered() {
        let keys = "tademingzijiaoyangjiaye";
        for by_space in [false, true] {
            let mut s = new_test_session();
            s.touch_syllable_editing = true;
            s.context_memory_enabled = true;
            assert_ne!(top_after(&mut s, "", keys).1, "[记忆·整句]");
            // 点中间的 jiao 改成「叫」，回到整句后按空格，或者点首选
            type_str(&mut s, keys);
            pick_on_syllable(&mut s, 4, "叫");
            let wanted = s.current_candidates[0].text.clone();
            let action = if by_space { s.process_key(VirtualKey::Space) } else { s.select_candidate(0) };
            assert!(matches!(&action, KeyAction::EatAndCommit { committed_text, .. } if *committed_text == wanted));
            assert_eq!(top_after(&mut s, "", keys), (wanted, "[记忆·整句]".to_string()));
        }
    }

    #[test]
    fn test_a_corrected_sentence_does_not_override_locked_syllables() {
        let mut s = new_test_session();
        s.t9_mode = true;
        s.context_memory_enabled = true;
        let keys = "9663694224924826586744926";
        settle_on(&mut s, "", keys, "我们下次再讨论誓言");
        type_str(&mut s, keys);
        assert_eq!(s.current_candidates[0].text, "我们下次再讨论誓言");
        // 用户把第一个音节锁定成 yo：改过的整句读音对不上，不能再出现
        s.t9_locked_syllables.insert(0, (2, "yo".to_string()));
        s.recompute_candidates();
        assert!(s.current_candidates.iter().all(|c| c.text != "我们下次再讨论誓言"));
    }

    #[test]
    fn test_the_model_weighs_a_corrected_sentence_against_the_context() {
        let keys = "womenxiacizaitaolunshiyan";
        let pieced = "我们下次再讨论誓言";
        // 改过一次的整句相当于 4.9 nat：模型只高 3 nat 时保持不变，高 8 nat（上文明确支持另一句）时让模型换掉
        for (lead, kept) in [(3.0, true), (8.0, false)] {
            let mut s = new_test_session();
            s.context_memory_enabled = true;
            settle_on(&mut s, "", keys, pieced);
            let scorer = std::sync::Arc::new(PreferSecond::leading_by(lead));
            type_with_scorer(&mut s, &scorer, keys);
            let pools = scorer.pools.lock().unwrap().clone();
            assert!(pools.iter().any(|p| p[0] == pieced), "整句应当交给打分器一起裁决: {pools:?}");
            assert_eq!(s.current_candidates[0].text == pieced, kept, "领先 {lead} nat：{}", s.current_candidates[0].text);
            assert!(s.current_candidates[..2].iter().any(|c| c.text == pieced));
        }
    }

    #[test]
    fn test_a_clear_context_can_change_who_a_corrected_sentence_is_about() {
        /// 假打分器：「他」那句比改过的「她」那句高 `lead` nat，其余很低
        struct PreferHim {
            lead: f64,
        }
        impl ime_ai::CandidateScorer for PreferHim {
            fn model_id(&self) -> String {
                "prefer-him".to_string()
            }
            fn score(&self, _context: &str, candidates: &[String]) -> Result<Vec<f64>, ime_ai::ScoreError> {
                let score = |c: &String| match c.as_str() {
                    "他今天没来上班" => -4.0,
                    "她今天没来上班" => -4.0 - self.lead,
                    _ => -20.0,
                };
                Ok(candidates.iter().map(score).collect())
            }
            fn cancel(&self) {}
        }
        let keys = "tajintianmeilaishangban";
        for (lead, kept) in [(1.5, true), (4.5, false)] {
            let mut s = new_test_session();
            s.context_memory_enabled = true;
            settle_on(&mut s, "", keys, "她今天没来上班");
            s.ai.set_candidate_scorer(Some(std::sync::Arc::new(PreferHim { lead })));
            s.ai.cloud_client.config.enabled = true;
            s.set_context_before_cursor("王先生生病了，");
            type_str(&mut s, keys);
            assert_eq!(s.current_candidates[0].text, "她今天没来上班", "模型的结果到来之前，先显示改过的那句");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while s.ai.inprocess_result_pending() {
                assert!(std::time::Instant::now() < deadline, "打分一直没有结束");
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            s.refresh_candidates();
            let first = s.current_candidates[0].text.as_str();
            assert_eq!(first, if kept { "她今天没来上班" } else { "他今天没来上班" }, "领先 {lead} nat");
        }
    }

    #[test]
    fn test_user_dict_is_written_once_when_the_composition_ends() {
        use ime_core::UserDict;
        use std::time::Duration;
        let dir = std::env::temp_dir().join(format!("ime_session_udict_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("user_dict.json");
        let wait = Duration::from_secs(5);

        let mut session = new_test_session();
        session.core.enable_persistence(path.clone());

        // 句中选定一个词：这一步就学了东西，但输入还没结束，不取快照、不写盘
        type_str(&mut session, "woxiangqugongyuan");
        session.click_pinyin_syllable(1, None);
        assert!(matches!(session.select_candidate(1), KeyAction::EatAndUpdateUi(_)));
        assert!(!session.core.user_dict.records.is_empty() || !session.core.user_dict.user_bigrams.is_empty());
        session.core.wait_for_user_dict_writes(wait);
        assert!(!path.exists(), "nothing is written in the middle of a composition");

        // 整句上屏（又学了几条搭配）：输入结束，写一次，内容是最新的
        assert!(matches!(session.commit_full_sentence(), KeyAction::EatAndCommit { .. }));
        session.core.wait_for_user_dict_writes(wait);
        let saved = UserDict::load_from_file(&path).expect("written after the commit");
        assert_eq!(saved.records.len(), session.core.user_dict.records.len());
        assert_eq!(saved.user_bigrams.len(), session.core.user_dict.user_bigrams.len());
        assert!(!saved.user_bigrams.is_empty());

        // 学了东西之后取消输入：学到的也要写出去
        type_str(&mut session, "nihaoshijie");
        session.click_pinyin_syllable(2, None);
        assert!(matches!(session.select_candidate(1), KeyAction::EatAndUpdateUi(_)));
        let learned = (session.core.user_dict.records.len(), session.core.user_dict.user_bigrams.len());
        assert_ne!(learned, (saved.records.len(), saved.user_bigrams.len()));
        session.cancel_composition();
        session.core.wait_for_user_dict_writes(wait);
        let saved = UserDict::load_from_file(&path).unwrap();
        assert_eq!((saved.records.len(), saved.user_bigrams.len()), learned);

        // 没学到东西的上屏（回车原样上屏）不写盘
        let before = ime_core::FileStamp::probe(&path).unwrap();
        type_str(&mut session, "abc");
        assert!(matches!(session.process_key(VirtualKey::Enter), KeyAction::EatAndCommit { .. }));
        session.core.wait_for_user_dict_writes(wait);
        assert_eq!(ime_core::FileStamp::probe(&path).unwrap(), before);

        drop(session);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_explicitly_chosen_words_get_a_stronger_prior() {
        let mut s = new_test_session();
        // 空格接受首选：普通强度
        type_str(&mut s, "shiyan");
        let top = s.current_candidates[0].text.clone();
        assert!(matches!(s.process_key(VirtualKey::Space), KeyAction::EatAndCommit { .. }));
        let plain = user_memory(&s.core.user_dict, "shiyan", &top, &[]);
        assert!(plain.boost > 0.0);
        assert!(!plain.explicit);
        assert_eq!(plain.boost, s.core.user_dict.user_boost("shiyan", &top));
        assert_eq!(plain.prior(), plain.boost);

        // 没要首选、点了第二个：这个词的先验乘上倍数（记忆强度本身不变）
        type_str(&mut s, "shiyan");
        let other = s.current_candidates.iter().position(|c| c.text != top && c.consumed_len == 6).unwrap();
        let other_text = s.current_candidates[other].text.clone();
        assert!(matches!(s.select_candidate(other), KeyAction::EatAndCommit { .. }));
        assert_eq!(s.core.user_dict.explicit_choice_count("shiyan", &other_text), 1);
        let chosen = user_memory(&s.core.user_dict, "shiyan", &other_text, &[]);
        assert!(chosen.explicit);
        assert_eq!(chosen.boost, s.core.user_dict.user_boost("shiyan", &other_text));
        assert_eq!(chosen.prior(), chosen.boost * ime_ai::EXPLICIT_CHOICE_PRIOR_FACTOR);
        // 从没用过的词：0
        assert_eq!(user_memory(&s.core.user_dict, "shiyan", "食盐", &[]), UserMemory::default());
    }

    /// 读出某条记录的（记忆强度, 主动改选次数），没有记录时为 None
    fn record_of(s: &KeySession, code: &str, text: &str) -> Option<(f32, u32)> {
        s.core
            .user_dict
            .records
            .get(&format!("{code}\t{text}"))
            .map(|r| (r.dynamic_score, r.explicit_count))
    }

    /// 在当前候选里点选文本为 `text`、覆盖到拼音第 `end` 个字节的那一个
    fn pick(s: &mut KeySession, text: &str, end: usize) -> KeyAction {
        let pos = s
            .current_candidates
            .iter()
            .position(|c| c.text == text && c.segment_spans.last().map_or(c.consumed_len, |sp| sp.end) == end)
            .unwrap_or_else(|| {
                let shown: Vec<&str> = s.current_candidates.iter().map(|c| c.text.as_str()).collect();
                panic!("候选里应有 {text}（到第 {end} 字节），实际 {shown:?}")
            });
        s.select_candidate(pos)
    }

    #[test]
    fn test_only_choices_that_differ_from_what_was_shown_count_as_explicit() {
        // 1. 改了前面的词，再按空格接受后面原来的词：只有改过的词和改过的整句算主动改选
        let mut s = new_test_session();
        type_str(&mut s, "shiyanshibai");
        let (orig_full, alt_prefix, alt_full) = if s.last_full_sentence == "实验失败" {
            ("实验失败", "试验", "试验失败")
        } else {
            assert_eq!(s.last_full_sentence, "试验失败");
            ("试验失败", "实验", "实验失败")
        };
        s.click_pinyin_syllable(0, None);
        assert!(matches!(pick(&mut s, alt_prefix, 6), KeyAction::EatAndUpdateUi(_)));
        assert_eq!(shown_at_pick(&s), orig_full, "锁定时记下原来的整句");
        assert_eq!(s.current_candidates[0].text, "失败");
        match s.process_key(VirtualKey::Space) {
            KeyAction::EatAndCommit { committed_text, .. } => assert_eq!(committed_text, alt_full),
            act => panic!("expected commit, got {act:?}"),
        }
        assert_eq!(record_of(&s, "shiyan", alt_prefix), Some((6.5, 1)));
        assert_eq!(record_of(&s, "shibai", "失败"), Some((2.8, 0)), "失败 只是被接受，与空格上屏相同");
        assert_eq!(record_of(&s, "shiyanshibai", alt_full), Some((6.5, 1)), "整句与原来的不同");
        assert!(s.shown_at_pick.is_empty(), "输入结束后清空");
        assert!(!user_memory(&s.core.user_dict, "shibai", "失败", &[]).explicit);

        // 2. 选了与首选整句相同的前缀「我来」再按空格：上屏的整句就是原来的首选，什么都不算主动改选
        let mut s = new_test_session();
        type_str(&mut s, "wolaiceshi");
        assert_eq!(s.last_full_sentence, "我来测试");
        assert!(matches!(pick(&mut s, "我来", 5), KeyAction::EatAndUpdateUi(_)));
        match s.process_key(VirtualKey::Space) {
            KeyAction::EatAndCommit { committed_text, .. } => assert_eq!(committed_text, "我来测试"),
            act => panic!("expected commit, got {act:?}"),
        }
        for (code, text) in [("wolai", "我来"), ("ceshi", "测试"), ("wolaiceshi", "我来测试")] {
            assert_eq!(record_of(&s, code, text), Some((2.8, 0)), "{code} {text}");
        }

        // 2b. 同上，但选了前缀之后点回整句（iOS 上再点一次当前音节），在整句候选里按空格：同样不算主动改选，
        // 学到的东西却与在整句候选里改选时一样多（整句、相邻词块的搭配、其中的词），只是都不记主动改选
        let mut s = new_test_session();
        type_str(&mut s, "wolaiceshi");
        pick(&mut s, "我来", 5);
        s.return_cursor_to_end();
        assert_eq!(s.active_syllable_index(), None);
        assert_eq!(s.current_candidates[0].text, "我来测试");
        match s.process_key(VirtualKey::Space) {
            KeyAction::EatAndCommit { committed_text, .. } => assert_eq!(committed_text, "我来测试"),
            act => panic!("expected commit, got {act:?}"),
        }
        assert_eq!(record_of(&s, "wolaiceshi", "我来测试"), Some((2.8, 0)), "整句照样记下");
        assert_eq!(record_of(&s, "ceshi", "测试"), Some((2.8, 0)), "其中的词照样记下");
        assert_eq!(s.core.user_dict.bigram_boost("我来", "测试"), 1.6, "相邻词块的搭配照样学");
        // 「我来」选前缀时记过一次，整句上屏时作为其中的词又记一次，两次都不算主动改选
        let (wolai, wolai_explicit) = record_of(&s, "wolai", "我来").unwrap();
        assert!((wolai - 5.6).abs() < 0.01 && wolai_explicit == 0, "{wolai} {wolai_explicit}");
        // 改了字再点回整句按空格：整句与原来的不同，算主动改选
        let mut s = new_test_session();
        type_str(&mut s, "tadeshiyan");
        s.click_pinyin_syllable(0, None);
        pick(&mut s, "她", 2);
        s.return_cursor_to_end();
        assert_eq!(s.current_candidates[0].text, "她的实验");
        assert!(matches!(s.process_key(VirtualKey::Space), KeyAction::EatAndCommit { .. }));
        assert_eq!(record_of(&s, "tadeshiyan", "她的实验"), Some((6.5, 1)));

        // 3. 把「他」改成「她」，再按空格接受余下的「的实验」：只有整句「她的实验」算主动改选
        let mut s = new_test_session();
        type_str(&mut s, "tadeshiyan");
        assert_eq!(s.last_full_sentence, "他的实验");
        s.click_pinyin_syllable(0, None);
        assert!(matches!(pick(&mut s, "她", 2), KeyAction::EatAndUpdateUi(_)));
        assert_eq!(s.current_candidates[0].text, "的实验");
        match s.process_key(VirtualKey::Space) {
            KeyAction::EatAndCommit { committed_text, .. } => assert_eq!(committed_text, "她的实验"),
            act => panic!("expected commit, got {act:?}"),
        }
        assert_eq!(record_of(&s, "deshiyan", "的实验"), Some((2.8, 0)));
        assert_eq!(record_of(&s, "tadeshiyan", "她的实验"), Some((6.5, 1)));

        // 4. 真正的改选（整句候选里点了非首选）照旧算主动改选
        let mut s = new_test_session();
        type_str(&mut s, "shiyan");
        let top = s.current_candidates[0].text.clone();
        let other = s.current_candidates.iter().position(|c| c.text != top && c.consumed_len == 6).unwrap();
        assert!(other > 0);
        let other_text = s.current_candidates[other].text.clone();
        assert!(matches!(s.select_candidate(other), KeyAction::EatAndCommit { .. }));
        assert_eq!(record_of(&s, "shiyan", &other_text), Some((6.5, 1)));
        // 句中把一段改成整句里没有的词，同样算
        let mut s = new_test_session();
        type_str(&mut s, "shiyanshibai");
        s.click_pinyin_syllable(0, None);
        assert!(matches!(pick(&mut s, "饰演", 6), KeyAction::EatAndUpdateUi(_)));
        assert_eq!(record_of(&s, "shiyan", "饰演"), Some((6.5, 1)));
    }

    /// 假打分器：候选池第 1 项比当前首选高 `lead` nat（`default()` 是 1 nat），其余很低；记下每次收到的候选池
    struct PreferSecond {
        lead: f64,
        pools: std::sync::Mutex<Vec<Vec<String>>>,
    }

    impl Default for PreferSecond {
        fn default() -> Self {
            Self::leading_by(1.0)
        }
    }

    impl PreferSecond {
        fn leading_by(lead: f64) -> Self {
            Self { lead, pools: Default::default() }
        }
    }

    impl ime_ai::CandidateScorer for PreferSecond {
        fn model_id(&self) -> String {
            "prefer-second".to_string()
        }

        fn score(&self, _context: &str, candidates: &[String]) -> Result<Vec<f64>, ime_ai::ScoreError> {
            self.pools.lock().unwrap().push(candidates.to_vec());
            let score = |i: usize| match i {
                0 => -4.0 - self.lead,
                1 => -4.0,
                _ => -20.0,
            };
            Ok((0..candidates.len()).map(score).collect())
        }

        fn cancel(&self) {}
    }

    /// 装上假打分器、设好上文后敲 `pinyin`，等打分结束再按结果重排
    fn type_with_scorer(s: &mut KeySession, scorer: &std::sync::Arc<PreferSecond>, pinyin: &str) {
        s.ai.set_candidate_scorer(Some(scorer.clone()));
        s.ai.cloud_client.config.enabled = true;
        s.set_context_before_cursor("我们今天下午在会议上讨论了");
        type_str(s, pinyin);
        wait_for_ai(s);
    }

    /// 等打分结束，再按结果重排
    fn wait_for_ai(s: &mut KeySession) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while s.ai.inprocess_result_pending() {
            assert!(std::time::Instant::now() < deadline, "打分一直没有结束");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        s.refresh_candidates();
    }

    #[test]
    fn test_jianpin_recall_carries_the_memory_of_the_full_pinyin_record() {
        // 用户用全拼主动改选出「文摘集」；之后敲简拼 wzj，解码器把它召回到首位，
        // 但那条记录存在全拼编码 wenzhaiji 下，用键入编码查不到
        let mut s = new_test_session();
        s.core.commit_candidate_ex("wenzhaiji", "文摘集", None, true);
        assert_eq!(s.core.user_dict.user_boost("wzj", "文摘集"), 0.0);
        assert_eq!(user_memory(&s.core.user_dict, "wzj", "文摘集", &[]), UserMemory::default());
        let recalled = s.core.user_dict.jianpin_matches("wzj");
        let memory = user_memory(&s.core.user_dict, "wzj", "文摘集", &recalled);
        assert!(memory.explicit);
        assert!((memory.boost - 6.5).abs() < 0.01, "{memory:?}");

        // 模型只比它高 1 nat：主动改选过的记忆（6.5 × 3 × 0.25 ≈ 4.9 nat）挡得住，首选不变
        let scorer = std::sync::Arc::new(PreferSecond::default());
        type_with_scorer(&mut s, &scorer, "wzj");
        let pools = scorer.pools.lock().unwrap().clone();
        let wzj_pool = pools
            .iter()
            .find(|p| p.first().map(String::as_str) == Some("文摘集"))
            .unwrap_or_else(|| panic!("记忆首选应当交给打分器、以记忆为先验裁决: {pools:?}"));
        assert!(wzj_pool.len() >= 2);
        assert_eq!(s.current_candidates[0].text, "文摘集", "被换成了 {}", wzj_pool[1]);
        s.cancel_composition();

        // 在 wzj 下空格上屏一次之后，键入编码下也有了一条（较弱、不算主动改选的）记录：取两条里先验较强的那条
        let mut s = new_test_session();
        s.core.commit_candidate_ex("wenzhaiji", "文摘集", None, true);
        type_str(&mut s, "wzj");
        assert_eq!(s.current_candidates[0].text, "文摘集");
        assert!(matches!(s.process_key(VirtualKey::Space), KeyAction::EatAndCommit { .. }));
        assert_eq!(record_of(&s, "wzj", "文摘集"), Some((2.8, 0)));
        let recalled = s.core.user_dict.jianpin_matches("wzj");
        let memory = user_memory(&s.core.user_dict, "wzj", "文摘集", &recalled);
        assert!(memory.explicit && memory.boost > 6.0, "{memory:?}");
        let scorer = std::sync::Arc::new(PreferSecond::default());
        type_with_scorer(&mut s, &scorer, "wzj");
        assert!(scorer.pools.lock().unwrap().iter().any(|p| p.first().map(String::as_str) == Some("文摘集")));
        assert_eq!(s.current_candidates[0].text, "文摘集");

        // 对照：没有任何记忆时，同样的打分器把首选换掉（证明上面确实是记忆在起作用）
        let mut fresh = new_test_session();
        let scorer = std::sync::Arc::new(PreferSecond::default());
        type_with_scorer(&mut fresh, &scorer, "wzj");
        let pools = scorer.pools.lock().unwrap().clone();
        let last = pools.last().expect("应当问过打分器");
        assert_eq!(fresh.current_candidates[0].text, last[1]);
    }

    #[test]
    fn test_space_commits_under_the_abbreviation_do_not_hide_the_taught_full_pinyin_record() {
        // 用户用全拼主动改选出「文摘集」（6.5，主动改选 1 次），之后在简拼 wzj 下空格上屏三次（8.4，没有主动改选）。
        // 两条记录推导出的简拼都是 wzj，简拼那条记忆强度更高，每个词只留一条时留下的是它
        let mut s = new_test_session();
        s.core.commit_candidate_ex("wenzhaiji", "文摘集", None, true);
        for _ in 0..3 {
            type_str(&mut s, "wzj");
            assert_eq!(s.current_candidates[0].text, "文摘集");
            assert!(matches!(s.process_key(VirtualKey::Space), KeyAction::EatAndCommit { .. }));
        }
        let (typed, typed_explicit) = record_of(&s, "wzj", "文摘集").unwrap();
        assert!((typed - 8.4).abs() < 0.01 && typed_explicit == 0, "{typed} {typed_explicit}");
        let top = s.core.user_dict.top_jianpin_records("wzj");
        let kept: Vec<&str> = top.iter().filter(|r| r.text == "文摘集").map(|r| r.code_key.as_str()).collect();
        assert_eq!(kept, ["wzj"]);

        // 个人记忆取先验最强的那条：全拼下主动改选的（6.5 × 3 = 19.5），不是简拼下空格上屏的（8.4）
        let recalled = s.core.user_dict.jianpin_matches("wzj");
        let memory = user_memory(&s.core.user_dict, "wzj", "文摘集", &recalled);
        assert!(memory.explicit && (memory.boost - 6.5).abs() < 0.01, "{memory:?}");
        assert!(memory.prior() > 19.0, "{memory:?}");

        // 模型比它高 3 nat：空格上屏的记忆（8.4 × 0.25 = 2.1 nat）挡不住，用户教过的记忆（19.5 × 0.25 ≈ 4.9 nat）挡得住
        let scorer = std::sync::Arc::new(PreferSecond::leading_by(3.0));
        type_with_scorer(&mut s, &scorer, "wzj");
        let pools = scorer.pools.lock().unwrap().clone();
        let wzj_pool = pools
            .iter()
            .find(|p| p.first().map(String::as_str) == Some("文摘集"))
            .unwrap_or_else(|| panic!("记忆首选应当交给打分器、以记忆为先验裁决: {pools:?}"));
        assert!(wzj_pool.len() >= 2);
        assert_eq!(s.current_candidates[0].text, "文摘集", "被换成了 {}", wzj_pool[1]);

        // 对照：只有简拼下空格上屏的记忆时，同样的打分器把首选换掉（证明上面挡住模型的是教过的那条）
        let mut habit = new_test_session();
        for _ in 0..3 {
            habit.core.commit_candidate_ex("wzj", "文摘集", None, false);
        }
        let scorer = std::sync::Arc::new(PreferSecond::leading_by(3.0));
        type_with_scorer(&mut habit, &scorer, "wzj");
        let pools = scorer.pools.lock().unwrap().clone();
        let wzj_pool = pools
            .iter()
            .find(|p| p.first().map(String::as_str) == Some("文摘集"))
            .unwrap_or_else(|| panic!("{pools:?}"));
        assert_eq!(habit.current_candidates[0].text, wzj_pool[1]);
    }

    /// 显示着「我不知道」，逐字接受到只剩最后一个，再按空格：上屏的还是「我不知道」，不是「我不知到」
    #[test]
    fn space_accepts_the_last_character_as_shown() {
        for keys in ["wobuzhidao", "9628944326"] {
            let mut s = new_test_session();
            s.set_t9_mode(keys.starts_with('9'));
            s.touch_syllable_editing = true;
            type_str(&mut s, keys);
            assert_eq!(s.last_full_sentence, "我不知道");
            for (word, end) in [("我", 2), ("不", 4), ("知", 7)] {
                pick(&mut s, word, end);
            }
            assert_eq!(s.current_candidates[0].text, "道");
            let committed = s.process_key(VirtualKey::Space);
            assert_eq!(committed, KeyAction::EatAndCommit { committed_text: "我不知道".into(), ghost_text: None });
        }
    }

    /// 选词时记下的整句（`KeySession::shown_at_pick`）
    fn shown_at_pick(s: &KeySession) -> String {
        s.shown_at_pick.iter().map(|sp| sp.text.as_str()).collect()
    }

    #[test]
    fn what_was_shown_at_a_pick_follows_the_letters() {
        // 接受「我来」以后接着打字：挨着新字母的「试」不算了，前面的照旧；再接受「测试」，补上后来打的
        let mut s = new_test_session();
        type_str(&mut s, "wolaiceshi");
        pick(&mut s, "我来", 5);
        assert_eq!(shown_at_pick(&s), "我来测试");
        type_str(&mut s, "yixia");
        assert!(!s.pinned_segments.is_empty(), "接着输入的拼音追加在后面，「我来」仍然锁定");
        assert_eq!(shown_at_pick(&s), "我来测");
        pick(&mut s, "测试", 10);
        assert_eq!(shown_at_pick(&s), "我来测试一下");
        assert!(!s.picks_changed_text(), "两次都只是接受");
        s.cancel_composition();

        // 选定的字紧挨着新字母，还是只算接受
        type_str(&mut s, "wolai");
        s.click_pinyin_syllable(1, None);
        pick(&mut s, "来", 5);
        type_str(&mut s, "ceshi");
        assert_eq!(s.last_full_sentence, "我来测试");
        assert!(!s.picks_changed_text(), "{:?}", s.shown_at_pick);
        s.cancel_composition();

        // 点中间的音节重打，后面的字不变
        s.touch_syllable_editing = true;
        type_str(&mut s, "tadeshiyan");
        pick_on_syllable(&mut s, 3, "验");
        s.click_pinyin_syllable(1, None);
        type_str(&mut s, "de");
        assert_eq!((s.input_buffer.as_str(), s.last_full_sentence.as_str()), ("tadeshiyan", "他的实验"));
        assert_eq!(shown_at_pick(&s), "他实验");
        assert!(!s.picks_changed_text());
        s.cancel_composition();
        s.touch_syllable_editing = false;

        // 退格先撤销锁定，不删字母；改选过又改回来，也不算改过
        type_str(&mut s, "tadeshiyan");
        for (word, changed) in [("她", true), ("他", false)] {
            s.click_pinyin_syllable(0, None);
            pick(&mut s, word, 2);
            assert_eq!(shown_at_pick(&s), "他的实验", "锁定的地方记的是选之前的字");
            assert_eq!(s.picks_changed_text(), changed, "{word}");
        }
        s.process_key(VirtualKey::Backspace);
        assert!(s.pinned_segments.is_empty());
        assert_eq!(s.input_buffer, "tadeshiyan");
        assert!(!s.picks_changed_text());

        // 在句中删一个字母：被删的那个音节不算了，后面的跟着挪
        s.cancel_composition();
        assert!(s.shown_at_pick.is_empty());
        type_str(&mut s, "wolaiceshi");
        pick(&mut s, "我来", 5);
        s.process_key(VirtualKey::Right);
        s.process_key(VirtualKey::Delete);
        assert_eq!(s.input_buffer, "wolaicshi");
        assert_eq!(shown_at_pick(&s), "我来试");
        assert_eq!(s.shown_at_pick[2].start, 6);
    }

    #[test]
    fn test_persistent_config_roundtrip_with_explicit_path() {
        let dir = std::env::temp_dir().join(format!("ime_session_cfg_{}", std::process::id()));
        let path = dir.join("nested").join("ime_config.json");
        let mut cfg = ImePersistentConfig::default();
        cfg.ai_config.enabled = !cfg.ai_config.enabled;
        cfg.save_to(&path).unwrap();
        let loaded = ImePersistentConfig::load_from(&path);
        assert_eq!(loaded.ai_config.enabled, cfg.ai_config.enabled);
        // 文件缺失或损坏时退回默认值
        assert_eq!(
            ImePersistentConfig::load_from(&dir.join("missing.json")).ai_config.enabled,
            ImePersistentConfig::default().ai_config.enabled
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_prefix_pick_keeps_trailing_jie_and_yue_as_intact_syllables() {
        // 1) 复现真机场景 `sijie` 选前缀「司」：预编辑栏必须是 `si | jie`（而非拆成 `si | ji | e`），
        //    候选前排为 `jie` 单字（接/解/姐/届/借…），保留「饥饿」穿插在后，绝不混入 `ji` 单字（级/集/几/机）
        let mut s = new_test_session();
        s.touch_syllable_editing = true;
        type_str(&mut s, "sijie");
        let si_idx = s
            .current_candidates
            .iter()
            .position(|c| c.text == "司")
            .expect("sijie candidates should include prefix char 司");
        let KeyAction::EatAndUpdateUi(vm) = s.select_candidate(si_idx) else {
            panic!("selecting prefix 司 should stay in composition");
        };
        let syl_keys: Vec<&str> = vm
            .syllable_spans
            .iter()
            .map(|sp| &s.input_buffer[sp.start..sp.end])
            .collect();
        assert_eq!(syl_keys, vec!["si", "jie"]);
        assert_eq!(vm.active_syllable_index, Some(1));
        assert!(!vm.composed_full_sentence.contains("饥饿"), "got {}", vm.composed_full_sentence);
        let cands: Vec<&str> = s.current_candidates.iter().take(30).map(|c| c.text.as_str()).collect();
        assert!(cands[0].chars().count() == 1, "expected jie single char first, got {cands:?}");
        assert!(cands.contains(&"届") && cands.contains(&"借") && cands.contains(&"饥饿"), "{cands:?}");
        assert!(!cands.contains(&"级") && !cands.contains(&"几"), "{cands:?}");

        // 2) 复现真机场景 `dongyue` 选前缀「东」：预编辑栏必须是 `dong | yue`（而非拆成 `dong | yu | e`）
        let mut s = new_test_session();
        s.touch_syllable_editing = true;
        type_str(&mut s, "dongyue");
        let dong_idx = s
            .current_candidates
            .iter()
            .position(|c| c.text == "东")
            .expect("dongyue candidates should include prefix char 东");
        let KeyAction::EatAndUpdateUi(vm) = s.select_candidate(dong_idx) else {
            panic!("selecting prefix 东 should stay in composition");
        };
        let syl_keys: Vec<&str> = vm
            .syllable_spans
            .iter()
            .map(|sp| &s.input_buffer[sp.start..sp.end])
            .collect();
        assert_eq!(syl_keys, vec!["dong", "yue"]);
        assert_eq!(vm.active_syllable_index, Some(1));
        assert!(!vm.composed_full_sentence.contains("余额"), "got {}", vm.composed_full_sentence);
        let yue_cands: Vec<&str> = s.current_candidates.iter().take(20).map(|c| c.text.as_str()).collect();
        assert!(yue_cands[0].chars().count() == 1, "expected yue single char first, got {yue_cands:?}");
        assert!(yue_cands.contains(&"月") && yue_cands.contains(&"越") && yue_cands.contains(&"岳") && yue_cands.contains(&"余额"), "{yue_cands:?}");
        assert!(!yue_cands.contains(&"于") && !yue_cands.contains(&"与"), "{yue_cands:?}");

        // 3) 触屏直接点击长句 `dongyue`（n=7 > 6）中的 `yue` 音节并选定第 5+ 顺位单字「岳」（或「粤」），
        //    由于单字锁定不借用 `yu'e` 的 code_key，预编辑音节仍保持 `["dong", "yue"]` 两段且整句直接上屏或保持完整
        let mut s = new_test_session();
        s.touch_syllable_editing = true;
        type_str(&mut s, "dongyue");
        s.click_pinyin_syllable(1, None);
        let yue_rare_idx = s
            .current_candidates
            .iter()
            .position(|c| c.text == "粤")
            .expect("tapping yue in dongyue should supplement 粤");
        let KeyAction::EatAndUpdateUi(vm) = s.select_candidate(yue_rare_idx) else {
            panic!("picking 粤 while dong is unpinned should return to full-sentence view");
        };
        let syl_keys: Vec<&str> = vm
            .syllable_spans
            .iter()
            .map(|sp| &s.input_buffer[sp.start..sp.end])
            .collect();
        assert_eq!(syl_keys, vec!["dong", "yue"], "粤 must not borrow yu'e code_key");
        assert!(vm.composed_full_sentence.ends_with('粤'), "got {}", vm.composed_full_sentence);

        // 4) 单输 `jie`/`yue` 以及多段整句（`nayue`/`chaxunyue`/`wohenjie`）：
        //    - 单输时常用拆分词「饥饿」「余额」保留在前排合理位置（首屏展开网格可见）；
        //    - 强搭配整句「查询余额」「我很饥饿」直接命中首选；
        //    - 普通多段整句 `nayue` 首选「那月」，且「那余额」作为 `[分词备选]` 保留在候选末尾而不被清空。
        let mut s = new_test_session();
        type_str(&mut s, "jie");
        let jie_top20: Vec<&str> = s.current_candidates.iter().take(20).map(|c| c.text.as_str()).collect();
        assert_eq!(jie_top20[0], "接");
        assert!(jie_top20.contains(&"饥饿"), "jie top20 should retain 饥饿: {jie_top20:?}");

        s.cancel_composition();
        type_str(&mut s, "yue");
        let yue_top10: Vec<&str> = s.current_candidates.iter().take(10).map(|c| c.text.as_str()).collect();
        assert_eq!(yue_top10[0], "越");
        assert!(yue_top10.contains(&"余额"), "yue top10 should retain 余额: {yue_top10:?}");

        s.cancel_composition();
        type_str(&mut s, "chaxunyue");
        assert_eq!(s.current_candidates[0].text, "查询余额");
        let cx_idx = s.current_candidates.iter().position(|c| c.text == "查询").unwrap();
        s.select_candidate(cx_idx);
        let after_cx: Vec<&str> = s.current_candidates.iter().take(10).map(|c| c.text.as_str()).collect();
        assert_eq!(after_cx[0], "余额");
        assert!(!after_cx.contains(&"于") && !after_cx.contains(&"与"), "{after_cx:?}");

        s.cancel_composition();
        type_str(&mut s, "wohenjie");
        assert_eq!(s.current_candidates[0].text, "我很饥饿");

        s.cancel_composition();
        type_str(&mut s, "nayue");
        let nayue_all: Vec<&str> = s.current_candidates.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(nayue_all[0], "那月");
        assert!(nayue_all.contains(&"那余额"), "nayue should retain 那余额 in candidates: {nayue_all:?}");

        // 5) `sijie` 跨音节联想与 `ji` 完整备选字验证：
        //    - 初态保持「四届」第 1，且首屏展开网格内提供「司机」与「司机饿」联想；
        //    - 选定「司」后，后部完整保留全部 `ji` 单字（含「饥」），点选「饥」后剩余 `e` 自动聚焦并给出「饿」。
        s.cancel_composition();
        type_str(&mut s, "sijie");
        let sijie_top25: Vec<&str> = s.current_candidates.iter().take(25).map(|c| c.text.as_str()).collect();
        assert_eq!(sijie_top25[0], "四届");
        assert!(sijie_top25.contains(&"司机") && sijie_top25.contains(&"司机饿"), "{sijie_top25:?}");
        let si_bar_idx = s.current_candidates.iter().position(|c| c.text == "司").unwrap();
        s.select_candidate(si_bar_idx);
        let ji_hungry_idx = s
            .current_candidates
            .iter()
            .position(|c| c.text == "饥")
            .expect("选定『司』后备选应包含完整的 ji 单字『饥』");
        assert!(ji_hungry_idx > 30, "『饥』应排在 jie 单字之后: idx={ji_hungry_idx}");
        s.select_candidate(ji_hungry_idx);
        assert_eq!(s.current_candidates[0].text, "饿");

        // 6) 触屏原处改写某音节（`touch_edit_range` 非空）后直接按音节右移/左移（空格触控板）：
        //    右移一步必须聚焦紧邻的后一音节而非直跳句尾，左移一步必须聚焦紧邻的前一音节而非停在原改写段。
        s.cancel_composition();
        s.touch_syllable_editing = true;
        type_str(&mut s, "zaojiazaoshang");
        s.click_pinyin_syllable(0, None);
        type_str(&mut s, "zai");
        let vm_after_edit0 = s.build_view_model();
        assert_eq!(vm_after_edit0.edited_byte_range, Some((0, 3)));
        assert_eq!(vm_after_edit0.active_syllable_index, None);
        let KeyAction::EatAndUpdateUi(vm_step_right) = s.process_key(VirtualKey::CtrlRight) else {
            panic!("CtrlRight after touch edit should update UI");
        };
        assert_eq!(vm_step_right.active_syllable_index, Some(1));
        assert_eq!(vm_step_right.edited_byte_range, None);

        type_str(&mut s, "jiao");
        let vm_after_edit1 = s.build_view_model();
        assert_eq!(vm_after_edit1.edited_byte_range, Some((3, 7)));
        let KeyAction::EatAndUpdateUi(vm_step_left) = s.process_key(VirtualKey::Left) else {
            panic!("Left after touch edit on syllable 1 should update UI");
        };
        assert_eq!(vm_step_left.active_syllable_index, Some(0));
        assert_eq!(vm_step_left.edited_byte_range, None);
    }

    #[test]
    fn test_classifier_collocation_completion_commit_and_memory_isolation() {
        let mut s = new_test_session();
        type_str(&mut s, "zhedan");
        assert_eq!(s.current_candidates[0].text, "这单");
        let colloc_idx = s
            .current_candidates
            .iter()
            .position(|c| c.text == "这单生意" && c.tag == "[联想补全]")
            .expect("zhedan candidates should contain [联想补全] 这单生意");
        assert!(colloc_idx <= 3, "collocation index should be <= 3, got {colloc_idx}");

        // `[联想补全]` 严禁混入大模型同音打分池（防止空格被模型误改成未敲完的 4 字扩展词）
        let pool = ime_ai::select_scoring_pool(&s.current_candidates, 0.0);
        assert!(
            !pool.iter().any(|c| c.text == "这单生意"),
            "collocation completion must not enter LLM scoring pool: {pool:?}"
        );

        // 点选「这单生意」：整词直接上屏，且个人记忆按 `zhedanshengyi` 记录，绝不篡改下次 `zhedan` 的首选
        let act = s.select_candidate(colloc_idx);
        match act {
            KeyAction::EatAndCommit { committed_text, .. } => {
                assert_eq!(committed_text, "这单生意");
            }
            other => panic!("expected EatAndCommit for [联想补全], got {other:?}"),
        }

        // 再次输入 `zhedan`（甚至在同一上文下）：首选依然稳居「这单」，备选依然提供「这单生意」
        type_str(&mut s, "zhedan");
        assert_eq!(s.current_candidates[0].text, "这单");
        assert!(
            s.current_candidates
                .iter()
                .take(4)
                .any(|c| c.text == "这单生意" && c.tag == "[联想补全]"),
            "zhedan should still offer [联想补全] 这单生意"
        );
        s.cancel_composition();

        // 输入完整全拼 `zhedanshengyi`：首选为「这单生意」且已记录在完整全拼名下
        type_str(&mut s, "zhedanshengyi");
        assert_eq!(s.current_candidates[0].text, "这单生意");
        assert!(
            s.core.user_dict.explicit_choice_count("zhedanshengyi", "这单生意") >= 1,
            "full pinyin should record explicit choice"
        );
        assert_eq!(
            s.core.user_dict.explicit_choice_count("zhedan", "这单生意"),
            0,
            "short prefix zhedan must not be polluted by extended completion"
        );
        s.cancel_composition();

        // 若用户在特定上文（如「窗户需要」）下将 `zhedan` 改选为「遮挡」，下次同上文首选变为「遮挡」时不再残留「这单生意」
        s.context_memory_enabled = true;
        s.set_context_before_cursor("窗户需要");
        type_str(&mut s, "zhedan");
        let zhedang_idx = s
            .current_candidates
            .iter()
            .position(|c| c.text == "遮挡")
            .expect("zhedan should include fuzzy 遮挡");
        let _ = s.select_candidate(zhedang_idx);

        s.set_context_before_cursor("窗户需要");
        type_str(&mut s, "zhedan");
        assert_eq!(s.current_candidates[0].text, "遮挡");
        assert!(
            !s.current_candidates.iter().any(|c| c.tag == "[联想补全]"),
            "when context memory flips top1 to 遮挡, stale 这单生意 completion must be dropped"
        );
    }

    #[test]
    fn test_shishenm_and_ssm_longer_memory_association_never_pollutes_short_key() {
        let mut s = new_test_session();
        s.core.commit_candidate_ex("shishenmeyz", "是什么印章", None, true);
        s.core.commit_candidate_ex("shishenmeyinzhang", "是什么印章", None, true);

        // 1) 输入 shishenm（未输完 shishenme 的最后字母）首选稳居「是什么」且音节为 shi / shen / m
        type_str(&mut s, "shishenm");
        assert_eq!(s.current_candidates[0].text, "是什么");
        let syls: Vec<&str> = s.last_syllable_spans.iter().map(|sp| sp.code_key.as_str()).collect();
        assert_eq!(syls, vec!["shi", "shen", "m"]);
        s.cancel_composition();

        // 2) 输入 ssm：首选保持等长 3 字词，次席出现 [记忆联想]「是什么印章」；
        //    点选「是什么印章」后应按真实完整编码记回，绝不污染短简拼 `ssm`
        type_str(&mut s, "ssm");
        let ssm_top_before = s.current_candidates[0].text.clone();
        assert_eq!(ssm_top_before.chars().count(), 3);
        assert_ne!(ssm_top_before, "是什么印章");
        let assoc_idx = s
            .current_candidates
            .iter()
            .position(|c| c.text == "是什么印章" && c.tag == "[记忆联想]")
            .expect("ssm should offer [记忆联想] 是什么印章");
        assert!(assoc_idx > 0);
        match s.select_candidate(assoc_idx) {
            KeyAction::EatAndCommit { committed_text, .. } => assert_eq!(committed_text, "是什么印章"),
            other => panic!("expected EatAndCommit, got {other:?}"),
        }
        assert!(
            s.core.user_dict.top_user_records("ssm").is_empty(),
            "ssm must not be polluted with 5-char phrase"
        );

        // 再次输入 ssm，首选仍保持等长 3 字词
        type_str(&mut s, "ssm");
        assert_eq!(s.current_candidates[0].text, ssm_top_before);
    }

    #[test]
    fn test_t9_middle_syllable_lock_preserves_prefix_and_advances_sidebar_focus() {
        let mut s = new_test_session();
        s.set_t9_mode(true);
        // 输入 `58243492545426`（快递咋寄件），点选第 3 音节 `za` (6..8) 锁定时：
        // 1) 前面已选好的音节读音 `kuai`/`di` 被软锚定，不因锁中段而漂移；
        // 2) 锁定完整音节后侧栏自动推进到下一未锁音节，不卡死在单音节筛选态。
        type_str(&mut s, "58243492545426");
        let vm_before = s.build_view_model();
        let before_first_syl = vm_before
            .syllable_spans
            .first()
            .map(|sp| sp.code_key.clone())
            .unwrap_or_default();
        assert_eq!(before_first_syl, "kuai");

        let _ = s.select_t9_syllable("za", 6, 8);
        let vm_after = s.build_view_model();
        assert_eq!(
            vm_after.syllable_spans.first().map(|sp| sp.code_key.as_str()),
            Some("kuai"),
            "锁定中间音节 za 时不应导致首音节 kuai 漂移: {:?}",
            vm_after.syllable_spans
        );
        assert!(
            vm_after.visible_candidates.first().is_some_and(|c| c.consumed_len == "58243492545426".len()),
            "锁定完整音节后应退出单音节态并展示整句候选"
        );
        assert!(
            vm_after.t9_syllables.iter().any(|o| o.start >= 8),
            "锁定 6..8 后侧栏应自动推进到下一未锁音节: {:?}",
            vm_after.t9_syllables
        );
    }

    /// 撤销清空、把删掉的滑回来、换个输入框再回来，都是从快照恢复：显示的字、候选、音节栏要和原来一样
    #[test]
    fn test_t9_snapshot_restores_the_same_sentence() {
        fn state(s: &KeySession) -> (String, Vec<String>, Vec<String>) {
            let vm = s.build_view_model();
            (
                vm.composed_full_sentence,
                s.current_candidates.iter().map(|c| c.text.clone()).collect(),
                vm.t9_syllables.iter().map(|o| format!("{}@{}", o.syllable, o.start)).collect(),
            )
        }
        fn assert_restores(s: &mut KeySession, what: &str) {
            let before = state(s);
            let saved = serde_json::to_string(&s.composition_snapshot().unwrap()).unwrap();
            s.cancel_composition();
            s.restore_composition_snapshot(serde_json::from_str(&saved).unwrap()).unwrap();
            assert_eq!(state(s), before, "{what}");
        }
        let mut s = new_test_session();
        s.set_t9_mode(true);
        for pinyin in ["fanghuiziji", "women"] {
            let digits = ime_core::t9::t9_code_of_pinyin(pinyin);
            // 改一个音节的读音：前面几个字的读音跟着固定下来
            type_str(&mut s, &digits);
            for syllable in 1..s.last_syllable_spans.len() {
                s.click_pinyin_syllable(syllable, None);
                for option in s.last_t9_syllables.clone().into_iter().take(3) {
                    s.cancel_composition();
                    type_str(&mut s, &digits);
                    s.click_pinyin_syllable(syllable, None);
                    s.select_t9_syllable(&option.syllable, option.start, option.end);
                    assert_restores(&mut s, &format!("{pinyin} 第 {syllable} 个音节改成 {}", option.syllable));
                }
            }
            s.cancel_composition();
            // 一个键按在边上：带着邻键
            for (at, key) in digits.char_indices() {
                let neighbour = if key == '9' { '8' } else { char::from(key as u8 + 1) };
                for (index, digit) in digits.chars().enumerate() {
                    if index == at {
                        s.process_t9_char_with_touch(neighbour, Some(key as u8), 1.3);
                    } else {
                        s.process_key(VirtualKey::Char(digit));
                    }
                }
                assert_restores(&mut s, &format!("{pinyin} 第 {at} 个键按成 {neighbour}"));
                s.cancel_composition();
            }
        }
    }

    /// 带一个小三元模型的会话：「他」最常用，只有「她的丈夫」明显领先
    fn session_that_knows_persons(name: &str) -> KeySession {
        let arpa = std::env::temp_dir().join(format!("person-{name}-{}.arpa", std::process::id()));
        let words = "-2.0\t他\t0.0\n-2.2\t她\t0.0\n-2.5\t它\t0.0\n-2.5\t能\t0.0\n-3.0\t现在\t0.0\n-2.0\t的\t0.0\n-2.6\t她的\t0.0\n-3.5\t丈夫\t0.0\n";
        let arpa_text = format!(
            "\\data\\\nngram 1=10\nngram 2=1\n\n\\1-grams:\n-7.0\t<unk>\n-2.0\t<s>\t0.0\n{words}\n\\2-grams:\n-0.3\t她的\t丈夫\n\n\\end\\\n"
        );
        std::fs::write(&arpa, arpa_text).unwrap();
        let built = ime_lexicon::TrigramLm::build_from_arpa(&arpa, None).unwrap();
        let _ = std::fs::remove_file(&arpa);
        let mut s = new_test_session();
        s.core.set_trigram_lm(Some(ime_lexicon::TrigramLm::from_bytes(built).unwrap()));
        s.touch_syllable_editing = true;
        s
    }

    /// 改后面的字，前面没碰过的「他」不能悄悄变成「她」，只因为词库里有「她现在」没有「他现在」
    #[test]
    fn picking_a_later_word_keeps_the_person_in_front() {
        let mut s = session_that_knows_persons("kept");
        // 全拼、九宫格、小鹤双拼
        for (keys, le) in [("taxianzailai", "le"), ("829426924524", "53"), ("taxmzdld", "le")] {
            s.set_t9_mode(le == "53");
            s.set_pinyin_scheme(if keys == "taxmzdld" { "xiaohe" } else { "" });
            s.set_context_before_cursor("");
            type_str(&mut s, keys);
            assert_eq!(s.last_full_sentence, "他现在来");
            let picked = pick_another_char(&mut s, 3);
            assert_eq!(s.last_full_sentence, format!("他现在{picked}"));
            assert_eq!(s.current_candidates.iter().filter(|c| c.text == s.last_full_sentence).count(), 1);
            // 接着打字，前面的还是不变
            type_str(&mut s, le);
            assert!(s.last_full_sentence.starts_with(&format!("他现在{picked}")), "{}", s.last_full_sentence);
            s.process_key(VirtualKey::Escape);
        }
    }

    /// 假打分器：带「现在」和这个人称的候选高多少 nat
    struct PreferPerson(std::sync::Mutex<(char, f64)>);

    impl ime_ai::CandidateScorer for PreferPerson {
        fn model_id(&self) -> String {
            "prefer-person".to_string()
        }

        fn score(&self, _context: &str, candidates: &[String]) -> Result<Vec<f64>, ime_ai::ScoreError> {
            let (person, lead) = *self.0.lock().unwrap();
            let is_liked = |c: &String| c.contains("现在") && c.contains(person);
            Ok(candidates.iter().map(|c| if is_liked(c) { lead - 9.0 } else { -9.0 }).collect())
        }

        fn cancel(&self) {}
    }

    /// 改了后面的字，大模型对前面没动过的字改了主意：差一点点的不算，差得多才变；都不算用户改的
    #[test]
    fn the_model_needs_a_clear_lead_to_change_what_was_shown() {
        let scorer = std::sync::Arc::new(PreferPerson(std::sync::Mutex::new(('她', 5.0))));
        let mut s = session_that_knows_persons("model");
        s.ai.set_candidate_scorer(Some(scorer.clone()));
        s.ai.cloud_client.config.enabled = true;
        s.context_memory_enabled = true;
        for keys in ["taxianzailai", "829426924524"] {
            s.set_t9_mode(keys == "829426924524");
            for (context, lead, person) in [("我妈妈说", 1.5, '她'), ("我妈妈又说", 5.0, '他')] {
                s.set_context_before_cursor(context);
                *scorer.0.lock().unwrap() = ('她', 5.0);
                type_str(&mut s, keys);
                wait_for_ai(&mut s);
                assert_eq!(s.last_full_sentence, "她现在来");
                *scorer.0.lock().unwrap() = ('他', lead);
                let picked = pick_another_char(&mut s, 3);
                wait_for_ai(&mut s);
                let shown = format!("{person}现在{picked}");
                assert_eq!(s.last_full_sentence, shown, "领先 {lead}");
                assert_eq!(s.current_candidates.iter().filter(|c| c.text == shown).count(), 1);
                // 键盘被系统收走，再恢复
                let snapshot = s.composition_snapshot().unwrap();
                s.restore_composition_snapshot(snapshot).unwrap();
                wait_for_ai(&mut s);
                assert_eq!(s.last_full_sentence, shown);
                s.process_key(VirtualKey::Escape);
                s.core.user_dict = Default::default();
            }

            // 选「来」的时候大模型还没看完（拿着锁，打分结束不了），只是接受：后来换了人称，不能当成用户改的记下来
            s.set_context_before_cursor("我姐姐说");
            let mut liked = scorer.0.lock().unwrap();
            type_str(&mut s, keys);
            assert_eq!(s.last_full_sentence, "他现在来");
            pick_on_syllable(&mut s, 3, "来");
            assert_eq!(s.last_full_sentence, "他现在来");
            *liked = ('她', 5.0);
            drop(liked);
            wait_for_ai(&mut s);
            let committed = s.process_key(VirtualKey::Space);
            assert_eq!(committed, KeyAction::EatAndCommit { committed_text: "她现在来".into(), ghost_text: None });
            s.set_context_before_cursor("我姐姐说");
            type_str(&mut s, keys);
            assert!(!s.current_candidates[0].tag.starts_with("[记忆·上文"), "{}", s.current_candidates[0].tag);
            s.process_key(VirtualKey::Escape);
            s.core.user_dict = Default::default();
        }
    }

    /// 显示的是「他能」，点一下「他」再按空格，上屏的不能变成词库里碰巧有的「它能」
    #[test]
    fn a_tapped_syllable_keeps_the_person_shown() {
        let mut s = session_that_knows_persons("shown");
        for (pinyin, digits) in [("taneng", "826364"), ("taxianzai", "829426924")] {
            for keys in [pinyin, digits] {
                s.set_t9_mode(keys == digits);
                for person in ["他", "她"] {
                    s.set_context_before_cursor("");
                    type_str(&mut s, keys);
                    if person == "她" {
                        // 改成「她」：先点开，选这个字，再按到句末
                        s.click_pinyin_syllable(0, None);
                        let her = s.current_candidates.iter().position(|c| c.text == "她").unwrap();
                        s.select_candidate(her);
                    }
                    let shown = s.last_full_sentence.clone();
                    assert!(shown.starts_with(person), "{keys}: {shown}");
                    s.click_pinyin_syllable(0, None);
                    assert_eq!(s.current_candidates[0].text, shown, "{keys}");
                    let texts: Vec<&str> = s.current_candidates.iter().map(|c| c.text.as_str()).collect();
                    assert_eq!(texts.iter().filter(|t| **t == shown).count(), 1, "{texts:?}");
                    let single = |c: &str| texts.iter().position(|t| *t == c).unwrap();
                    assert!(["他", "她", "它"].iter().all(|p| single(person) <= single(p)), "{texts:?}");
                    assert_eq!(s.process_key(VirtualKey::Space), KeyAction::EatAndCommit { committed_text: shown, ghost_text: None });
                    s.core.user_dict = Default::default();
                }
            }
        }

        // 词库里有「他肯定」没有「她肯定」：显示着「她」时补上，排在前面，选了照样接着打
        for keys in ["takendinglai", "825363464524"] {
            s.set_t9_mode(keys == "825363464524");
            type_str(&mut s, keys);
            for (word, other) in [("她", None), ("她肯定", Some("他肯定"))] {
                s.click_pinyin_syllable(0, None);
                let at = |text: &str| s.current_candidates.iter().position(|c| c.text == text);
                let picked = at(word).unwrap_or_else(|| panic!("{keys} 没有「{word}」"));
                assert!(other.is_none_or(|other| picked < at(other).unwrap()), "{keys}");
                s.select_candidate(picked);
                assert_eq!(s.last_full_sentence, "她肯定来", "{keys}");
            }
            s.process_key(VirtualKey::Escape);
        }
    }

    /// 按错一个键、换成邻键才对上的词，音节照样按原来的长度切：「替我」按成 8486，是 84 和 86，不是 8 和 486。
    /// 切错的话，锁定了 ti 再给后面的字选字，会剩一个数字卡在句子里，怎么按都上不了屏
    #[test]
    fn test_t9_corrected_word_keeps_its_syllable_lengths() {
        for (typed, syls, cut) in [
            ("8486", ["ti", "wo"], [(0, 2), (2, 4)]),
            ("84'86", ["ti", "wo"], [(0, 2), (3, 5)]),
            ("94'326", ["zhi", "dao"], [(0, 2), (3, 6)]),
            // 长度不同的模糊音照旧。多敲的：zhi 当 zi、qing 当 qin
            ("944326", ["zi", "dao"], [(0, 3), (3, 6)]),
            ("7464946", ["qin", "xin"], [(0, 4), (4, 7)]),
            // 一个多敲、一个少敲，总长一样，但不是按错一个键：zi zhi 打成 zhi zi
            ("94494", ["zi", "zhi"], [(0, 3), (3, 5)]),
            // 少敲的：知道、吃饭、世界、明天
            ("94326", ["zhi", "dao"], [(0, 2), (2, 5)]),
            ("24326", ["chi", "fan"], [(0, 2), (2, 5)]),
            ("74543", ["shi", "jie"], [(0, 2), (2, 5)]),
            ("6468426", ["ming", "tian"], [(0, 3), (3, 7)]),
            // 又少敲、又按错：zhi dao 打成 zi dao，按错一个键
            ("94226", ["zhi", "dao"], [(0, 2), (2, 5)]),
            // 按错了一个键，最后一个音节还没打完
            ("8592", ["ti", "yan"], [(0, 2), (2, 4)]),
        ] {
            assert_eq!(ime_core::t9::align_t9_edge_syllables(typed, &syls), Some(cut.to_vec()), "{typed}");
        }
        // 三个音节：bàn gōng shì 打成 ban gong si，还按错了一个；没按错、两个音节都少敲
        for typed in ["256466474", "226466474"] {
            let cut = ime_core::t9::align_t9_edge_syllables(typed, &["ban", "gong", "shi"]);
            assert_eq!(cut, Some(vec![(0, 3), (3, 7), (7, 9)]), "{typed}");
        }
        let cut = ime_core::t9::align_t9_edge_syllables("486547424264", &["guo", "ji", "shi", "chang"]);
        assert_eq!(cut, Some(vec![(0, 3), (3, 5), (5, 7), (7, 12)]));

        let mut s = new_test_session();
        s.set_t9_mode(true);
        type_str(&mut s, "4784862");
        let first = s.current_candidates.iter().position(|c| c.text == "个人").unwrap();
        s.select_candidate(first);
        let ti = s.last_t9_syllables.iter().find(|o| o.syllable == "ti").unwrap().clone();
        s.select_t9_syllable("ti", ti.start, ti.end);
        type_str(&mut s, "744");
        s.click_pinyin_syllable(s.last_syllable_spans.len() - 1, None);
        let single = s.current_candidates.iter().position(|c| c.text.chars().count() == 1).unwrap();
        s.select_candidate(single);
        assert!(!s.last_full_sentence.contains(|c: char| c.is_ascii_digit()), "{}", s.last_full_sentence);
        assert!(matches!(s.process_key(VirtualKey::Space), KeyAction::EatAndCommit { .. }));
    }
}
