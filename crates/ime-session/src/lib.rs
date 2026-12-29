//! `ime-session`: 与平台无关的输入法按键状态机（从 `ime-tsf-win` 抽出，供 Windows TSF 与 iOS 键盘共用）
//!
//! 功能：
//! 1. **按键会话 (`KeySession`)**：
//!    处理 `A-Z`、数字键 `1-9` 选词、`Space` 首选上屏、`Enter` 原样字母上屏、`Tab` 采纳 AI Ghost Text 或切换英文候选、`Backspace` 退格、`Shift` 中英状态切换，
//!    以及拼音光标按音节移动、句中选词锁定、翻页与 AI 重排调用。
//! 2. **场景感知 (`detect_scene_from_process`)**：根据前台进程名识别应用场景（iOS 没有进程名，可直接用 `KeySession::set_scene`）。
//! 3. **候选框视图模型 (`CandidateWindowViewModel`)**：分页候选、Preedit 拼音串与 AI 语境提示标签。
//! 4. **触屏键盘入口**：按下标选词、设置页大小、由宿主注入光标前文本、直接设置场景、取消组合与查询组合状态。

use ime_ai::{
    DualModeAiOrchestrator, NovaBlock, NovaCandidate, NovaConfig, NovaGenerator, NovaScheduler,
    OpenAiCompatibleConfig, UserMemory,
};

pub mod emoji;
pub mod paired_punctuation;
pub mod punctuation;
pub mod typing_log;
pub use paired_punctuation::{
    paired_closing, resolve_paired_action, PairedAction, PairedPunctuationStack,
};
pub use punctuation::{
    smart_chinese_punctuation, win32_vk_to_ascii, win32_vk_to_punct_ascii, SmartPunctuationContext,
};
use ime_core::user_dict::UserWordRecord;
use ime_core::{
    AppScene, Candidate, FuzzyPinyinConfig, ImeCoreEngine, SegmentSpan, ShuangpinScheme, T9SyllableOption,
};
use ime_lexicon::CompiledLexicon;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// 候选栏显示模式：传统候选列表 / 星语整句输入模式（独立面板）。
///
/// 两套界面完全独立：传统模式保持原来的候选列表样式，不受任何星语词块影响；
/// 整句模式只在检测到 Nova 词块时用星语面板接管候选窗（字母行 + 词块 + 备选分支）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CandidateMode {
    #[default]
    Traditional,
    Sentence,
}

impl CandidateMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Traditional => "传统模式",
            Self::Sentence => "整句输入模式",
        }
    }
}

/// 候选栏排列样式（默认横排；旧配置文件缺少该字段时自动按横排处理）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CandidateLayout {
    #[default]
    Horizontal,
    Vertical,
}

impl CandidateLayout {
    pub fn label(self) -> &'static str {
        match self {
            Self::Horizontal => "横排",
            Self::Vertical => "竖列",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Horizontal,
        }
    }
}

/// 预编辑区显示什么
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PreeditMode {
    /// 用户敲下的原始按键（双拼下是 `xn hd`）
    #[default]
    RawKeys,
    /// 按键对应的全拼（双拼下是 `xian hai`）
    Pinyin,
}

impl PreeditMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::RawKeys => "原始按键",
            Self::Pinyin => "拼音编码",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::RawKeys => Self::Pinyin,
            Self::Pinyin => Self::RawKeys,
        }
    }
}

/// 候选栏外观与预编辑显示（「候选与界面」页的四组设置）
///
/// 所有字段都在 [`Self::clamp`] 里有上下限，配置文件被手改成离谱的值也不会把候选窗撑坏。
/// 平台宿主可以只读取自己用得到的字段（iOS 键盘按自己的版式绘制，只取 `page_size` 与预编辑两项）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateAppearance {
    /// 每页候选词数量
    pub page_size: usize,
    /// 候选词字体（字体族名；空串表示用默认的「Microsoft YaHei UI」）
    pub font_family: String,
    /// 候选词字号（像素）
    pub font_size: i32,
    /// 窗口不透明度（60 – 100，%）
    pub opacity: u8,
    /// 窗口圆角半径
    pub corner_radius: i32,
    /// 候选行行高
    pub row_height: i32,
    /// 候选行之间的间距
    pub row_spacing: i32,
    /// 预编辑区字号
    pub preedit_font_size: i32,
    /// 是否显示预编辑区（拼音那一行）
    pub show_preedit: bool,
    /// 预编辑区显示原始按键还是拼音编码
    pub preedit_mode: PreeditMode,
}

impl Default for CandidateAppearance {
    fn default() -> Self {
        Self {
            page_size: 5,
            font_family: "Microsoft YaHei UI".to_string(),
            font_size: 17,
            opacity: 100,
            corner_radius: 0,
            row_height: 34,
            row_spacing: 4,
            preedit_font_size: 15,
            show_preedit: true,
            preedit_mode: PreeditMode::RawKeys,
        }
    }
}

impl CandidateAppearance {
    /// 把越界的值夹回合法区间（读配置后、保存前都调用）
    pub fn clamp(&mut self) {
        self.page_size = self.page_size.clamp(3, 9);
        self.font_size = self.font_size.clamp(12, 26);
        self.opacity = self.opacity.clamp(60, 100);
        self.corner_radius = self.corner_radius.clamp(0, 20);
        self.row_height = self.row_height.clamp(26, 52);
        self.row_spacing = self.row_spacing.clamp(0, 16);
        self.preedit_font_size = self.preedit_font_size.clamp(10, 22);
        let family = self.font_family.trim();
        if family.is_empty() {
            self.font_family = Self::default().font_family;
        } else if family != self.font_family {
            self.font_family = family.to_string();
        }
    }

    /// 每条候选占用的纵向高度（行高 + 行距）
    pub fn row_pitch(&self) -> i32 {
        self.row_height + self.row_spacing
    }
}

/// 内置本地模型工作模式。
///
/// 同一时刻只允许一条模型路径参与选词：`QwenRerank` 是现有 Qwen/llama.cpp 候选重排，
/// `NovaGpt2` 是星语式 GPT-2 字对齐模式。`Off` 保留端侧轻量规则/微模型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LocalModelMode {
    #[default]
    Off,
    QwenRerank,
    NovaGpt2,
}

impl LocalModelMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "关闭",
            Self::QwenRerank => "Qwen 重排",
            Self::NovaGpt2 => "星语模型",
        }
    }
}

/// 输入法全局持久化设置（保存于 `%LOCALAPPDATA%\RustAiPinyinIME\ime_config.json`）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImePersistentConfig {
    /// 设置页选择的本地模型模式；旧配置会按 `ai_config.enabled` / `nova_config.enabled` 迁移。
    #[serde(default)]
    pub local_model_mode: LocalModelMode,
    #[serde(default)]
    pub ai_config: OpenAiCompatibleConfig,
    /// Nova 式拼音约束整句生成（默认关闭；显式安装生成器后才参与候选）。
    #[serde(default)]
    pub nova_config: NovaConfig,
    #[serde(default)]
    pub fuzzy_config: FuzzyPinyinConfig,
    /// 双拼方案。旧配置没有这个字段时按全拼处理（`serde(default)`）
    #[serde(default)]
    pub shuangpin: ShuangpinScheme,
    /// 候选栏排列样式（默认横排；旧配置文件兼容）
    #[serde(default)]
    pub candidate_layout: CandidateLayout,
    /// 候选栏显示模式：传统模式（默认）/ 整句输入模式（星语独立面板）
    #[serde(default)]
    pub candidate_mode: CandidateMode,
    /// 候选栏外观与预编辑显示
    #[serde(default)]
    pub candidate_appearance: CandidateAppearance,
    /// Windows 右下角悬浮状态栏用户拖放后的记忆坐标 `(x, y)`
    /// （`None` 时用默认初始位置）。平台特有，其它平台不写这个字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_bar_pos: Option<(i32, i32)>,
    /// 成对符号自动补全（中文标点模式输入单边引号/括号补出一对、光标居中；
    /// 选中文本时输入符号包裹选区）。默认开启，仅 Windows 设置页持久化。
    #[serde(default = "default_true")]
    pub paired_symbols: bool,
}

fn default_true() -> bool {
    true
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
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Ok(mut cfg) = serde_json::from_value::<Self>(value.clone()) {
                    // 老配置没有 local_model_mode：按原先两个开关判断用户真正启用了哪条模型路径。
                    if value.get("local_model_mode").is_none() {
                        cfg.local_model_mode = if cfg.nova_config.enabled {
                            LocalModelMode::NovaGpt2
                        } else if cfg.ai_config.enabled
                            && ime_ai::is_loopback_http_url(&cfg.ai_config.api_base)
                        {
                            LocalModelMode::QwenRerank
                        } else {
                            LocalModelMode::Off
                        };
                    }
                    cfg.ai_config.sanitize_local_only();
                    cfg.nova_config.clamp();
                    // 旧版本默认 min_syllables=3，导致单字/双字输入不走 Nova、整句面板无法出现；
                    // 星语对单音节同样给出词块与同音备选，这里统一迁移为 1。
                    cfg.nova_config.min_syllables = 1;
                    cfg.candidate_appearance.clamp();
                    cfg.normalize_model_mode();
                    return cfg;
                }
            }
        }
        Self::default()
    }

    /// 保证模式字段与两条旧开关始终一致：任一时刻最多一条本地模型路径生效。
    pub fn normalize_model_mode(&mut self) {
        match self.local_model_mode {
            LocalModelMode::Off => {
                self.ai_config.enabled = false;
                self.nova_config.enabled = false;
            }
            LocalModelMode::QwenRerank => {
                self.ai_config.enabled = true;
                self.nova_config.enabled = false;
            }
            LocalModelMode::NovaGpt2 => {
                self.ai_config.enabled = false;
                self.nova_config.enabled = true;
            }
        }
    }

    /// 原子地保存配置到指定路径（先写临时文件再改名，自动创建上级目录）
    pub fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut normalized = self.clone();
        normalized.normalize_model_mode();
        let json = serde_json::to_string_pretty(&normalized)?;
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
    /// Shift+Tab：整句模式下在单个音节的编码之间向后跳（光标停在音节末尾、显示该字备选）
    ShiftTab,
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
            0x09 if shift_pressed => Self::ShiftTab,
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

/// 星语式词块视图：平台层只按语义 flag 选颜色，不自己算置信度。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CandidateBlockAlternative {
    pub text: String,
    pub confidence: f32,
    /// 备选起始音节（句内字符下标）。`None` 表示与所属词块同起点。
    /// 选中后备选只固定 `from .. from + 备选字数` 这一段：单字备选只换光标处那个字，
    /// 更长的组词（如「候选字」）会连后面一块一起替换（星语 `alt.from`/`alt.to`）。
    #[serde(default)]
    pub from: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CandidateBlockView {
    pub text: String,
    /// 句内字符下标 `[start, end)`，用于把点击热区映射回输入按键区间。
    pub start: usize,
    pub end: usize,
    pub confidence: f32,
    #[serde(default)]
    pub alternatives: Vec<CandidateBlockAlternative>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub focused: bool,
    /// 词频首选被模型推翻：紫。
    #[serde(default)]
    pub corrected: bool,
    /// 模型认同度低于 tau：橙。
    #[serde(default)]
    pub uncertain: bool,
}

/// 候选框悬浮窗渲染所需的完整视图数据
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CandidateWindowViewModel {
    pub visible: bool,
    pub preedit_text: String,
    /// 用户真正敲进去的原始按键串（双拼下是按键，不是展开后的全拼）。
    /// Swift 的「显示输入编码」要靠它按 span 的字节区间切片；老 fixture 可以缺省。
    #[serde(default)]
    pub raw_input: String,
    pub page_index: usize,
    pub page_size: usize,
    pub total_candidates: usize,
    pub visible_candidates: Vec<Candidate>,
    /// 与 `visible_candidates` 一一对应的星语式词块；非 Nova 候选为空数组。
    #[serde(default)]
    pub candidate_blocks: Vec<Vec<CandidateBlockView>>,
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
    /// 当前拼音编辑光标在 `input_buffer` 中的精确字节偏移 (`0..=input_buffer.len()`)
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
    /// 整句焦点块备选的当前页与总页数（经典候选下为 0）。宿主据此显示「1/3」翻页提示。
    #[serde(default)]
    pub nova_alt_page: usize,
    #[serde(default)]
    pub nova_alt_pages: usize,
    /// 星语整句短词内联备选完整池（仅单块短词、句尾总览态且归属首选时非空）：
    /// 不按 `NOVA_ALT_PAGE_SIZE` 切片，供 iOS 内联常显按用户设置的数量截断（默认单字 8 个合计要 7 个备选，
    /// 超过浮层每页 6 个）。浮层/焦点备选仍走 `candidate_blocks[].alternatives` 的每页切片。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nova_inline_alts: Vec<CandidateBlockAlternative>,
    /// 星语焦点块完整备选池（未分页，去重），供 iOS 竖条备选栏本地按 6 个/页翻页并渲染前后页半透明预览。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nova_focus_alt_pool: Vec<CandidateBlockAlternative>,
}

/// 未完成组合的轻量快照（用于宿主切换应用、截图或键盘收起后回到同一输入框时恢复选字状态）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sentence_before_pins: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_context: Option<String>,
    /// 拍快照时所处的输入模式（`Some(true)` = 九宫格 T9，`Some(false)` = 26 键全拼，`None` = 旧版快照按内容推断）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t9_mode: Option<bool>,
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

/// 整句焦点块备选每页显示数（星语 `MAX_ALTS = 6`）。PageUp/PageDown 在整句模式翻的就是这个。
const NOVA_ALT_PAGE_SIZE: usize = 6;
/// 焦点块备选池上限：可翻多页；同音字/词按星语 `alternatives` 顺序生成后截断到这里。
/// 星语焦点块备选池上限（每页 `NOVA_ALT_PAGE_SIZE = 6`，48 项可翻 8 页）。
/// 原为 24（4 页），与星语原版 `PAGE_LIMIT = 36` 相比偏少，生僻同音字翻不到；
/// 提到 48 后能覆盖绝大多数常用读音的全部同音单字，同时仍受词库查询上限 400 约束。
const NOVA_ALT_POOL_MAX: usize = 48;
/// 星语原版 `nova_lm.cc` 的 `repick_min_syllables = 3`：少于 3 音节且无上文时，
/// 模型只给备选/橙色提示，不覆盖词库+用户词频给出的首选（避免短词跳变、提升单字准确率）。
const NOVA_REPICK_MIN_SYLLABLES: usize = 3;

/// 对齐星语 `nova_lm.cc` 的 `can_repick`：短输入（<3 音节）且无左侧上文时，
/// 正确写法由词库 + 用户词频决定，模型不覆盖首选；有上文或够长时模型照常 repick。
fn nova_can_repick(syllable_count: usize, has_left_context: bool) -> bool {
    syllable_count >= NOVA_REPICK_MIN_SYLLABLES || has_left_context
}

/// 查词库里「文本 + 全拼音节键」对应条目的原始词频权重（未经长度折扣）。
fn lexicon_raw_weight(lexicon: &CompiledLexicon, text: &str, syllables: &str) -> Option<f64> {
    let key = syllables.trim_matches('\'');
    let syl_count = key.split('\'').count();
    for id in lexicon.syllable_trie().exact_lookup(key).iter() {
        let entry = lexicon.entry(id);
        if entry.text() == text && entry.syllable_count() as usize == syl_count {
            return Some(entry.raw_weight());
        }
    }
    None
}

/// 模型整句把一个长尾整词（词库里的「忒宽了」，原始权重 3333）抬到高频词 + 后缀组合
/// （「退款 + 了」，退款权重 63750）前面时，不让模型靠 logprob 抢首选。
///
/// rime-ice 长尾里存在不少读音相同、但远不如常用词组合自然的整词；词库 cost 已被多音节长度
/// 折扣拉低，模型又只看 token 概率，短句无上文时就会把「退款了」打成「忒宽了」。
/// 这里只在「规则首选是完整覆盖的多段组合 + 模型首选是单段整词 + 整词原始词频远低于组合首词」
/// 的窄场景里保护规则首选，不影响正常的模型纠错。
fn nova_is_low_freq_whole_word_rival(
    lexicon: &CompiledLexicon,
    generated: &NovaCandidate,
    rule_top: &Candidate,
    spans: &[SegmentSpan],
) -> bool {
    if generated.text.chars().count() < 2
        || rule_top.segment_spans.len() < 2
        || rule_top.consumed_len != spans.iter().map(|s| s.end - s.start).sum::<usize>()
    {
        return false;
    }
    let model_key = spans.iter().map(|s| s.pinyin.as_str()).collect::<Vec<_>>().join("'");
    let Some(model_weight) = lexicon_raw_weight(lexicon, &generated.text, &model_key) else {
        return false;
    };
    let Some(first) = rule_top.segment_spans.first() else {
        return false;
    };
    let Some(first_weight) = lexicon_raw_weight(lexicon, &first.text, &first.code_key) else {
        return false;
    };
    model_weight * 3.0 < first_weight
}

/// 交给 AI 调度器的某个候选文本的个人记忆：记忆强度，以及这个词有没有主动改选过
/// （调度器据此给主动改选过的词乘 [`ime_ai::EXPLICIT_CHOICE_PRIOR_FACTOR`]，为什么区分见
/// `ime_ai::choose_with_user_priors` 的说明）。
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

/// 去掉全部空白字符（比较整句与词块时忽略中英混排的显示用空格）
fn strip_whitespace(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// 为 Nova 生成的整句候选构造两套 span。
///
/// 两套 span 的坐标系不同，绝不能共用一份：
/// - `segment_spans`（整句分段 / 鼠标点击换词）：start/end 是**生成汉字串**的字节偏移，
///   一个汉字 3 字节，按 `byte += ch.len_utf8()` 递进。
/// - `syllable_spans`（编码行音节切分）：start/end 是**输入按键串**的字节偏移
///   （小鹤 / 自然码下每个音节 2 键）。必须沿用规则候选 `src` 的按键坐标，只把
///   显示文本换成生成汉字。若误用汉字坐标，Nova 候选成为首选后
///   `build_view_model` 会按超出 input_buffer 长度的偏移截断音节，
///   表现为「编码显示对不上」「打字过程中编码时长时短」。
/// 把规则首选的 `syllable_spans` 拆成 Nova 分段混合解码所需的逐字符对齐输入。
///
/// - 中文 span：用其全拼 `pinyin` 作为拼音步（`literal_mask=false`），span 原样保留；
/// - 英文/数字 span：逐字符展开为字面步（`literal_mask=true`），保留规范大小写（如 `Rust`/`API`），
///   每个字面字符共享该英文 span 的输入串字节区间。
///
/// 返回值 `(steps, literal_mask, aligned_spans, has_pinyin)` 三者等长，恰好对应输出文本的每个字符。
/// 纯中文输入时 `aligned_spans` 与原 `spans` 完全一致，行为与旧路径零差异；
/// 纯英文输入 `has_pinyin=false`，调用方据此跳过 Nova，保留规则引擎的规范大小写。
fn mixed_nova_input(
    spans: &[SegmentSpan],
) -> Option<(Vec<String>, Vec<bool>, Vec<SegmentSpan>, bool)> {
    let mut steps: Vec<String> = Vec::with_capacity(spans.len());
    let mut mask: Vec<bool> = Vec::with_capacity(spans.len());
    let mut aligned: Vec<SegmentSpan> = Vec::with_capacity(spans.len());
    let mut has_pinyin = false;
    for s in spans {
        if s.text.is_ascii() {
            for ch in s.text.chars() {
                steps.push(ch.to_string());
                mask.push(true);
                aligned.push(SegmentSpan::with_pinyin(
                    s.start,
                    s.end,
                    ch.to_string(),
                    s.code_key.clone(),
                    s.pinyin.clone(),
                ));
            }
        } else {
            if s.pinyin.is_empty() {
                return None;
            }
            steps.push(s.pinyin.clone());
            mask.push(false);
            aligned.push(s.clone());
            has_pinyin = true;
        }
    }
    if steps.is_empty() {
        return None;
    }
    Some((steps, mask, aligned, has_pinyin))
}

fn build_nova_candidate_spans(
    generated_text: &str,
    src_spans: &[SegmentSpan],
) -> (Vec<SegmentSpan>, Vec<SegmentSpan>) {
    let mut byte = 0usize;
    let mut segment_spans = Vec::with_capacity(src_spans.len());
    let mut syllable_spans = Vec::with_capacity(src_spans.len());
    for (ch, src) in generated_text.chars().zip(src_spans.iter()) {
        let start = byte;
        byte += ch.len_utf8();
        segment_spans.push(SegmentSpan::with_pinyin(
            start,
            byte,
            ch.to_string(),
            src.code_key.clone(),
            src.pinyin.clone(),
        ));
        syllable_spans.push(SegmentSpan::with_pinyin(
            src.start,
            src.end,
            ch.to_string(),
            src.code_key.clone(),
            src.pinyin.clone(),
        ));
    }
    (segment_spans, syllable_spans)
}

/// 把候选的分段 span 归一化为「输入串字节偏移」。
///
/// 词库候选的 `segment_spans.start/end` 本来就是输入串字节偏移；星语/Nova 候选的
/// `segment_spans` 是**候选文本字节偏移**（一个汉字 3 字节）。后者若直接拿去当输入串
/// 偏移，双拼下输入 8 字节而候选 12 字节，提交时会把尾部字截掉（「移植功能」→「移植功」）。
/// 借助 `syllable_spans`（输入串字节偏移，与候选字符一一对应）把每段映射回输入串区间。
fn candidate_input_segment_spans(cand: &Candidate, input_len: usize) -> Vec<SegmentSpan> {
    if cand.segment_spans.is_empty() {
        return Vec::new();
    }
    let text = cand.text.as_str();
    // 只有候选文本按这些偏移切片确实等于段文字时，才说明是候选文本偏移。
    let uses_text_bytes = cand.segment_spans.iter().all(|sp| {
        sp.start <= sp.end
            && sp.end <= text.len()
            && text.get(sp.start..sp.end) == Some(sp.text.as_str())
    });
    if !uses_text_bytes || cand.syllable_spans.len() != text.chars().count() {
        return cand.segment_spans.clone();
    }
    cand.segment_spans
        .iter()
        .map(|sp| {
            let start_char = text[..sp.start].chars().count();
            let end_char = start_char + sp.text.chars().count();
            let (Some(first), Some(last)) = (
                cand.syllable_spans.get(start_char),
                cand.syllable_spans.get(end_char.saturating_sub(1)),
            ) else {
                return sp.clone();
            };
            let mut mapped = sp.clone();
            mapped.start = first.start.min(input_len);
            mapped.end = last.end.min(input_len);
            mapped
        })
        .collect()
}

/// 非 Nova 候选的兜底词块：直接取词库解码给出的分词结果，转成与 Nova 词块同型的
/// 视图数据（蓝色普通块、无 share、无备选），让整句面板在异步结果到达前也有稳定样式。
fn fallback_blocks_from_candidate(cand: &Candidate) -> Vec<CandidateBlockView> {
    // 中英混输的候选文本带显示用空格（如「使用 Google 输入法」），而 `segment_spans` /
    // `segments` 的文本是不带空格的（「使用」「Google」「输入法」）。词块坐标统一按**去空白
    // 后的字符下标**计（与 Nova 的 `segment_nova_sentence` 一致），后面再由
    // `remap_blocks_to_syllable_spans` 换算成音节坐标。
    let bare: String = cand.text.chars().filter(|c| !c.is_whitespace()).collect();
    let char_len = bare.chars().count();
    if char_len == 0 {
        return Vec::new();
    }
    let mut blocks = Vec::new();
    let spans_text: String = cand.segment_spans.iter().map(|s| s.text.as_str()).collect();
    if !cand.segment_spans.is_empty() && spans_text == bare {
        // 词库候选的 `segment_spans.start/end` 是**输入串按键偏移**（不是候选文本的字节偏移），
        // 不能拿去 `byte_to_char` 换算；各段文本按顺序拼起来就是候选文本，直接按字数累加下标。
        let mut idx = 0usize;
        for s in &cand.segment_spans {
            if s.text.is_empty() {
                continue;
            }
            let end = (idx + s.text.chars().count()).min(char_len);
            if end <= idx {
                continue;
            }
            blocks.push(CandidateBlockView {
                text: s.text.clone(),
                start: idx,
                end,
                ..Default::default()
            });
            idx = end;
        }
    }
    if blocks.is_empty() && !cand.segments.is_empty() && cand.segments.concat() == bare {
        let mut idx = 0usize;
        for seg in &cand.segments {
            if seg.is_empty() {
                continue;
            }
            let n = seg.chars().count();
            let end = (idx + n).min(char_len);
            if end <= idx {
                continue;
            }
            blocks.push(CandidateBlockView {
                text: seg.clone(),
                start: idx,
                end,
                ..Default::default()
            });
            idx = end;
        }
    }
    if blocks.is_empty() {
        blocks.push(CandidateBlockView {
            text: cand.text.clone(),
            start: 0,
            end: char_len,
            ..Default::default()
        });
    }
    blocks
}

/// 备选文本占几个音节：非 ASCII 字符逐字算一个音节，连续 ASCII 字母/数字整段算一个音节
/// （对应中英混输里的英文词，如 `Google` 只占 `google` 一个音节），空白不计。
/// 纯中文时等于字数；用它代替 `chars().count()` 才能在混输句子里正确定位备选覆盖区间。
fn alt_syllable_len(text: &str) -> usize {
    let mut count = 0usize;
    let mut in_ascii_run = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            in_ascii_run = false;
        } else if ch.is_ascii() {
            if !in_ascii_run {
                count += 1;
                in_ascii_run = true;
            }
        } else {
            in_ascii_run = false;
            count += 1;
        }
    }
    count
}

/// 把词块的字符下标区间换算成音节下标区间（就地修改）。
///
/// 混输时一个英文词在候选文本里占多个字符（如 `Google` 6 个字符），但在编码行
/// `syllable_spans` 里只算一个音节（`code_key="google"`）；中文仍是一字一音节。
/// 词块坐标来自 Nova 的字符切分（`segment_nova_sentence` 按无空格文本字符下标），
/// 而 Tab / 方向键焦点、备选、iOS 词块栅格对齐都按音节坐标索引；不换算的话
/// `syl_idx >= block.start && syl_idx < block.end` 会整体错位，表现为切到某段编码
/// 却显示另一段的候选。纯中文一字一音节时换算结果是恒等变换。
fn remap_blocks_to_syllable_spans(
    blocks: &mut [CandidateBlockView],
    syllable_spans: &[SegmentSpan],
) {
    if blocks.is_empty() || syllable_spans.is_empty() {
        return;
    }
    // 字符下标 → 音节下标：按各音节在候选文本中占的字数展开（中文 1，英文词为词长）。
    let mut char_to_syl: Vec<usize> = Vec::new();
    for (si, sp) in syllable_spans.iter().enumerate() {
        let n = sp.text.chars().count().max(1);
        for _ in 0..n {
            char_to_syl.push(si);
        }
    }
    let max_char = char_to_syl.len();
    if max_char == 0 {
        return;
    }
    for b in blocks.iter_mut() {
        let start = b.start.min(max_char - 1);
        let end_char = b.end.saturating_sub(1).min(max_char - 1);
        let new_start = char_to_syl[start];
        let new_end = char_to_syl[end_char] + 1;
        b.start = new_start;
        b.end = new_end.max(new_start + 1);
    }
}

/// 从候选表里移除文本命中 `texts` 的项，用于把词库候选让位给 Nova 的同文本版本。
/// 保留第一个命中项之后的所有项原顺序，去重不改其它候选的相对次序。
fn dedup_candidates_against_texts(candidates: &mut Vec<Candidate>, texts: &std::collections::HashSet<String>) {
    candidates.retain(|c| !texts.contains(&c.text));
}

/// 触屏点音节改字时的候选排布：先 4 个同音单字，再 1~2 个多字词，其余保持引擎原顺序。
/// 只调整这一路径的候选表；键盘方向键移动、空格默认首选与普通打字都不受影响。
fn reorder_local_candidates_for_syllable_pick(candidates: Vec<Candidate>) -> Vec<Candidate> {
    if candidates.is_empty() {
        return candidates;
    }
    let is_hanzi_text = |c: &Candidate| {
        !c.text.is_empty()
            && c.tag != emoji::EMOJI_TAG
            && !c.text.chars().any(|ch| ch.is_ascii() || ch.is_whitespace())
    };
    let is_single = |c: &Candidate| c.text.chars().count() == 1 && is_hanzi_text(c);
    let is_multi = |c: &Candidate| c.text.chars().count() > 1 && is_hanzi_text(c);

    let mut picked = vec![false; candidates.len()];
    let mut out = Vec::with_capacity(candidates.len());

    let mut singles = 0;
    for (i, cand) in candidates.iter().enumerate() {
        if singles >= 4 {
            break;
        }
        if is_single(cand) {
            picked[i] = true;
            out.push(cand.clone());
            singles += 1;
        }
    }
    let mut multis = 0;
    for (i, cand) in candidates.iter().enumerate() {
        if multis >= 2 {
            break;
        }
        if !picked[i] && is_multi(cand) {
            picked[i] = true;
            out.push(cand.clone());
            multis += 1;
        }
    }
    for (i, cand) in candidates.into_iter().enumerate() {
        if !picked[i] {
            out.push(cand);
        }
    }
    out
}

/// 把 Nova 生成器算出的词块转成与平台无关、可 IPC 序列化的视图数据。
/// pinned / focused 是会话层才知道的状态，在这里补上；颜色仍由平台按语义 flag 决定。
fn to_candidate_block_views(
    blocks: &[NovaBlock],
    text: &str,
    active_syllable: Option<usize>,
    pinned_ranges: &[(usize, usize)],
) -> Vec<CandidateBlockView> {
    let char_len = text.chars().count();
    blocks
        .iter()
        .map(|b| {
            // 词块只要与用户锁定的字符区间相交就标 pinned：锁定后模型可能把所选字与相邻字
            // 合成一个新块（如「那」被覆盖后与「用」并成「那用」），全包含判定会漏标，
            // 表现为改选后的块没有锁定色、置信度看着也不像模型仍在生效。
            let pinned = pinned_ranges
                .iter()
                .any(|&(s, e)| b.start < e && b.end > s);
            let focused = active_syllable.is_some_and(|idx| idx >= b.start && idx < b.end);
            CandidateBlockView {
                text: b.text.clone(),
                start: b.start.min(char_len),
                end: b.end.min(char_len),
                confidence: b.confidence as f32,
                alternatives: b
                    .alternatives
                    .iter()
                    .map(|a| CandidateBlockAlternative {
                        text: a.text.clone(),
                        confidence: a.confidence as f32,
                        from: None,
                    })
                    .collect(),
                pinned,
                focused,
                corrected: b.corrected,
                uncertain: b.uncertain,
            }
        })
        .collect()
}

/// 按用户词把 Nova 切出的相邻词块合并成整块。
///
/// 星语 `split_blocks` 查 `dicts.has_word` 与 `learned.has`（用户学习词），用户词整词成块；
/// 本引擎 `NovaGenerator` 只持有编译词库、不含用户词，于是用户词（如专名「星语」）在规则阶段
/// 能成整块，Nova 结果回来后却被重新拆成单字/二字词，造成「先成块又被拆开」的跳变。
/// 这里在转视图块前按用户词贪心合并：从每个块起点尝试最长 2..=6 个连续块，若拼接文本与
/// 音节码同时命中同一条用户词（`syllable_code` 或 `code_key`），就合并成一个块。只改词块切分，
/// 不改整句文本，因此不影响 beam 与准确率。
/// 用户词合并成整块时的最大字数：星语 `split_blocks` 普通词块最多 3 音节，只有词库里
/// 真实存在的 4~6 字整词才允许整块显示。用户词放宽到 4 字（专名、四字短语），更长的用户词
/// （如「星语输入法」）仍按其内部更短的词（「星语」）与词库（「输入法」）切块，
/// 避免整个候选吞成一大块（块太长就没有东西可选，编码行也会跟着并成一块）。
const USER_WORD_MERGE_MAX_CHARS: usize = 4;

fn merge_user_word_blocks(
    blocks: &[NovaBlock],
    user_dict: &ime_core::user_dict::UserDict,
    spans: &[SegmentSpan],
) -> Vec<NovaBlock> {
    if blocks.is_empty() || user_dict.records.is_empty() || spans.is_empty() {
        return blocks.to_vec();
    }
    // 用户词索引：text -> 允许的音节码集合（带边界 syllable_code 与无边界 code_key）
    let mut user_words: std::collections::HashMap<&str, Vec<&str>> = std::collections::HashMap::new();
    for rec in user_dict.records.values() {
        if rec.text.chars().count() < 2 {
            continue;
        }
        let codes = user_words.entry(rec.text.as_str()).or_default();
        if let Some(sc) = rec.syllable_code.as_deref() {
            codes.push(sc);
        }
        if !rec.code_key.is_empty() {
            codes.push(rec.code_key.as_str());
        }
    }
    if user_words.is_empty() {
        return blocks.to_vec();
    }
    let matches_user_word = |from: usize, to: usize| -> bool {
        let start = blocks[from].start;
        let end_char = blocks[to - 1].end;
        if start >= end_char || end_char > spans.len() {
            return false;
        }
        let text: String = blocks[from..to].iter().map(|b| b.text.as_str()).collect();
        let Some(codes) = user_words.get(text.as_str()) else {
            return false;
        };
        let syllables = &spans[start..end_char];
        let flat: String = syllables.iter().map(|s| s.pinyin.as_str()).collect();
        let bounded: String = syllables
            .iter()
            .map(|s| s.pinyin.as_str())
            .collect::<Vec<_>>()
            .join("'");
        codes.iter().any(|c| *c == flat || *c == bounded)
    };
    // 所有命中用户词的字符区间：用于清掉模型按编译词库词频打的「纠错」标记（紫块）。
    // 用户词是用户自己选定/上屏过的写法，不应被当成模型改错的字而永远显示紫色。
    let mut user_ranges: Vec<(usize, usize)> = Vec::new();
    for i in 0..blocks.len() {
        for j in (i + 1..=blocks.len().min(i + 6)).rev() {
            if matches_user_word(i, j) {
                user_ranges.push((blocks[i].start, blocks[j - 1].end));
                break;
            }
        }
    }
    let in_user_word = |b: &NovaBlock| {
        user_ranges
            .iter()
            .any(|&(s, e)| b.start >= s && b.end <= e)
    };

    let mut out = Vec::with_capacity(blocks.len());
    let mut i = 0;
    while i < blocks.len() {
        let mut end = i + 1;
        // 已锁定（pinned）的块必须保持独立：用户手动选的字/词单独成块，既不能被相邻用户词
        // 吞并，也不能跨过锁定边界合并，否则整个候选会并成一块、编码行跟着合成一整块。
        if !blocks[i].pinned {
            for j in (i + 2..=blocks.len().min(i + 6)).rev() {
                if blocks[i..j].iter().any(|b| b.pinned) {
                    continue;
                }
                let chars: usize = blocks[i..j].iter().map(|b| b.text.chars().count()).sum();
                if chars > USER_WORD_MERGE_MAX_CHARS {
                    continue;
                }
                if matches_user_word(i, j) {
                    end = j;
                    break;
                }
            }
        }
        if end == i + 1 {
            let mut b = blocks[i].clone();
            if in_user_word(&b) {
                b.corrected = false;
            }
            out.push(b);
        } else {
            let merged = &blocks[i..end];
            let text: String = merged.iter().map(|b| b.text.as_str()).collect();
            let merged_chars = text.chars().count();
            let confidence = merged
                .iter()
                .map(|b| b.confidence)
                .fold(f64::INFINITY, f64::min);
            let mut alternatives = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for b in merged {
                for alt in &b.alternatives {
                    // 合并前各子块（常是单字块）自带的备选只对应它覆盖的那一小段
                    // （如「星语」两字合并后残留「性 / 欲 / 与」等单字备选），不能当成
                    // 整个用户词的备选；只保留与合并后整词等长的备选，避免把单字备选
                    // 顶掉词库里真正的同音词（性欲 / 星雨 / 幸运）。
                    if alt.text.chars().count() != merged_chars {
                        continue;
                    }
                    if seen.insert(alt.text.clone()) {
                        alternatives.push(alt.clone());
                    }
                }
            }
            alternatives.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
            out.push(NovaBlock {
                text,
                start: merged[0].start,
                end: merged[merged.len() - 1].end,
                confidence,
                alternatives,
                pinned: merged.iter().any(|b| b.pinned),
                focused: merged.iter().any(|b| b.focused),
                corrected: false,
                uncertain: merged.iter().any(|b| b.uncertain),
            });
        }
        i = end;
    }
    out
}

/// 把用户锁定的词块覆盖到 Nova 生成的整句上：返回「替换后的整句文本」与「替换后的词块」。
///
/// `pinned` 的键是输入串的字节起点，值是 (字节终点, 用户选的字)。`spans` 是规则首选的音节
/// 切分（每项的 start/end 是输入串字节偏移，与生成文本的第 i 个字符一一对应）。
/// 覆盖后模型对**未锁定**音节的推荐与打分全部保留，锁定段强制用用户选字，块边界按音节重映射，
/// 从而既不会把用户改选的字覆盖回去，也不会因为锁词让模型整体失效（置信度全 0%）。
fn apply_pins_to_nova_candidate(
    generated: &NovaCandidate,
    spans: &[SegmentSpan],
    pinned: &std::collections::HashMap<usize, (usize, String)>,
    rule_text: Option<&str>,
    lexicon: &ime_lexicon::CompiledLexicon,
    user_dict: &ime_core::user_dict::UserDict,
) -> NovaCandidate {
    if pinned.is_empty() || generated.text.chars().count() != spans.len() {
        return generated.clone();
    }
    let gen_chars: Vec<char> = generated.text.chars().collect();
    let rule_chars: Vec<char> = rule_text.unwrap_or("").chars().collect();
    let rule_aligned = rule_chars.len() == spans.len();

    // 规则重解（decode_with_pins）的尾部只有落在「多字词」里时才可信（用户词/词库词）。
    // 否则规则引擎丢掉整词上下文后常退化成高频散字（选「星」后把「语输入法」解成「与输入法」），
    // 此时应保留 Nova 模型给出的尾部，而不是用更差的规则散字覆盖。
    let mut rule_trusted = vec![false; spans.len()];
    if rule_aligned {
        for i in 0..spans.len() {
            let mut key = spans[i].pinyin.clone();
            for j in (i + 1)..spans.len() {
                key.push('\'');
                key.push_str(&spans[j].pinyin);
                let text: String = rule_chars[i..=j].iter().collect();
                let len = j - i + 1;
                let in_lexicon = lexicon
                    .syllable_trie()
                    .exact_lookup(&key)
                    .iter()
                    .filter_map(|id| lexicon.get_entry(id))
                    .any(|e| e.text() == text && e.text().chars().count() == len);
                let in_user_dict = user_dict
                    .top_user_records(&key)
                    .iter()
                    .any(|r| r.text == text && r.text.chars().count() == len);
                if in_lexicon || in_user_dict {
                    for slot in rule_trusted.iter_mut().take(j + 1).skip(i) {
                        *slot = true;
                    }
                }
            }
        }
    }

    // 先为每个音节解析出它所属的 pin（字节区间覆盖该音节）。一个 pin 只在其覆盖的
    // 第一个音节上输出用户选字，其余被覆盖音节输出空串，避免选字重复。
    // pin 的字数按星语 choose 语义等于覆盖音节数；不足/超出时截补到音节数，保证
    // 替换后「一字一音节」，下游 build_nova_candidate_spans 的 zip 不变形。
    // 未锁定音节优先取规则引擎 `decode_with_pins` 的结果：它已把 pin 段冻结为上文并重解
    // 后续编码（对齐星语 nova_pins + nova_open_from 的「选词后重新解码一遍」）。否则沿用
    // Nova 对整句的旧生成，选「像」后 xk yu 仍显示旧字、不会刷新成「星语」。
    let mut syllable_text: Vec<String> = Vec::with_capacity(spans.len());
    let mut syllable_pin: Vec<Option<(usize, String)>> = Vec::with_capacity(spans.len());
    let mut seen_pin_starts: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for (i, span) in spans.iter().enumerate() {
        let hit = pinned
            .iter()
            .find(|(s, (e, _))| **s <= span.start && span.end <= *e);
        match hit {
            Some((&pin_start, (_, text))) => {
                let first = seen_pin_starts.insert(pin_start);
                if first {
                    let covered = spans
                        .iter()
                        .filter(|sp| pin_start <= sp.start && sp.end <= pinned.get(&pin_start).map(|(e, _)| *e).unwrap_or(0))
                        .count()
                        .max(1);
                    let mut chars: Vec<char> = text.chars().collect();
                    chars.truncate(covered);
                    while chars.len() < covered {
                        chars.push(gen_chars.get(i).copied().unwrap_or(' '));
                    }
                    syllable_text.push(chars.into_iter().collect());
                    syllable_pin.push(Some((pin_start, text.clone())));
                } else {
                    syllable_text.push(String::new());
                    syllable_pin.push(None);
                }
            }
            None => {
                let ch = if rule_aligned && rule_trusted[i] {
                    rule_chars[i]
                } else {
                    gen_chars.get(i).copied().unwrap_or_else(|| rule_chars.get(i).copied().unwrap_or(' '))
                };
                syllable_text.push(ch.to_string());
                syllable_pin.push(None);
            }
        }
    }
    let new_text: String = syllable_text.concat();

    // 音节下标 → 替换后字符下标；块原 start/end 是音节下标，按此重映射。
    let mut syl_char_start = Vec::with_capacity(spans.len() + 1);
    let mut cursor = 0usize;
    for t in &syllable_text {
        syl_char_start.push(cursor);
        cursor += t.chars().count();
    }
    syl_char_start.push(cursor);
    let chars: Vec<char> = new_text.chars().collect();

    // 按 pin 边界 + 词库真实词重切块（不再沿用 Nova 原块边界）。星语选单字备选后，
    // 选中的编码会收缩成独立单字块（如 xl xk yu 选「像」→「像 / 星语」），若沿用原
    // 2 音节块边界，「像」会和 xk 的字并成一块，后续刷新也看不出来。
    let syl_keys: Vec<String> = spans
        .iter()
        .enumerate()
        .map(|(i, s)| {
            // 中英混输时英文/数字被 mixed_nova_input 展开成逐字符字面步，aligned span 的
            // pinyin 沿用整个英文词（如 "windows" 7 字节）；而 segment_nova_sentence 识别
            // ASCII 原子段要求 syllables[i] 恰好是单个 ASCII 字符（len() == 1）。若沿用整词
            // pinyin，英文段既成不了原子段、又因含 ASCII 被禁止参与词库 DP，整句无解会退化成
            // 一整块，pin 后就变成「pin 前整块 / 选中字 / pin 后整块」。这里对字面步用字符本身。
            if chars.get(i).is_some_and(|c| c.is_ascii()) {
                chars[i].to_string()
            } else {
                s.pinyin.clone()
            }
        })
        .collect();
    let word_spans = ime_ai::nova::segment_nova_sentence(lexicon, &syl_keys, &chars);
    let mut cuts = std::collections::BTreeSet::new();
    cuts.insert(0usize);
    cuts.insert(spans.len());
    for (a, b) in word_spans {
        cuts.insert(a);
        cuts.insert(b);
    }
    for i in 0..spans.len() {
        if syllable_pin[i].is_some() {
            if i == 0 || syllable_pin[i - 1].is_none() {
                cuts.insert(i);
            }
            if i + 1 == spans.len() || syllable_pin[i + 1].is_none() {
                cuts.insert(i + 1);
            }
        }
    }
    let cuts: Vec<usize> = cuts.into_iter().collect();
    let mut out_blocks = Vec::new();
    for win in cuts.windows(2) {
        let (bs, be) = (win[0], win[1]);
        if be <= bs {
            continue;
        }
        let new_start = syl_char_start[bs];
        let new_end = syl_char_start[be].min(chars.len());
        if new_start >= chars.len() || new_end <= new_start {
            continue;
        }
        let text: String = chars[new_start..new_end].iter().collect();
        let pinned_flag = (bs..be).any(|i| syllable_pin[i].is_some());
        // 置信度、备选与 uncertain 从与新块重叠的原 Nova 块继承，模型打分不因锁词而失效。
        let mut confidence = f64::INFINITY;
        let mut uncertain = false;
        let mut alternatives = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for b in &generated.blocks {
            let (oa, ob) = (b.start.min(spans.len()), b.end.min(spans.len()));
            if oa < be && ob > bs {
                confidence = confidence.min(b.confidence);
                uncertain |= b.uncertain;
                for a in &b.alternatives {
                    if seen.insert(a.text.clone()) {
                        alternatives.push(a.clone());
                    }
                }
            }
        }
        if !confidence.is_finite() {
            confidence = 0.0;
        }
        alternatives.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
        out_blocks.push(NovaBlock {
            text,
            start: new_start,
            end: new_end,
            confidence,
            alternatives,
            pinned: pinned_flag,
            focused: false,
            corrected: false,
            uncertain,
        });
    }
    let mut out = generated.clone();
    out.text = new_text;
    out.blocks = out_blocks;
    out
}

/// TSF 文本输入会话状态机（遵循主流输入法标准逻辑：拼音光标移动 + 光标处直接增删改拼音 + 光标音节联动选词）
pub struct KeySession {
    pub core: ImeCoreEngine,
    pub ai: DualModeAiOrchestrator,
    /// Nova 式整句异步调度器；`None` 时完全保持原有规则 + 大模型重排路径。
    pub nova: Option<NovaScheduler>,
    /// Nova 结果就绪的 UI 唤醒回调，持久保存在会话层。
    /// 调度器会在模式切换 / 设置变更时被反复重建（`set_nova_generator`），
    /// 若回调只装在某一个调度器实例上，重建后就会丢失：异步结果写进缓存后无人发
    /// `WM_APP_AI_READY`，候选栏停在重排前的旧首选，直到下一次击键才"突然生效"。
    /// 每次安装新调度器都从这里重装，保证通知链路不随重建而断。
    nova_notify: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    /// 当前生效的内置本地模型模式（设置保存后由 `apply_persistent_config` 同步）。
    pub local_model_mode: LocalModelMode,
    /// 候选栏显示模式（由持久化配置同步）。整句模式下光标移到句中音节时保留整句候选与
    /// 词块，只按星语规则切换焦点块并展开该块的备选，而不是把候选列表换成局部音节候选。
    pub candidate_mode: CandidateMode,
    pub english_passthrough_mode: bool,
    pub input_buffer: String,
    /// 当前拼音光标在 `input_buffer` 中的字节位置 (`0..=input_buffer.len()`)
    pub cursor_pos: usize,
    /// 是否处于单音节光标聚焦选词状态（移动左右键或点击音节时激活，回到句尾时归零）
    pub cursor_syllable_mode: bool,
    /// 点击预编辑栏音节时显式指定的焦点音节。整句模式的光标是「左侧字母」语义，
    /// 点音节把光标放到音节起点会落到前一个音节上；这个覆盖值让「点 ua 就改 ua」。
    /// 方向键移动、回到句尾、清空输入时清除，键盘逐字母导航仍走原来的星语语义。
    pub explicit_focus_syllable: Option<usize>,
    /// 整句模式下当前焦点是否是「单个音节（单字）」粒度（Shift+Tab 设置）。
    /// 光标停在词块最后一个音节末尾时，`whole` 会把备选当作整词备选；
    /// 单字焦点即使停在块尾也优先列这个字的同音备选，直到方向键/点击/编辑改变焦点。
    pub nova_syllable_focus: bool,
    /// 当前光标是否因选定前缀词而自动推进至下一个未锁定音节（若是，继续输入新拼音字母时应追加到句尾，而非插入在光标处）
    pub cursor_auto_advanced: bool,
    /// 最近一次操作是否为在句中直接修改拼音字母（若是，按空格可直接将修正后的整句上屏）
    pub last_op_was_pinyin_edit: bool,
    /// 本轮输入是否因光标跳到非句首音节选词而自动锁定了光标前未手动选择的默认前缀
    pub had_auto_prefix_lock: bool,
    pub current_candidates: Vec<Candidate>,
    /// 本轮 Nova 候选的星语式词块，按候选文本索引；`build_view_model` 把它挂到可见候选上。
    nova_blocks_by_text: HashMap<String, Vec<CandidateBlockView>>,
    /// 整句模式下当前焦点块（光标左侧音节所在词块）的备选文本，由 `recompute_candidates`
    /// 按星语 `alternatives` 规则生成，`build_view_model` 把它填进焦点块的 `alternatives`。
    nova_focus_alts: Vec<CandidateBlockAlternative>,
    /// `nova_focus_alts` 所属的候选文本（首选整句）；只给这份候选的词块挂备选列，
    /// 同页其它候选不能套用同一份备选（否则「时」会显示「是」的同音备选）。
    nova_alt_target_text: String,
    /// 焦点块备选的当前页（每页 `NOVA_ALT_PAGE_SIZE` 个）；整句模式下 PageUp/PageDown 翻这个。
    nova_alt_page: usize,
    /// 上次重置备选页码时的锚点（输入串 + 焦点音节）。只有输入或焦点变了才回到第 1 页；
    /// AI 结果到达后的重算（输入与焦点不变）不能把用户正在看的备选页冲回第 1 页。
    nova_alt_page_anchor: (String, Option<usize>),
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
    /// 本轮输入第一次锁定词块时用户看到的首选整句，用来判断含锁定词块的上屏算不算主动改选
    /// （与它相同说明用户只是逐段接受了显示的结果）。没有锁定词块时为空；锁定之后又改了拼音也清空
    /// （这句话对应的是改之前的拼音），此后含锁定词块的上屏照旧按主动改选算
    pub sentence_before_pins: String,
    /// 当前首选整句合成文本
    pub last_full_sentence: String,
    /// 当前首选整句的词级片段列表
    pub last_full_segments: Vec<SegmentSpan>,
    /// 当前首选整句的逐音节区间列表
    pub last_syllable_spans: Vec<SegmentSpan>,
    /// 是否启用 AI Ghost Text 续写（按 Tab 采纳）。全局版默认关闭，避免在真实应用中劫持 Tab 键
    pub ghost_text_enabled: bool,
    /// 是否启用「上文相关的纠正记忆」：用户在某段上文下没要首选、改选了别的整词时，记住这次选择，
    /// 以后在同样的上文末尾输入同样的拼音就直接把它排在首位（标签 `[记忆·上文]`，大模型不再改动它）。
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
    /// 九宫格音节筛选栏当前展示的可选音节列表
    pub last_t9_syllables: Vec<T9SyllableOption>,
    /// 本轮是否由「点预编辑栏音节」进入局部选词：只有这条路径按 4 单字 + 2 词重排展示，
    /// 键盘光标移动 / 普通打字不变，避免改掉空格默认首选与既有回归。
    touch_pick_reorder: bool,
}

impl KeySession {
    pub fn new(core: ImeCoreEngine, ai: DualModeAiOrchestrator) -> Self {
        Self {
            core,
            ai,
            nova: None,
            nova_notify: None,
            local_model_mode: LocalModelMode::Off,
            candidate_mode: CandidateMode::Traditional,
            english_passthrough_mode: false,
            input_buffer: String::new(),
            cursor_pos: 0,
            cursor_syllable_mode: false,
            explicit_focus_syllable: None,
            nova_syllable_focus: false,
            cursor_auto_advanced: false,
            last_op_was_pinyin_edit: false,
            had_auto_prefix_lock: false,
            current_candidates: Vec::new(),
            nova_blocks_by_text: HashMap::new(),
            nova_focus_alts: Vec::new(),
            nova_alt_target_text: String::new(),
            nova_alt_page: 0,
            nova_alt_page_anchor: (String::new(), None),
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
            sentence_before_pins: String::new(),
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
            last_t9_syllables: Vec::new(),
            touch_pick_reorder: false,
        }
    }

    /// 安装 Nova 式拼音约束整句生成器（自动改为异步调度）。未安装时不改变任何现有行为。
    pub fn set_nova_generator(&mut self, generator: Option<NovaGenerator>) {
        self.nova = generator.map(NovaScheduler::new);
        if self.nova.is_some() {
            // 安装 Nova 调度器即进入星语 GPT-2 模式：`recompute_candidates` 依赖该标志把
            // 模型整句提到首位。Windows 服务启动时只装了生成器、没走 apply_persistent_config，
            // 曾导致 local_model_mode 停在 Off —— Nova 被当成补充候选排在词库后面，
            // 首屏显示词库首选（如「握」「测试」），移动光标后才看到 Nova 词块。
            self.local_model_mode = LocalModelMode::NovaGpt2;
        }
        self.reinstall_nova_notify();
    }

    /// 直接安装已经配置好通知回调的 Nova 调度器。
    pub fn set_nova_scheduler(&mut self, scheduler: Option<NovaScheduler>) {
        self.nova = scheduler;
        if self.nova.is_some() {
            self.local_model_mode = LocalModelMode::NovaGpt2;
        }
        self.reinstall_nova_notify();
    }

    /// 把持久保存的 UI 唤醒回调装到当前调度器上。
    /// 调度器每次重建后都要调用，否则 Nova 异步结果算完也无人通知候选窗刷新。
    fn reinstall_nova_notify(&self) {
        if let (Some(nova), Some(callback)) = (self.nova.as_ref(), self.nova_notify.as_ref()) {
            nova.set_notify_callback(Arc::clone(callback));
        }
    }

    /// Nova 整句结果是否仍在后台计算。
    pub fn nova_result_pending(&self) -> bool {
        self.nova.as_ref().is_some_and(|n| n.result_pending())
    }

    /// 注册 Nova 结果就绪后的 UI 唤醒回调。
    /// 同时持久保存：即便之后调度器被重建，新实例也会自动重装该回调。
    pub fn set_nova_notify_callback(&mut self, callback: Arc<dyn Fn() + Send + Sync>) {
        if let Some(nova) = self.nova.as_ref() {
            nova.set_notify_callback(Arc::clone(&callback));
        }
        self.nova_notify = Some(callback);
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
        // 打字时间线诊断：取消/清空时丢弃当前句子计时。
        typing_log::cancelled();
        self.reset_input_state();
        self.pending_ghost_text = None;
    }

    /// 导出当前未上屏组合的快照；当前没有正在组合的输入时返回 `None`
    pub fn composition_snapshot(&self) -> Option<CompositionSnapshot> {
        if self.input_buffer.is_empty() {
            return None;
        }
        let mut pinned_segments: Vec<(usize, usize, String)> = self
            .pinned_segments
            .iter()
            .map(|(&s, (e, text))| (s, *e, text.clone()))
            .collect();
        pinned_segments.sort_by_key(|&(s, _, _)| s);
        let mut t9_locked_syllables: Vec<(usize, usize, String)> = self
            .t9_locked_syllables
            .iter()
            .map(|(&s, (e, syl))| (s, *e, syl.clone()))
            .collect();
        t9_locked_syllables.sort_by_key(|&(s, _, _)| s);
        Some(CompositionSnapshot {
            input_buffer: self.input_buffer.clone(),
            cursor_pos: self.cursor_pos.min(self.input_buffer.len()),
            cursor_syllable_mode: self.cursor_syllable_mode,
            cursor_auto_advanced: self.cursor_auto_advanced,
            last_op_was_pinyin_edit: self.last_op_was_pinyin_edit,
            had_auto_prefix_lock: self.had_auto_prefix_lock,
            touch_edit_range: self.touch_edit_range,
            pinned_segments,
            t9_locked_syllables,
            sentence_before_pins: self.sentence_before_pins.clone(),
            // 快照会落盘，不带输入框里光标前的文字（隐私）；恢复时由宿主先按当前输入框设置上文
            host_context: None,
            t9_mode: Some(self.t9_mode),
        })
    }

    /// 从快照恢复未上屏的组合并重算候选；快照为空、非法或与当前布局（全键盘/九宫格）不匹配时返回 `None`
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
        if snapshot_is_t9 != self.t9_mode {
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
        for (s, e, text) in snapshot.pinned_segments {
            let overlaps = self
                .pinned_segments
                .iter()
                .any(|(&ps, &(pe, _))| s < pe && ps < e);
            if s < e && e <= n && !text.is_empty() && !overlaps {
                self.pinned_segments.insert(s, (e, text));
            }
        }
        for (s, e, syl) in snapshot.t9_locked_syllables {
            let overlaps = self
                .t9_locked_syllables
                .iter()
                .any(|(&ps, &(pe, _))| s < pe && ps < e);
            if s < e && e <= n && !syl.is_empty() && !overlaps {
                self.t9_locked_syllables.insert(s, (e, syl));
            }
        }
        self.sentence_before_pins = snapshot.sentence_before_pins;
        if let Some(ctx) = snapshot.host_context {
            self.set_context_before_cursor(&ctx);
        }
        self.recompute_candidates();
        Some(self.build_view_model())
    }

    /// 切换双拼方案。组合中会立即按新方案重算候选
    pub fn set_shuangpin(&mut self, scheme: ime_core::ShuangpinScheme) {
        if self.core.shuangpin == scheme {
            return;
        }
        self.core.shuangpin = scheme;
        if !self.input_buffer.is_empty() {
            self.recompute_candidates();
        }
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

    /// 当前正在组合的缓冲是否为九宫格数字输入
    #[inline]
    pub fn is_t9_composing(&self) -> bool {
        ime_core::t9::is_t9_input(&self.input_buffer)
    }

    /// 判断当前九宫格待提交结果是否混入了内部兜底原始数字（例如空音节无匹配时的 `"6 8 6"` 或 `"你 6 8 6"`）。
    /// 九宫格只有显式上划数字或数字页点按才会输出数字，组合态的空格/回车/选词绝不能把内部数字编码静默提交。
    fn is_t9_raw_digit_fallback(&self, text: &str, spans: &[SegmentSpan]) -> bool {
        if !self.is_t9_composing() {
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
            if self.pinned_segments.is_empty() {
                self.sentence_before_pins.clear();
            }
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

    /// 空闲态结合光标前上文（Bigram + 个人习惯 + 高频起手词）预测可直接点选的联想词列表
    pub fn predict_idle_candidates(&self, limit: usize) -> Vec<String> {
        self.core
            .predict_next_words(self.context_before_cursor(), limit)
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

    /// 写入个人词库 / 上文改选时使用的编码键。
    ///
    /// 双拼模式下 `input_buffer` 是原始按键串（如 `tadehzxr`），直接按按键记账会把 `hz`、`xr`、
    /// `tadehzxrzihc` 这类按键串写进用户词库；之后它们被当作拼音码参与匹配，会让 Nova 拿
    /// `hz` 去查自然码 charmap 得到「黑」，或让整句编码下误存单字（`tadehzxrzihc -> 号`）顶掉整句。
    /// 这里统一把双拼按键解成全拼（以 `'` 连接，如 `ta'de'hou'xuan`），`UserDict::normalize_key`
    /// 会再归一化成 `tadehouxuan`，与全拼输入/词库边对齐。全拼模式原样返回。
    fn memory_code_for(&self, raw_code: &str, spans: &[SegmentSpan]) -> String {
        if self.core.shuangpin == ShuangpinScheme::None {
            return raw_code.to_string();
        }
        if let Some(syls) =
            ime_core::decode_shuangpin_slice(raw_code, 0, raw_code.len(), self.core.shuangpin)
        {
            if !syls.is_empty() {
                return syls
                    .into_iter()
                    .map(|(_, _, p)| p)
                    .collect::<Vec<_>>()
                    .join("'");
            }
        }
        let pinyins: Vec<&str> = spans
            .iter()
            .map(|s| s.pinyin.as_str())
            .filter(|p| {
                !p.is_empty()
                    && p.bytes().all(|b| b.is_ascii_lowercase())
                    && ime_core::pinyin::is_valid_or_alias_syllable(p)
            })
            .collect();
        if !pinyins.is_empty() {
            return pinyins.join("'");
        }
        raw_code.to_string()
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

    /// 整句模式下的焦点音节：照搬星语 `focused_index` —— 光标**左侧**那个字母所在的音节
    /// （光标停在哪两个音节之间，焦点就是前一个音节所在的词块）。光标在句尾且未进入
    /// 音节模式时没有焦点（由总览块显示备选）。光标在最左端时焦点落在第一个音节。
    pub fn sentence_focus_syllable(&self) -> Option<usize> {
        if self.input_buffer.is_empty() || self.last_syllable_spans.is_empty() {
            return None;
        }
        if self.touch_syllable_editing && self.touch_edit_range.is_some() {
            return None;
        }
        // 点击音节时光标落在该音节起点，而整句焦点按「光标左侧字母」算会落到前一个
        // 音节（点 ua 却在改 li）。点击路径显式记住目标音节，优先用覆盖值。
        // 一旦改了拼音（音节切分会变），覆盖值失效，回到光标语义。
        if !self.last_op_was_pinyin_edit {
            if let Some(idx) = self.explicit_focus_syllable {
                if idx < self.last_syllable_spans.len() {
                    return Some(idx);
                }
            }
        }
        if !self.cursor_syllable_mode && self.cursor_pos >= self.input_buffer.len() {
            return None;
        }
        let pos = self
            .cursor_pos
            .saturating_sub(1)
            .min(self.input_buffer.len().saturating_sub(1));
        self.last_syllable_spans
            .iter()
            .position(|s| s.start <= pos && pos < s.end)
            .or_else(|| {
                self.last_syllable_spans
                    .iter()
                    .rposition(|s| s.start <= pos)
            })
            .or(Some(0))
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

    /// 触屏模式下当前点选音节占用的字节数；未点选音节时返回 0。
    /// 用于判断继续输入字母改写该音节后是否超过总长度上限。
    pub fn tapped_syllable_byte_len(&self) -> usize {
        if !self.on_tapped_syllable() {
            return 0;
        }
        self.active_syllable_index()
            .and_then(|i| self.last_syllable_spans.get(i))
            .map(|s| {
                let start = s.start.min(self.input_buffer.len());
                let end = s.end.min(self.input_buffer.len());
                end.saturating_sub(start)
            })
            .unwrap_or(0)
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
        // 整句模式点音节：显式记住目标音节，否则「光标左侧字母」会把焦点算到前一个音节，
        // 表现为「点 ua 却只出 li/前一块的备选，ua 没法改」。方向键导航会清掉这个覆盖值。
        self.explicit_focus_syllable = if self.candidate_mode == CandidateMode::Sentence {
            Some(syl_idx.min(self.last_syllable_spans.len().saturating_sub(1)))
        } else {
            None
        };
        self.nova_syllable_focus = false;
        // 触屏点音节改字：本轮局部候选按「4 单字 + 2 词 + 其余原序」重排（键盘方向键不触发）。
        self.touch_pick_reorder = true;
        self.cursor_auto_advanced = false;
        self.last_op_was_pinyin_edit = false;
        self.had_auto_prefix_lock = false;
        self.full_sentence_selected = false;
        self.current_page = 0;
        self.selected_candidate_index = 0;
        self.recompute_candidates();
    }

    /// 按候选文本取 Nova 词块。中英混输的规则候选文本带显示用空格（如「我再使用 Rust 的语言」），
    /// 而 Nova 生成文本不带空格，精确 key 会漏掉、退回「整句一整块」的兜底块；这里再按去空白
    /// 文本查一次，让混输候选也能拿到按英文词 / 中文词切好的真实词块。
    fn nova_blocks_for_text(&self, text: &str) -> Option<Vec<CandidateBlockView>> {
        self.nova_blocks_by_text
            .get(text)
            .or_else(|| {
                let bare = strip_whitespace(text);
                (bare != text)
                    .then(|| self.nova_blocks_by_text.get(&bare))
                    .flatten()
            })
            .cloned()
            .filter(|blocks| !blocks.is_empty())
    }

    /// 整句面板当前首选整句的词块（与 `recompute_candidates` 的焦点块来源一致）。
    fn nova_focus_blocks(&self) -> Vec<CandidateBlockView> {
        let Some(first) = self.current_candidates.first() else {
            return Vec::new();
        };
        let mut blocks = self
            .nova_blocks_for_text(&first.text)
            .unwrap_or_else(|| fallback_blocks_from_candidate(first));
        remap_blocks_to_syllable_spans(&mut blocks, &first.syllable_spans);
        blocks
    }

    /// 把整句焦点落到第 `syl_idx` 个音节末尾（光标在编码后面）。
    /// `char_level = true` 表示单字粒度（Shift+Tab）：即使停在词块尾也优先列该字备选；
    /// `false` 表示整词粒度（Tab）：光标停在块尾，列整词备选（星语 whole 语义）。
    fn focus_nova_syllable_end(&mut self, syl_idx: usize, char_level: bool) -> bool {
        let Some(span) = self.last_syllable_spans.get(syl_idx).cloned() else {
            return false;
        };
        let len = self.input_buffer.len();
        self.cursor_pos = span.end.min(len);
        self.touch_edit_range = None;
        self.cursor_syllable_mode = true;
        self.explicit_focus_syllable = Some(syl_idx);
        self.nova_syllable_focus = char_level;
        self.cursor_auto_advanced = false;
        self.last_op_was_pinyin_edit = false;
        self.had_auto_prefix_lock = false;
        self.full_sentence_selected = false;
        self.current_page = 0;
        self.selected_candidate_index = 0;
        self.recompute_candidates();
        true
    }

    /// 整句模式 Tab：参考星语 `jump_block`，在候选词块之间向后跳，光标停在词块编码末尾，
    /// 高亮该块并展开它的备选。没有焦点时从第一个词块开始；到最后一个词块后回到第一个（循环）。
    pub fn nova_focus_next_block(&mut self) -> KeyAction {
        let blocks = self.nova_focus_blocks();
        if blocks.is_empty() || self.last_syllable_spans.is_empty() {
            return KeyAction::EatAndUpdateUi(self.build_view_model());
        }
        let current = self
            .sentence_focus_syllable()
            .and_then(|syl| blocks.iter().position(|b| syl >= b.start && syl < b.end));
        let target_idx = match current {
            None => 0,
            // 到末块后回到第一块，形成循环（与 Shift+Tab 的音节循环对称）
            Some(i) => (i + 1) % blocks.len(),
        };
        let block = blocks[target_idx].clone();
        let last_syl = block
            .end
            .saturating_sub(1)
            .min(self.last_syllable_spans.len() - 1);
        self.focus_nova_syllable_end(last_syl, false);
        KeyAction::EatAndUpdateUi(self.build_view_model())
    }

    /// 整句模式 Shift+Tab：在单个音节的编码之间向后跳，光标停在音节编码末尾，
    /// 高亮所在词块并优先展开该音节的单字备选。没有焦点时从第一个音节开始；
    /// 当前是 Tab 聚焦的整词（光标停在块尾）时先进入该词块第一个字；到最后一个音节后回到第一个（循环）。
    pub fn nova_focus_next_syllable(&mut self) -> KeyAction {
        let total = self.last_syllable_spans.len();
        if total == 0 {
            return KeyAction::EatAndUpdateUi(self.build_view_model());
        }
        let target = match self.sentence_focus_syllable() {
            None => 0,
            Some(syl) => {
                let blocks = self.nova_focus_blocks();
                let block = blocks.iter().find(|b| syl >= b.start && syl < b.end);
                let at_block_end = block.is_some_and(|b| {
                    let block_end_byte = self
                        .last_syllable_spans
                        .get(b.end.saturating_sub(1))
                        .map(|sp| sp.end)
                        .unwrap_or(0);
                    syl + 1 == b.end && self.cursor_pos >= block_end_byte
                });
                // Tab 聚焦整词（光标停在块尾、非单字粒度）：先进入该词块第一个字。
                if at_block_end && !self.nova_syllable_focus {
                    block
                        .map(|b| b.start.min(total - 1))
                        .unwrap_or((syl + 1) % total)
                } else {
                    // 到末音节后回到第一个，循环
                    (syl + 1) % total
                }
            }
        };
        self.focus_nova_syllable_end(target, true);
        KeyAction::EatAndUpdateUi(self.build_view_model())
    }

    /// 星语式快速替换：把第 `visible_idx` 条候选的词块锁成 `alt_text`，后续整句重算会保留这个选择
    /// （等价于星语 `NOVA_ACTION_PIN`）。`from` 是备选起始音节（`start..end` 内的字符下标），
    /// 备选只覆盖 `from .. from + alt_text 字数` 个音节（星语 `alt.from`/`alt.to`）：
    /// 光标音节的单字备选只换那一个字，更长的组词（如「候选字」）连后面词块一起替换。
    pub fn replace_nova_block(
        &mut self,
        visible_idx: usize,
        start: usize,
        end: usize,
        from: usize,
        alt_text: &str,
    ) -> bool {
        let global = self.current_page * self.page_size + visible_idx;
        let Some(cand) = self.current_candidates.get(global).cloned() else {
            return false;
        };
        // `start/end/from` 都是音节坐标（与词块 remap 后一致），不能拿候选文本字数校验：
        // 中英混输时「使用 Google 输入法」13 字符（含空格）却只有 6 个音节，旧校验会直接
        // 判失败，导致混输句子里选任何备选都没反应。
        let total_syls = cand.syllable_spans.len();
        if start >= end || end > total_syls || total_syls == 0 {
            return false;
        }
        let alt_syls = alt_syllable_len(alt_text);
        if alt_syls == 0 || alt_syls > 8 {
            return false;
        }
        let from = if from >= start && from < end { from } else { start };
        let eff_end = (from + alt_syls).min(total_syls);
        if eff_end <= from {
            return false;
        }
        let (Some(first), Some(last)) = (
            cand.syllable_spans.get(from),
            cand.syllable_spans.get(eff_end - 1),
        ) else {
            return false;
        };
        let (s, e) = (first.start, last.end);
        if self.sentence_before_pins.is_empty() {
            self.sentence_before_pins = cand.text.clone();
        }
        // 照搬星语 nova_tree_keys.choose 的焦点推进：聚焦在整块上选了整块（或更长的词）、
        // 或光标就在块尾时，选完焦点挪到右边下一块（下一块的黄色焦点），刚锁定的块只留
        // pinned（绿）；在块中间选单字时焦点留在原块继续改同一个词。
        let was_focused_on_block = self
            .sentence_focus_syllable()
            .is_some_and(|syl| syl >= start && syl < end);
        let cursor_at_block_end = self
            .last_syllable_spans
            .get(end.saturating_sub(1))
            .is_some_and(|sp| self.cursor_pos >= sp.end);
        let advance_focus = was_focused_on_block
            && (eff_end > end
                || (from == start && (eff_end == end || cursor_at_block_end)));
        self.pinned_segments
            .retain(|&ps, value| value.0 <= s || ps >= e);
        self.pinned_segments.insert(s, (e, alt_text.to_string()));
        self.current_page = 0;
        self.selected_candidate_index = 0;
        if advance_focus {
            let next_pos = self.next_unpinned_offset_from(e);
            if next_pos < self.input_buffer.len() {
                self.cursor_pos = next_pos;
                self.cursor_syllable_mode = true;
                self.cursor_auto_advanced = true;
                self.explicit_focus_syllable = self
                    .last_syllable_spans
                    .iter()
                    .position(|sp| sp.start <= next_pos && next_pos < sp.end)
                    .or_else(|| {
                        self.last_syllable_spans
                            .iter()
                            .position(|sp| sp.start >= next_pos)
                    });
            } else {
                self.cursor_pos = self.input_buffer.len();
                self.cursor_syllable_mode = false;
                self.cursor_auto_advanced = false;
                self.explicit_focus_syllable = None;
            }
            self.last_op_was_pinyin_edit = false;
        } else if self.cursor_pos >= self.input_buffer.len() {
            // 光标本来就在句尾（无焦点，如总览块/点击备选）时保持无焦点。
            self.cursor_syllable_mode = false;
            self.explicit_focus_syllable = None;
        }
        self.full_sentence_selected = false;
        self.recompute_candidates();
        true
    }

    /// 整句面板按数字键（或点击备选格）选备选，语义照搬星语 `choose()`：
    /// 备选覆盖整段输入（如单字/单音节词的备选列）时直接上屏该备选；
    /// 只覆盖句子中某一段时把它锁成该段继续组句（等价 `NOVA_ACTION_PIN`）。
    pub fn pick_nova_choice(
        &mut self,
        visible_idx: usize,
        start: usize,
        end: usize,
        from: usize,
        alt_text: &str,
    ) -> KeyAction {
        let global = self.current_page * self.page_size + visible_idx;
        let Some(cand) = self.current_candidates.get(global).cloned() else {
            return KeyAction::EatAndUpdateUi(self.build_view_model());
        };
        let char_len = cand.text.chars().count();
        let alt_len = alt_text.chars().count();
        if alt_len == 0 {
            return KeyAction::EatAndUpdateUi(self.build_view_model());
        }
        let total_syls = cand.syllable_spans.len();
        let alt_syls = alt_syllable_len(alt_text);
        let from = if from >= start && from < end { from } else { start };
        // 星语：备选从整段输入开头起、正好覆盖整段输入（alt.from == 0 且 alt.to == #input）
        // 时直接上屏该备选；否则只固定它覆盖的那一段继续组句。
        // 混输候选的文本带空格、英文词占多个字符却只有一个音节，所以按音节数比，
        // 不能按文本字数比（否则整句备选永远走不到直接上屏分支）。
        let covers_whole = if total_syls > 0 {
            from == 0 && alt_syls == total_syls
        } else {
            from == 0 && alt_len == char_len
        };
        if covers_whole {
            let code = self.input_buffer.clone();
            let record_code = self.memory_code_for(&code, &cand.syllable_spans);
            let text = alt_text.to_string();
            self.ai.invalidate_cache_for_pinyin(&code);
            if text.chars().count() <= 4 {
                self.core.commit_candidate_ex(&record_code, &text, None, true);
            }
            self.reset_input_state();
            self.append_history(&text);
            let ghost = self.predict_ghost();
            self.pending_ghost_text = ghost.clone();
            return KeyAction::EatAndCommit {
                committed_text: text,
                ghost_text: ghost,
            };
        }
        self.replace_nova_block(visible_idx, start, end, from, alt_text);
        KeyAction::EatAndUpdateUi(self.build_view_model())
    }

    /// 鼠标点击回到整句模式（或按 End 键跳回拼音末尾）
    pub fn return_cursor_to_end(&mut self) {
        self.cursor_pos = self.input_buffer.len();
        self.touch_edit_range = None;
        self.cursor_syllable_mode = false;
        self.explicit_focus_syllable = None;
        self.nova_syllable_focus = false;
        self.cursor_auto_advanced = false;
        self.last_op_was_pinyin_edit = false;
        self.had_auto_prefix_lock = false;
        self.full_sentence_selected = false;
        self.current_page = 0;
        self.selected_candidate_index = 0;
        self.recompute_candidates();
    }

    /// 返回从 `from_pos` 起第一个未被 `pinned_segments` 覆盖的字节位置（若直至句尾均已锁定则返回 `self.input_buffer.len()`）
    pub fn next_unpinned_offset_from(&self, from_pos: usize) -> usize {
        let n = self.input_buffer.len();
        let mut pos = from_pos.min(n);
        while let Some((&_s, &(e, _))) = self
            .pinned_segments
            .iter()
            .find(|(&s, &(e, _))| s <= pos && pos < e)
        {
            if e > pos {
                pos = e.min(n);
            } else {
                break;
            }
        }
        while pos < n && self.input_buffer.as_bytes()[pos] == b'\'' {
            pos += 1;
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
        let mut out = String::new();
        let mut pos = 0usize;
        for (s, e, txt) in pins {
            if s > pos {
                out.push_str(&self.input_buffer[pos..s]);
            }
            if s >= pos {
                out.push_str(txt);
                pos = e;
            }
        }
        if pos < n {
            out.push_str(&self.input_buffer[pos..n]);
        }
        out
    }

    /// 当在位置 `pos` 插入 `delta` 字节时，平移 `pos` 之后的已锁定分词块，并清除被插入点切开的锁定块
    fn shift_pins_on_insert(&mut self, pos: usize, delta: usize) {
        // 拼音改了：锁定之前记下的整句对应的是改之前的拼音，不能再拿来比较
        self.sentence_before_pins.clear();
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
        self.t9_sidebar_hint_pos = None;
    }

    /// 当删除位置 `del_idx` 处的 1 个字节时，平移其后的已锁定分词块，并解除包含被删字母的锁定块
    fn shift_pins_on_delete(&mut self, del_idx: usize) {
        // 同 `shift_pins_on_insert`：拼音改了，锁定之前记下的整句作废
        self.sentence_before_pins.clear();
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
        self.t9_sidebar_hint_pos = None;
    }

    fn reset_input_state(&mut self) {
        // 每次输入结束（上屏、取消、删空）都经过这里：把这次输入期间学到的东西交给个人词库的写盘线程。
        // 学习接口本身只改内存，所以一次输入不管学了几条，至多在这里取一份快照；没有改动时是空操作
        self.core.flush_user_dict();
        // 一句输入结束后必须丢弃 Nova 的跨击键缓存（beam_reuse / word_reuse / 结果缓存）。
        // 否则下一句会复用上一句前缀的 beam 节点与分数，出现「其前五大」被写成「七千五大」
        // 这类字形偏差——缓存键只含模型+上文，不含音节序列，跨句天然不安全。
        // 用 reset_for_new_sentence（清缓存 + 发 Cancel），不 reset 前缀树，避免动到在途持久节点。
        if !self.input_buffer.is_empty() {
            if let Some(nova) = self.nova.as_ref() {
                nova.reset_for_new_sentence();
            }
        }
        self.input_buffer.clear();
        self.cursor_pos = 0;
        self.touch_edit_range = None;
        self.cursor_syllable_mode = false;
        self.explicit_focus_syllable = None;
        self.nova_syllable_focus = false;
        self.touch_pick_reorder = false;
        self.cursor_auto_advanced = false;
        self.last_op_was_pinyin_edit = false;
        self.had_auto_prefix_lock = false;
        self.full_sentence_selected = false;
        self.current_candidates.clear();
        self.pinned_segments.clear();
        self.t9_locked_syllables.clear();
        self.t9_soft_anchors.clear();
        self.t9_sidebar_hint_pos = None;
        self.last_t9_syllables.clear();
        self.sentence_before_pins.clear();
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
                // 打字时间线诊断：记录按键（句子第一键会初始化计时）。
                typing_log::key_pressed(&ch.to_string(), &self.input_buffer);
                self.pending_ghost_text = None;
                self.full_sentence_selected = false;
                // 拼音内容要变了：焦点回到光标/新切分语义，不沿用旧的显式焦点。
                self.explicit_focus_syllable = None;
                self.nova_syllable_focus = false;
                // 触屏模式下点选某个错误音节（如把 mei 输成 nei 后点选 nei）再按字母键时，
                // 直接删除被选中的音节，在原处改写新输入的拼音内容，并记录改写区间供界面持续高亮
                let mut started_touch_overwrite = false;
                if ch != '\'' && self.on_tapped_syllable() {
                    if let Some(syl_span) = self
                        .active_syllable_index()
                        .and_then(|i| self.last_syllable_spans.get(i).cloned())
                    {
                        let start = syl_span.start.min(self.input_buffer.len());
                        let end = syl_span.end.min(self.input_buffer.len());
                        if start < end {
                            self.input_buffer.drain(start..end);
                            for del_idx in (start..end).rev() {
                                self.shift_pins_on_delete(del_idx);
                            }
                        }
                        self.cursor_pos = start;
                        started_touch_overwrite = true;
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
                    self.last_op_was_pinyin_edit = false;
                    self.current_page = 0;
                    self.selected_candidate_index = 0;
                    self.recompute_candidates();
                    return KeyAction::EatAndUpdateUi(self.build_view_model());
                }
                let pos = self.cursor_pos.min(self.input_buffer.len());
                let delta = ch.len_utf8();
                let was_in_middle = pos < self.input_buffer.len();
                self.input_buffer.insert(pos, ch);
                self.shift_pins_on_insert(pos, delta);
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
                self.explicit_focus_syllable = None;
                self.nova_syllable_focus = false;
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
                        if self.pinned_segments.is_empty() {
                            self.sentence_before_pins.clear();
                        }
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
                        // 锁定全部撤销：下次锁定时重新记下那时看到的整句
                        self.sentence_before_pins.clear();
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
                self.explicit_focus_syllable = None;
                self.nova_syllable_focus = false;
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
                // 整句模式照搬星语 `nova_tree_keys.lua`（action == "letter", step < 0）：
                // ← 每次只移动一个字母编码；没有焦点时先落到最后一个字母前（#input - 1），
                // 焦点块由 `sentence_focus_syllable` 按光标左侧字母所在音节决定，逐音节往左移。
                if self.candidate_mode == CandidateMode::Sentence {
                    let len = self.input_buffer.len();
                    let target = if self.cursor_syllable_mode {
                        self.cursor_pos.min(len).saturating_sub(1)
                    } else {
                        len.saturating_sub(1)
                    };
                    self.cursor_pos = target.min(len);
                    self.touch_edit_range = None;
                    self.cursor_syllable_mode = true;
                    // 方向键回到「光标左侧字母」语义，清掉点音节的显式焦点。
                    self.explicit_focus_syllable = None;
                    self.nova_syllable_focus = false;
                    self.cursor_auto_advanced = false;
                    self.last_op_was_pinyin_edit = false;
                    self.full_sentence_selected = false;
                    self.current_page = 0;
                    self.selected_candidate_index = 0;
                    self.recompute_candidates();
                    return KeyAction::EatAndUpdateUi(self.build_view_model());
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
                self.explicit_focus_syllable = None;
                self.nova_syllable_focus = false;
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
                // 整句模式照搬星语（action == "letter"）：没有焦点时 → 不动作；
                // 有焦点时每次向右移动一个字母，移出句尾后取消焦点。
                if self.candidate_mode == CandidateMode::Sentence {
                    if !self.cursor_syllable_mode {
                        return KeyAction::EatAndUpdateUi(self.build_view_model());
                    }
                    let len = self.input_buffer.len();
                    let was_at_end = self.cursor_pos >= len;
                    self.cursor_pos = (self.cursor_pos + 1).min(len);
                    self.cursor_syllable_mode = !was_at_end;
                    self.touch_edit_range = None;
                    // 点选焦点只在光标仍停留在该音节「内部」时有效；方向键走出这个音节后
                    // 回到星语「光标左侧字母」语义。注意右边界是开区间：cursor == sp.end
                    // 时左侧字母已属于下一个音节，不能再多保留一步（回归测试曾抓到这个
                    // 差一错误：点 ua 后按两次 → 到 pos=6 焦点仍卡在 ua）。
                    self.explicit_focus_syllable = self.explicit_focus_syllable.filter(|&i| {
                        self.last_syllable_spans.get(i)
                            .is_some_and(|sp| self.cursor_pos > sp.start && self.cursor_pos < sp.end)
                    });
                    self.nova_syllable_focus = false;
                    self.last_op_was_pinyin_edit = false;
                    self.cursor_auto_advanced = false;
                    self.full_sentence_selected = false;
                    self.current_page = 0;
                    self.selected_candidate_index = 0;
                    self.recompute_candidates();
                    return KeyAction::EatAndUpdateUi(self.build_view_model());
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
                self.explicit_focus_syllable = None;
                self.nova_syllable_focus = false;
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
                self.explicit_focus_syllable = None;
                self.nova_syllable_focus = false;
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
                self.explicit_focus_syllable = None;
                self.nova_syllable_focus = false;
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
                let raw = self.format_raw_with_pins();
                self.reset_input_state();
                self.append_history(&raw);
                KeyAction::EatAndCommit {
                    committed_text: raw,
                    ghost_text: None,
                }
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
                // 星语整句面板：Tab 在候选词块之间快速切换焦点（高亮词块与编码、显示备选、光标到块尾）。
                if self.candidate_mode == CandidateMode::Sentence {
                    return self.nova_focus_next_block();
                }
                // 经典候选列表：按 Tab 直接跳选列表中的第一个纯英文候选（方便快速切英文）
                if let Some(eng_pos) = self
                    .current_candidates
                    .iter()
                    .position(|c| c.text.is_ascii())
                {
                    return self.commit_candidate_global_index(eng_pos);
                }
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::ShiftTab => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                // 星语整句面板：Shift+Tab 在单个音节的编码之间快速切换焦点（显示该字备选、光标到音节尾）。
                if self.candidate_mode == CandidateMode::Sentence {
                    return self.nova_focus_next_syllable();
                }
                KeyAction::PassThrough
            }
            VirtualKey::PageDown => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                // 整句模式：面板只显示词块与备选列，翻页键翻备选列（星语 AddAlternatives 可翻页），
                // 不再翻经典候选页——否则会把面板正在展示的整句/词块换成别的候选。
                if self.candidate_mode == CandidateMode::Sentence {
                    let pages = self
                        .nova_focus_alts
                        .len()
                        .div_ceil(NOVA_ALT_PAGE_SIZE)
                        .max(1);
                    if pages > 1 {
                        self.nova_alt_page = (self.nova_alt_page + 1).min(pages - 1);
                    }
                } else {
                    self.full_sentence_selected = false;
                    let max_page = self.current_candidates.len().saturating_sub(1) / self.page_size;
                    if self.current_page < max_page {
                        self.current_page += 1;
                        self.selected_candidate_index = 0;
                    }
                }
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::PageUp => {
                if self.input_buffer.is_empty() {
                    return KeyAction::PassThrough;
                }
                if self.candidate_mode == CandidateMode::Sentence {
                    self.nova_alt_page = self.nova_alt_page.saturating_sub(1);
                } else {
                    self.full_sentence_selected = false;
                    self.current_page = self.current_page.saturating_sub(1);
                    self.selected_candidate_index = 0;
                }
                KeyAction::EatAndUpdateUi(self.build_view_model())
            }
            VirtualKey::Other(_) => KeyAction::PassThrough,
        }
    }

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

    /// 供个人词库学习使用的纯净小写拼音串：九宫格模式下从解码后的音节表或候选 `preedit` 提取真实拼音（不把数字串写进词库）
    fn learning_code_for_span(&self, start: usize, end: usize, preedit_hint: Option<&str>) -> String {
        if !self.is_t9_composing() {
            let n = self.input_buffer.len();
            let raw = &self.input_buffer[start.min(n)..end.min(n)];
            // 双拼下个人词库仍按全拼音节记（与全拼共用同一份记忆，切回全拼也能召回）
            if self.core.shuangpin != ime_core::ShuangpinScheme::None {
                if let Some(key) = ime_core::pinyin::decode_shuangpin_key(raw, self.core.shuangpin) {
                    return key.chars().filter(|c| c.is_ascii_alphabetic()).collect();
                }
            }
            return raw.to_string();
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

    pub fn forget_visible_candidate(
        &mut self,
        visible_index: usize,
    ) -> (bool, CandidateWindowViewModel) {
        let global_idx = self.current_page * self.page_size + visible_index;
        let removed = match self.current_candidates.get(global_idx).cloned() {
            Some(cand) => self.forget_candidate_memory(&cand),
            None => false,
        };
        if removed {
            self.ai.invalidate_cache_for_pinyin(&self.input_buffer);
            self.current_page = 0;
            self.selected_candidate_index = 0;
            self.recompute_candidates();
            self.core.flush_user_dict();
        }
        (removed, self.build_view_model())
    }

    /// 这条候选对应的全部个人记忆键 `(code, text)`。删词与「能不能删」共用同一套计算，
    /// 避免两处判断漂移：表情 / 无编码 / 无法归一化的候选返回空列表。
    fn candidate_memory_keys(&self, cand: &Candidate) -> Vec<(String, String)> {
        // 表情只上屏、从不记入个人词库
        if cand.tag == emoji::EMOJI_TAG {
            return Vec::new();
        }
        // [联想补全] 记的是补全词自己的完整全拼，不是当前输入串
        if cand.tag == "[联想补全]" {
            let full_pinyin: String = cand
                .preedit
                .chars()
                .filter(|c| c.is_ascii_alphabetic())
                .map(|c| c.to_ascii_lowercase())
                .collect();
            return if full_pinyin.is_empty() {
                Vec::new()
            } else {
                vec![(full_pinyin, cand.text.clone())]
            };
        }
        let n = self.input_buffer.len();
        let consumed = cand.consumed_len.min(n);
        if consumed == 0 {
            return Vec::new();
        }
        let code = self.input_buffer[..consumed].to_string();
        let record_code = self.memory_code_for(&code, &cand.syllable_spans);
        let mut keys = vec![(record_code.clone(), cand.text.clone())];
        // 兼容旧版本按双拼原始按键写入的记录（如 `tadehzxrzihc -> 号`、`hzxr -> 候选`）
        if record_code != code {
            keys.push((code.clone(), cand.text.clone()));
        }
        // 多段候选上屏时按段记过（见 commit_candidate_global_index），逐段一并清掉
        if cand.segment_spans.len() > 1 {
            for span in &cand.segment_spans {
                if span.text.is_empty() || span.start >= span.end || span.end > n {
                    continue;
                }
                let seg_code = self.input_buffer[span.start..span.end].to_string();
                let seg_record = self.memory_code_for(&seg_code, std::slice::from_ref(span));
                if seg_record != record_code {
                    keys.push((seg_record, span.text.clone()));
                }
                if seg_code != code {
                    keys.push((seg_code, span.text.clone()));
                }
            }
        }
        keys
    }

    fn forget_candidate_memory(&mut self, cand: &Candidate) -> bool {
        let mut removed = false;
        for (code, text) in self.candidate_memory_keys(cand) {
            removed |= self.core.forget_user_word(&code, &text);
        }
        removed
    }

    /// 只读判断当前页第 `visible_index` 个候选是否有个人记忆可删（长按候选先问「能不能删」）。
    /// 不修改、不重算、不写盘——和 [`Self::forget_visible_candidate`] 共用 `candidate_memory_keys`。
    pub fn can_forget_visible_candidate(&self, visible_index: usize) -> bool {
        let global_idx = self.current_page * self.page_size + visible_index;
        self.current_candidates.get(global_idx).is_some_and(|cand| {
            self.candidate_memory_keys(cand)
                .iter()
                .any(|(code, text)| self.core.has_user_word(code, text))
        })
    }

    /// 星语整句长按某词块 / 备选对应的个人记忆键 `(code, text)`。
    /// `[start_syl, end_syl)` 是词块覆盖的音节下标（与 `nova_block_alt_pool` 同坐标），
    /// `text` 是被长按的文本。按 `last_syllable_spans` 折算输入串字节区间，
    /// 再走与经典候选同一套 `memory_code_for` 归一化，兼容全拼与双拼原始按键记录。
    fn nova_block_memory_keys(
        &self,
        start_syl: usize,
        end_syl: usize,
        text: &str,
    ) -> Vec<(String, String)> {
        let text = text.trim();
        if text.is_empty() || start_syl >= end_syl {
            return Vec::new();
        }
        let spans = &self.last_syllable_spans;
        if end_syl > spans.len() {
            return Vec::new();
        }
        let (Some(first), Some(last)) = (spans.get(start_syl), spans.get(end_syl - 1)) else {
            return Vec::new();
        };
        let (s, e) = (first.start, last.end);
        if s >= e || e > self.input_buffer.len() {
            return Vec::new();
        }
        let code = self.input_buffer[s..e].to_string();
        let record_code = self.memory_code_for(&code, &spans[start_syl..end_syl]);
        let text = text.to_string();
        let mut keys = vec![(record_code.clone(), text.clone())];
        if record_code != code {
            keys.push((code, text));
        }
        keys
    }

    /// 只读判断星语整句某词块 / 备选是否有个人记忆可删（长按候选先问「能不能删」）。
    /// 不修改、不重算、不写盘，与 [`Self::forget_nova_block`] 共用 `nova_block_memory_keys`。
    pub fn can_forget_nova_block(&self, start_syl: usize, end_syl: usize, text: &str) -> bool {
        self.nova_block_memory_keys(start_syl, end_syl, text)
            .iter()
            .any(|(code, text)| self.core.has_user_word(code, text))
    }

    /// 星语整句长按「删除这个词」：删掉该词块 / 备选对应的个人记忆并重算候选。
    /// 返回是否真的删到，以及删后视图。
    pub fn forget_nova_block(
        &mut self,
        start_syl: usize,
        end_syl: usize,
        text: &str,
    ) -> (bool, CandidateWindowViewModel) {
        let mut removed = false;
        for (code, text) in self.nova_block_memory_keys(start_syl, end_syl, text) {
            removed |= self.core.forget_user_word(&code, &text);
        }
        if removed {
            self.ai.invalidate_cache_for_pinyin(&self.input_buffer);
            self.current_page = 0;
            self.selected_candidate_index = 0;
            self.recompute_candidates();
            self.core.flush_user_dict();
        }
        (removed, self.build_view_model())
    }

    /// 清空全部个人记忆（词频、自造词、搭配、上文改选）并重算候选；系统词库不受影响
    pub fn clear_user_memory(&mut self) -> CandidateWindowViewModel {
        self.core.clear_user_dict();
        self.ai.invalidate_cache_for_pinyin(&self.input_buffer);
        self.core.flush_user_dict();
        if self.is_composing() {
            self.current_page = 0;
            self.selected_candidate_index = 0;
            self.recompute_candidates();
        }
        self.build_view_model()
    }

    /// 星语词块备选池：按星语 `alternatives` 规则用词库补齐同长度词 / 更短更长词，
    /// 去重并截断到 `NOVA_ALT_POOL_MAX`。`seen` 里已有的文本（模型备选、首个候选本身）不再重复加入。
    fn fill_block_alt_pool(
        &self,
        alts: &mut Vec<CandidateBlockAlternative>,
        seen: &mut std::collections::HashSet<String>,
        first_text: &str,
        block_start: usize,
        block_len: usize,
        alt_conf: &std::collections::HashMap<String, f32>,
    ) {
        let total_syls = self.last_syllable_spans.len();
        let Some(bs) = self.last_syllable_spans.get(block_start).cloned() else {
            return;
        };
        let block_cands = self.core.query_segment_alternatives_with_context(
            &self.input_buffer,
            bs.start,
            bs.end,
            None,
            None,
        );
        let mut by_len: std::collections::HashMap<usize, Vec<String>> =
            std::collections::HashMap::new();
        // 手动添加/个人记忆里的英文词（如 `KeePass`/`PC`/`WebDAV`）不能进 `by_len`：
        // 它的字符数不是音节数，且纯 ASCII 会被当成原样字母边过滤掉，这里单独收集。
        let mut english_user_words: Vec<String> = Vec::new();
        for c in &block_cands {
            if c.text.is_empty() || c.text == first_text {
                continue;
            }
            // 纯 ASCII 候选里只放行个人记忆词条（tag `[记忆·n次]`）；晶格里的原样字母边
            // （`EnglishRaw` / `[英文大写]` / `[英文原词]` 兜底）仍不进面板备选。
            if c.text.is_ascii() {
                if c.tag.starts_with("[记忆")
                    && alt_syllable_len(&c.text) == 1
                    && !english_user_words.iter().any(|t| t == &c.text)
                {
                    english_user_words.push(c.text.clone());
                }
                continue;
            }
            let len = c.text.chars().count();
            if len == 0 || len > 3 || block_start + len > total_syls {
                continue;
            }
            let slot = by_len.entry(len).or_default();
            if slot.len() < NOVA_ALT_POOL_MAX && !slot.iter().any(|t| t == &c.text) {
                slot.push(c.text.clone());
            }
        }
        let mut add = |len: usize, limit: usize, alts: &mut Vec<CandidateBlockAlternative>| {
            let mut added = 0usize;
            if let Some(list) = by_len.get(&len) {
                for text in list {
                    if added >= limit || alts.len() >= NOVA_ALT_POOL_MAX {
                        break;
                    }
                    if !seen.insert(text.clone()) {
                        continue;
                    }
                    let confidence = alt_conf.get(text).copied().unwrap_or(0.0);
                    alts.push(CandidateBlockAlternative {
                        text: text.clone(),
                        confidence,
                        from: Some(block_start),
                    });
                    added += 1;
                }
            }
        };
        add(block_len, 8, alts);
        for other in (1..block_len).rev() {
            add(other, 2, alts);
        }
        for other in (block_len + 1)..=3 {
            add(other, 2, alts);
        }
        add(block_len, NOVA_ALT_POOL_MAX, alts);
        // 手动添加的英文词条（同一编码可有多条大小写变体）整词替换进池，最多 4 条；
        // 英文词按 `alt_syllable_len` 只占 1 个音节，`from` 与词块起点对齐。
        for text in english_user_words.into_iter().take(4) {
            if alts.len() >= NOVA_ALT_POOL_MAX {
                break;
            }
            if !seen.insert(text.clone()) {
                continue;
            }
            let confidence = alt_conf.get(&text).copied().unwrap_or(0.0);
            alts.push(CandidateBlockAlternative {
                text,
                confidence,
                from: Some(block_start),
            });
        }
    }

    /// 星语 `all_alternatives` 的 whole 分支：光标停在块尾（选中的是整词）时，
    /// 同长词列完后再补「块首音节单字」，否则停到块尾就只剩整词，前面那个字再也改不到。
    fn append_block_first_char_alts(
        &self,
        alts: &mut Vec<CandidateBlockAlternative>,
        block_start: usize,
        alt_conf: &std::collections::HashMap<String, f32>,
    ) {
        let Some(first_span) = self.last_syllable_spans.get(block_start).cloned() else {
            return;
        };
        let first_cands = self.core.query_segment_alternatives_with_context(
            &self.input_buffer,
            first_span.start,
            first_span.end,
            None,
            None,
        );
        // 当前字取块首音节自己的文本：混输句子的整句文本带空格、英文词占多字符，
        // 按 `block_start` 去索引整句字符会取到空格/错位字符。
        let current = first_span
            .text
            .chars()
            .next()
            .map(|c| c.to_string())
            .unwrap_or_default();
        for c in &first_cands {
            if alts.len() >= NOVA_ALT_POOL_MAX {
                break;
            }
            if c.text.chars().count() != 1 || c.text.chars().any(|ch| ch.is_ascii()) {
                continue;
            }
            if c.text == current {
                continue;
            }
            if alts.iter().any(|a| a.text == c.text && a.from == Some(block_start)) {
                continue;
            }
            let confidence = alt_conf.get(&c.text).copied().unwrap_or(0.0);
            alts.push(CandidateBlockAlternative {
                text: c.text.clone(),
                confidence,
                from: Some(block_start),
            });
        }
    }

    /// 按词块覆盖的音节区间 `[start_syl, end_syl)` 现算完整备选池（对齐星语 `all_alternatives`）。
    /// 点开任意词块（焦点 / 已锁定 / 纠错 / 总览块）都实时按该区间重算，而不是复用当初生成
    /// 候选时挂在该块上的静态 6 项切片：因此手动改词（如把「妈妈」改成「麻麻」）后再次点开，
    /// 备选栏会随当前词刷新，且包含被替换掉的原词（「妈妈」是 `ma ma` 的同音词，由词库补齐），
    /// 用户可以随时换回原词或在所有同音字词间切换。
    pub fn nova_block_alt_pool(
        &self,
        start_syl: usize,
        end_syl: usize,
    ) -> Vec<CandidateBlockAlternative> {
        let total_syls = self.last_syllable_spans.len();
        if start_syl >= end_syl || end_syl > total_syls {
            return Vec::new();
        }
        let Some(cand) = self.current_candidates.first() else {
            return Vec::new();
        };
        let first_text = cand.text.clone();
        let block_len = end_syl - start_syl;
        let mut blocks = self
            .nova_blocks_for_text(&first_text)
            .unwrap_or_else(|| fallback_blocks_from_candidate(cand));
        remap_blocks_to_syllable_spans(&mut blocks, &cand.syllable_spans);
        let mut alt_conf: std::collections::HashMap<String, f32> = std::collections::HashMap::new();
        let mut model_alts: Vec<CandidateBlockAlternative> = Vec::new();
        for b in &blocks {
            if b.start < end_syl && b.end > start_syl {
                for a in &b.alternatives {
                    alt_conf.entry(a.text.clone()).or_insert(a.confidence);
                    if !model_alts.iter().any(|x| x.text == a.text) {
                        model_alts.push(a.clone());
                    }
                }
            }
        }
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        // 只排除整句文本本身，不排除当前块文本（如「麻麻」），这样原词「妈妈」与当前词都在池里。
        if !first_text.is_empty() {
            seen.insert(first_text.clone());
        }
        let mut alts: Vec<CandidateBlockAlternative> = Vec::new();
        // 1) 模型给该块自带的备选（带置信度），排在最前
        for a in &model_alts {
            if alts.len() >= NOVA_ALT_POOL_MAX {
                break;
            }
            if !a.text.is_empty() && seen.insert(a.text.clone()) {
                let mut x = a.clone();
                if let Some(&c) = alt_conf.get(&x.text) {
                    x.confidence = c;
                }
                alts.push(x);
            }
        }
        // 2) 词库按块首音节补齐同长度词、更短/更长词（含被替换掉的原词等全部同音字词）
        self.fill_block_alt_pool(&mut alts, &mut seen, &first_text, start_syl, block_len, &alt_conf);
        // 3) 多字块补首音节单字，支持改第一个字（星语 whole 分支）
        if block_len > 1 {
            self.append_block_first_char_alts(&mut alts, start_syl, &alt_conf);
            let mut dedup = std::collections::HashSet::new();
            alts.retain(|a| !a.text.is_empty() && dedup.insert(a.text.clone()));
        }
        alts.truncate(NOVA_ALT_POOL_MAX);
        alts
    }

    pub fn recompute_candidates(&mut self) {
        self.cursor_pos = self.cursor_pos.min(self.input_buffer.len());
        self.nova_blocks_by_text.clear();
        self.nova_focus_alts.clear();
        self.nova_alt_target_text.clear();
        let sentence_mode = self.candidate_mode == CandidateMode::Sentence;
        let context: &str = self
            .host_context
            .as_deref()
            .unwrap_or(&self.committed_history);
        let is_t9 = self.is_t9_composing();
        let lexicon = &self.core.lexicon;
        let l1 = if is_t9 {
            self.core.decode_t9_with_pins_and_anchors(
                &self.input_buffer,
                self.active_scene,
                context,
                &self.pinned_segments,
                &self.t9_locked_syllables,
                &self.t9_soft_anchors,
            )
        } else {
            self.core.decode_with_pins(
                &self.input_buffer,
                self.active_scene,
                context,
                &self.pinned_segments,
            )
        };
        // Nova 整句生成需要的逐音节信息直接取自规则首选：双拼下 `code_key` 是按键、`pinyin` 是全拼。
        // 只在整句刚好覆盖全部输入、且每个音节都有全拼信息时才生成，避免半音节/英文混输被误约束。
        // 用户锁定词块后**仍然要走 Nova**：锁词前禁用整句生成虽能避免模型把用户改选的字
        // 覆盖回去（如打 nashiyongqilai 手动选「那 / 使用 / 起来」被改回「那是用起来」），
        // 但同时让模型彻底失效——改一个字后所有词块置信度变 0%、后续音节也不再按模型推荐。
        // 现在改为照常请求 Nova，再把每个生成结果按 pinned_segments 覆盖成「用户选字 + 模型其余推荐」，
        // 既不吞掉改选，也让模型继续参与打分与推荐（见下方 apply_pins_to_nova_candidate）。
        // 中英混输分段：中文 span 走 charmap beam，英文/数字 span 逐字符作为固定字面步注入。
        // 纯中文时 aligned_spans 与原 syllable_spans 完全一致；纯英文（has_pinyin=false）跳过 Nova。
        let nova_mixed = self.nova.as_ref().and_then(|_| {
            l1.candidates.first().and_then(|c| {
                if c.consumed_len != self.input_buffer.len() || c.syllable_spans.is_empty() {
                    return None;
                }
                let (steps, mask, aligned, has_pinyin) = mixed_nova_input(&c.syllable_spans)?;
                if !has_pinyin {
                    return None;
                }
                Some((steps, mask, aligned))
            })
        });
        let nova_spans = nova_mixed.as_ref().map(|(_, _, aligned)| aligned.clone());
        // 缓存命中时把 Nova 候选并入 L1 池，让后续 Qwen 重排一起裁决；未命中时只提交后台请求。
        let nova_hit = self.nova.as_ref().and_then(|nova| {
            nova_mixed.as_ref().and_then(|(steps, mask, _)| {
                // 打字时间线诊断：记录 Nova 请求投递时刻（用于算请求→结果耗时）。
                typing_log::nova_requested();
                nova.request_mixed(context, steps, mask)
            })
        });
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
            self.input_buffer.clone()
        };
        let code = top_pinyin_owned.as_str();
        // 规则首选（已按 pinned_segments 冻结并重解后续编码）留作锁词后未 pin 段的文本来源。
        let rule_top_text: Option<String> = l1.candidates.first().map(|c| c.text.clone());
        let mut l1_candidates = l1.candidates;
        // L1 首选是个人记忆/用户词（`[记忆·X次]`、`[记忆·上文]`）时，用户已经用上屏/改选
        // 明确教过这个词：模型整句不能把它顶掉，否则同一个编码在不同窗口（有无上文 → 模型
        // 输出不同）会给出不同首选，用户词看起来完全没生效。
        let rule_top_is_user_memory = l1_candidates
            .first()
            .is_some_and(|c| c.tag.starts_with("[记忆"));
        // 词库对整串输入本身就有「可信整词」时（完整覆盖 + 单段 + 非纠错 + 多字），用户打的很可能
        // 就是这个确定的词（地名、术语如「翻页键」）。判据与评测工具的 `first_is_exact_word` 一致。
        // 星语 beam 主路径的真正价值在多词长句的选字纠正，那些句子 L1 首选是多段整句、不会命中这里，
        // 所以此保护只作用于「整串恰好是一个词库词」的窄场景，不动 eval1 基线。
        let lexicon_exact_word: Option<String> = l1_candidates
            .first()
            .filter(|c| {
                c.consumed_len == self.input_buffer.len()
                    && c.segments.len() == 1
                    && c.text.chars().count() >= 2
                    && !c.tag.starts_with("[纠错")
            })
            .map(|c| c.text.clone());
        let mut nova_promoted: Option<String> = None;
        if let (Some(hits), Some(spans)) = (nova_hit, nova_spans.as_ref()) {
            // base_cost 取去重前的 L1 首选，保持 Nova 提权幅度与旧逻辑一致。
            let rule_top = l1_candidates.first().cloned();
            let base_cost = rule_top.as_ref().map(|c| c.l1_cost).unwrap_or(0.0);
            // 受保护的个人记忆/用户词首选文本：模型输出与它不同时不能抢首选；与它相同时
            // 保留带 `[记忆·X次]` 标签的原候选（词块另挂），不被无记忆标签的 Nova 副本替换。
            let protected_memory_text: Option<String> = if rule_top_is_user_memory {
                rule_top.as_ref().map(|c| c.text.clone())
            } else {
                None
            };
            // 模型整句是长尾整词、规则首选是高频词组合时，记下要保护的首选文本。
            let weak_rival_text = rule_top.as_ref().and_then(|top| {
                hits.first().and_then(|g| {
                    nova_is_low_freq_whole_word_rival(lexicon, g, top, spans)
                        .then(|| g.text.clone())
                })
            });
            // 装了 Nova 调度器就应走星语提权逻辑（正常由 set_nova_generator 同步模式，
            // 这里再兜底一次，避免任何路径漏设 local_model_mode 把模型整句压到词库后面）。
            let nova_gpt2_mode =
                self.local_model_mode == LocalModelMode::NovaGpt2 || self.nova.is_some();
            // 对齐星语原版 nova_lm.cc 的 `can_repick`：少于 3 个音节、且没有左侧上文时，
            // 短输入的正确写法由「词库 + 用户词频」决定，模型只标橙色/给备选，不覆盖首选。
            // 星语实测单字 68.0%→73.6%（跳过 repick 更好），1-2 音节无上下文同理。
            // 否则表现就是「先显示词库首选『是』，模型结果回来又被改成别的」的跳变。
            // 有上文（host_context / 已上屏历史）或已达 3 音节时照常让模型参与首选。
            let has_left_context = !context.trim().is_empty();
            // 中英混输时规则引擎（英文词库 + 音系学 + 中文词图联合解码）比纯中文 GPT-2 更可靠：
            // 字母段已按规范大小写定稿，字级 beam 只覆盖中文段，缺英文语义会误改相邻汉字
            // （如「我在用Rust写API」→「我在咏Rust谢API」）。因此混输句照常请求 Nova 出候选、
            // 标词块置信度与备选，但不让模型抢规则首选（对齐 can_repick 的保护语义）。
            let has_literal = spans.iter().any(|s| s.text.chars().all(|c| c.is_ascii()));
            let nova_can_repick = !has_literal && nova_can_repick(spans.len(), has_left_context);
            // 去重：Nova 生成的整句很可能与词库候选同文本（如「你在干嘛」）。
            // 先把这些文本从 L1 池移除，再用 Nova 版本插入，避免「输入法一份 + 模型一份」
            // 的重复候选；Nova 版本携带字级词块与提权后的 l1_cost，是更该展示的那一份。
            // 注意：只有模型能 repick 时才替换。短词无上文（!nova_can_repick）时词库/用户词频
            // 候选必须原样保留在原位 —— 若先移除再用高成本 Nova 版本补回，词库首选（如「测试」
            // 「文件」）会被挤到候选表尾部，等于让模型间接改掉了首选。
            let nova_texts: std::collections::HashSet<String> = hits
                .iter()
                .take(4)
                .filter(|g| {
                    g.text.chars().count() == spans.len()
                        && g.score.is_finite()
                        && protected_memory_text.as_deref() != Some(g.text.as_str())
                })
                .map(|g| g.text.clone())
                .collect();
            if nova_can_repick {
                dedup_candidates_against_texts(&mut l1_candidates, &nova_texts);
            }
            // 词块视图要的 pinned/focused 是字符下标；这里先把输入的字节区间换算成音节序号。
            // 整句模式焦点照搬星语：光标左侧音节所在词块，而不是光标右侧音节。
            let active_syllable = if sentence_mode {
                self.sentence_focus_syllable()
            } else {
                self.active_syllable_index()
            };
            let pinned_char_ranges: Vec<(usize, usize)> = self
                .pinned_segments
                .iter()
                .filter_map(|(&s, &(e, _))| {
                    let covered: Vec<usize> = spans
                        .iter()
                        .enumerate()
                        .filter(|(_, sp)| sp.start >= s && sp.end <= e)
                        .map(|(i, _)| i)
                        .collect();
                    covered
                        .first()
                        .zip(covered.last())
                        .map(|(&a, &b)| (a, b + 1))
                })
                .collect();
            let mut inserted_texts: std::collections::HashSet<String> = std::collections::HashSet::new();
            // 词库可信整词 / 个人记忆首选与模型生造句不一致时，模型候选不占用提权位
            // （base_cost - 1.0），否则即便 l2 首位不顶它，它也会在 l1 池里排在整词/用户词之前。
            // 给一个略高于首选的代价，让它留在首选之后、其它候选之前。
            let generated_is_rival = |text: &str| {
                protected_memory_text
                    .as_deref()
                    .is_some_and(|word| word != text)
                    || lexicon_exact_word
                        .as_ref()
                        .is_some_and(|word| word.as_str() != text)
                    || weak_rival_text.as_deref() == Some(text)
            };
            for (rank, hit) in hits.into_iter().take(4).enumerate() {
                if hit.text.chars().count() != spans.len() || !hit.score.is_finite() {
                    continue;
                }
                // 用户锁定词块后，把生成结果按 pin 覆盖成「用户选字 + 模型其余推荐」：
                // 模型继续打分/推荐，用户改选的字也不会被模型整句改回去。
                let generated = apply_pins_to_nova_candidate(
                    &hit,
                    spans,
                    &self.pinned_segments,
                    rule_top_text.as_deref(),
                    &self.core.lexicon,
                    &self.core.user_dict,
                );
                // 束搜索 + 词库候选可能给出同一文本（如两个 侧），同一文本只保留排位靠前的一份。
                if !inserted_texts.insert(generated.text.clone()) {
                    continue;
                }
                // 词块先按文本登记：即使候选本体沿用词库版本（短词无上文不替换），
                // UI 也能拿到模型的词块、置信度与备选列（如「测试」→ 侧视/侧室/策士）。
                // 用户词（含专名）按用户词库合并成整块，避免 Nova 回来后把规则阶段成块的用户词拆散
                let user_merged_blocks =
                    merge_user_word_blocks(&generated.blocks, &self.core.user_dict, spans);
                let block_views = to_candidate_block_views(
                    &user_merged_blocks,
                    &generated.text,
                    active_syllable,
                    &pinned_char_ranges,
                );
                self.nova_blocks_by_text
                    .insert(generated.text.clone(), block_views);
                // 模型整句与受保护的个人记忆/用户词同文本：保留带 `[记忆·X次]` 标签的原候选
                // （final_score 高、rerank 不会让模型压过它），只把模型词块挂到同文本上。
                if protected_memory_text.as_deref() == Some(generated.text.as_str()) {
                    if nova_gpt2_mode && nova_promoted.is_none() {
                        nova_promoted = Some(generated.text.clone());
                    }
                    continue;
                }
                if !nova_can_repick {
                    // 短词无上文：模型不抢首选、也不替换词库候选。
                    // 同文本的词库候选已保留在原位（词块刚挂上），直接跳过；
                    // 词库没有的模型写法作为补充候选放到池尾，不挤占前排。
                    if l1_candidates.iter().any(|c| c.text == generated.text) {
                        continue;
                    }
                    let (new_segment_spans, new_syllable_spans) =
                        build_nova_candidate_spans(&generated.text, spans);
                    let segments = generated
                        .text
                        .chars()
                        .map(|ch| ch.to_string())
                        .collect::<Vec<_>>();
                    l1_candidates.push(Candidate {
                        text: generated.text,
                        preedit: code.to_string(),
                        consumed_len: self.input_buffer.len(),
                        l1_cost: base_cost + 1.0 + rank as f32 * 0.1,
                        final_score: 0.0,
                        ai_boosted: false,
                        l1_colloc_bonus: 0.0,
                        l1_inferred_colloc_bonus: 0.0,
                        l1_reading_penalty: 0.0,
                        tag: format!(
                            "[Nova {}]",
                            self.nova
                                .as_ref()
                                .map(|n| n.config().model.as_str())
                                .unwrap_or("")
                        ),
                        pronunciation_hint: None,
                        segments,
                        segment_spans: new_segment_spans,
                        syllable_spans: new_syllable_spans,
                    });
                    continue;
                }
                if nova_gpt2_mode && nova_promoted.is_none() {
                    // 词库可信整词与模型生造整句不一致时，不把生造句提为首选；词库整词继续留在首位。
                    // 模型整句是低频长尾对手（如「忒宽了」）时同理：保护规则首选（「退款了」），
                    // 而不是把对手文本当成要提权的文本。
                    // 模型结果仍作为候选保留（带词块），用户可在整句面板里点选/翻页查看。
                    let protected_rule_text = weak_rival_text
                        .as_ref()
                        .and_then(|_| rule_top.as_ref().map(|top| top.text.clone()));
                    nova_promoted = Some(
                        protected_memory_text
                            .clone()
                            .or_else(|| {
                                lexicon_exact_word
                                    .as_ref()
                                    .filter(|word| word.as_str() != generated.text.as_str())
                                    .cloned()
                            })
                            .or(protected_rule_text)
                            .unwrap_or_else(|| generated.text.clone()),
                    );
                }
                let (new_segment_spans, new_syllable_spans) =
                    build_nova_candidate_spans(&generated.text, spans);
                let segments = generated
                    .text
                    .chars()
                    .map(|ch| ch.to_string())
                    .collect::<Vec<_>>();
                let insert_at = rank.min(l1_candidates.len());
                // Qwen 重排模式下 Nova 只作为补充候选；星语 GPT-2 模式下生成结果应优先参与首选。
                // 例外：词库已有整串可信整词（如「翻页键」），模型却生成同音生造句（「范爷减」），
                // 此时不提权模型句，让它排在整词之后，避免打完编码后正确整词反而消失。
                let nova_takes_priority = nova_gpt2_mode && !generated_is_rival(&generated.text);
                l1_candidates.insert(
                    insert_at,
                    Candidate {
                        text: generated.text,
                        preedit: code.to_string(),
                        consumed_len: self.input_buffer.len(),
                        l1_cost: if nova_takes_priority {
                            base_cost - 1.0 + rank as f32 * 0.1
                        } else {
                            base_cost + 1.0 + rank as f32 * 0.1
                        },
                        final_score: 0.0,
                        ai_boosted: false,
                        l1_colloc_bonus: 0.0,
                        l1_inferred_colloc_bonus: 0.0,
                        l1_reading_penalty: 0.0,
                        tag: format!(
                            "[Nova {}]",
                            self.nova
                                .as_ref()
                                .map(|n| n.config().model.as_str())
                                .unwrap_or("")
                        ),
                        pronunciation_hint: None,
                        segments,
                        segment_spans: new_segment_spans,
                        syllable_spans: new_syllable_spans,
                    },
                );
            }
        }
        if self.context_memory_enabled && self.pinned_segments.is_empty() {
            let n = self.input_buffer.len();
            if is_t9 {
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
                if let Some((pos, _)) = best_ctx_hit {
                    let mut item = l1_candidates.remove(pos);
                    item.tag = "[记忆·上文]".to_string();
                    item.final_score = 150.0;
                    let top_text = item.text.clone();
                    l1_candidates.insert(0, item);
                    l1_candidates.retain(|c| c.tag != "[联想补全]" || c.text.starts_with(&top_text));
                }
            } else if let Some(chosen) = user_dict.context_choice(context, code) {
                // 全键盘：用户曾在同样的上文末尾为这串拼音改选过，直接把那个词放到首位
                if let Some(pos) = l1_candidates
                    .iter()
                    .position(|c| c.consumed_len == n && c.text == chosen)
                {
                    let mut item = l1_candidates.remove(pos);
                    item.tag = "[记忆·上文]".to_string();
                    item.final_score = 150.0;
                    let top_text = item.text.clone();
                    l1_candidates.insert(0, item);
                    l1_candidates.retain(|c| c.tag != "[联想补全]" || c.text.starts_with(&top_text));
                }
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
                let mut v = user_dict.jianpin_matches(code);
                v.extend(user_dict.prefix_matches(code));
                v
            });
            user_memory(user_dict, eff_code, text, recalled)
        };
        let report = self.ai.rerank_with_user_priors(
            code,
            context,
            self.active_scene,
            l1_candidates,
            &memory,
        );

        let mut l2 = report;
        // 星语 GPT-2 模式：字对齐束搜索的首选即模型给出的整句首选，不被端侧规则重排压回后面。
        if let Some(top_text) = nova_promoted {
            if let Some(pos) = l2.candidates.iter().position(|c| c.text == top_text) {
                if pos > 0 {
                    let item = l2.candidates.remove(pos);
                    l2.candidates.insert(0, item);
                }
            }
        }
        if let Some(first) = l2.candidates.first() {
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

        // 若光标移动到了某个拼音音节上，则候选词列表自动联动为该音节起始的候选词（与主流输入法一致）。
        // 整句模式下不替换整句候选：保留星语整句与词块，只按焦点块生成备选（星语 focused_index 语义）。
        let cursor_focus_syllable = if sentence_mode {
            self.sentence_focus_syllable()
        } else {
            self.active_syllable_index()
        };
        if let Some(syl_idx) = cursor_focus_syllable {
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
                                (txt.clone(), self.input_buffer[s..e].to_string())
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
                    self.core.query_segment_alternatives_with_context(
                        &self.input_buffer,
                        syl_span.start,
                        syl_span.end,
                        prev_entry.as_ref().map(|(_, pw)| pw.as_str()),
                        earlier_entry
                            .as_ref()
                            .map(|(ew, ec)| (ew.as_str(), Some(ec.as_str()))),
                    )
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
                let n = self.input_buffer.len();
                // 当用户已选定至少一个词块（`!self.pinned_segments.is_empty()`）、当前音节之前已无未选音节（`first_unpinned >= syl_span.start`）
                // 且当前音节之后仍有音节时，将从当前音节直到句尾的合成句（如选定「我来」后的「测试一下」，或先选定后方音节跳回句首后的完整合成句）排在第 1 位，
                // 其后依次为当前音节起始的多字词组与单字。
                if !sentence_mode
                    && syl_span.end < n
                    && !self.pinned_segments.is_empty()
                    && self.first_unpinned_offset() >= syl_span.start
                {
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
                                    l1_reading_penalty: 0.0,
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
                                        l1_reading_penalty: 0.0,
                                    },
                                );
                            }
                        }
                    }
                }
                if sentence_mode {
                    // 星语 `alternatives` / `char_alternatives`（nova_sentences.lua）：
                    //   1. 焦点块多字且光标不在块尾：先列光标音节的同音单字（只换这一个字，
                    //      非块尾时允许选当前字本身把词拆开）。**同音单字全部列出**，让翻页
                    //      看到的仍是这个音节的单字（星语实测：de 的 的/得/地/德 都在前排，
                    //      翻页继续是 de 的单字），不是被整词块备选挤到后面；
                    //   2. 同长度词（从块首音节起，最多 4 个，用于重切分）；
                    //   3. 更短长度：块长-1..1，每个长度 1 个；
                    //   4. 更长长度：块长+1..=3 音节，每个长度 1 个（如「候选」→「候选字」，
                    //      跨到后面词块一起组词供选择）；
                    //   5. 再补同长度词到总共 6 个（MAX_ALTS）。
                    // 每个备选记录自己的起始音节 `from`：选中后只固定 `from..from+字数` 这一段。
                    let mut alts: Vec<CandidateBlockAlternative> = Vec::new();
                    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
                    let first_cand = l2.candidates.first();
                    let first_text = first_cand.map(|c| c.text.clone()).unwrap_or_default();
                    let first_blocks = first_cand.map(|c| {
                        let mut blocks = self
                            .nova_blocks_for_text(&c.text)
                            .unwrap_or_else(|| fallback_blocks_from_candidate(c));
                        remap_blocks_to_syllable_spans(&mut blocks, &c.syllable_spans);
                        blocks
                    });
                    let focus_block = first_blocks.as_ref().and_then(|bs| {
                        bs.iter()
                            .find(|b| syl_idx >= b.start && syl_idx < b.end)
                            .cloned()
                    });
                    // 词库负责补齐备选条目，但 share 必须沿用 Nova 对同一写法的打分。
                    // 光标移动 / 翻页会重建 focus alts，这里若把 confidence 写成 0，
                    // UI 上整列概率就全变 0%。先把模型词块已有的置信度按文本索引起来。
                    let mut alt_conf: std::collections::HashMap<String, f32> =
                        std::collections::HashMap::new();
                    if let Some(fb) = &focus_block {
                        for a in &fb.alternatives {
                            alt_conf.entry(a.text.clone()).or_insert(a.confidence);
                        }
                    }
                    let total_syls = self.last_syllable_spans.len();
                    let block_start = focus_block
                        .as_ref()
                        .map(|b| b.start)
                        .unwrap_or(syl_idx)
                        .min(total_syls.saturating_sub(1));
                    let block_end = focus_block
                        .as_ref()
                        .map(|b| b.end)
                        .unwrap_or(syl_idx + 1)
                        .clamp(block_start + 1, total_syls.max(1));
                    let block_len = block_end.saturating_sub(block_start).max(1);
                    if !first_text.is_empty() {
                        seen.insert(first_text.clone());
                    }
                    // 光标是否正好停在焦点块末尾（星语 `whole`）：块尾时不列光标音节单字，整词优先。
                    // Shift+Tab 的单字焦点（`nova_syllable_focus`）停在块尾也要优先列该字备选。
                    let block_end_byte = self
                        .last_syllable_spans
                        .get(block_end.saturating_sub(1))
                        .map(|s| s.end)
                        .unwrap_or(self.input_buffer.len());
                    let whole = !self.nova_syllable_focus && self.cursor_pos == block_end_byte;
                    // 当前字要从**焦点块文本**里取，不能用整句文本 first_text 按
                    // `syl_idx - block_start` 索引：block_start 是音节下标，first_text 是整句，
                    // 光标在第二个词块时就会错取到整句首字（de 位置取成「干」），
                    // 于是把不相干的字当「当前字」补进单字备选。
                    let current_text = focus_block
                        .as_ref()
                        .map(|b| b.text.as_str())
                        .unwrap_or(first_text.as_str());
                    let block_chars: Vec<char> = current_text.chars().collect();
                    if !whole && block_len > 1 && syl_idx >= block_start && syl_idx < block_end {
                        let current = block_chars
                            .get(syl_idx - block_start)
                            .map(|c| c.to_string())
                            .unwrap_or_default();
                        let allow_current = syl_idx < block_end - 1;
                        let mut has_current = false;
                        let mut char_alts: Vec<String> = Vec::new();
                        // 只认「跨度精确覆盖当前音节」的 1 字候选：词库在同音节查询里还会给
                        // 从该音节起的整词（如 de → 得了/的了/德勒），不能当单字备选混进来。
                        let cover_current = |c: &Candidate| {
                            c.segment_spans.iter().all(|sp| {
                                sp.start <= syl_span.start && sp.end >= syl_span.end
                            })
                        };
                        for c in &local_cands {
                            if c.text.chars().count() != 1 || c.text.chars().any(|ch| ch.is_ascii()) {
                                continue;
                            }
                            if !cover_current(c) {
                                continue;
                            }
                            if !allow_current && c.text == current {
                                continue;
                            }
                            if c.text == current {
                                has_current = true;
                            }
                            if !char_alts.iter().any(|t| t == &c.text) {
                                char_alts.push(c.text.clone());
                            }
                            if char_alts.len() >= NOVA_ALT_POOL_MAX {
                                break;
                            }
                        }
                        if allow_current
                            && !has_current
                            && !current.is_empty()
                            && !char_alts.iter().any(|t| t == &current)
                        {
                            char_alts.push(current.clone());
                        }
                        for text in char_alts {
                            // 星语：光标音节就是块首音节时，把单字备选记入 seen，避免同长度词重复。
                            if syl_idx == block_start {
                                seen.insert(text.clone());
                            }
                            let confidence = alt_conf.get(&text).copied().unwrap_or(0.0);
                            alts.push(CandidateBlockAlternative {
                                text,
                                confidence,
                                from: Some(syl_idx),
                            });
                        }
                    }
                    // 光标在词组中间时，备选列应该是「光标音节的单字 + 该音节起的组词」。
                    // 不再把焦点词块自带的整词备选（focus_block.alternatives）整列塞进来——
                    // 那是「得了」这个词的备选（的了/德勒/干…），会混进非当前音节的「干」，
                    // 还会把 de 的同音单字挤到组词后面（星语实测前排全是 de 的单字）。
                    // 模型置信度按文本回填到已在池中的条目，不新增条目。
                    if !whole && block_len > 1 {
                        for a in alts.iter_mut() {
                            if let Some(c) = alt_conf.get(&a.text) {
                                a.confidence = *c;
                            }
                        }
                    } else if let Some(fb) = &focus_block {
                        // 光标停在块尾（选整词）：整词块备选照旧进池，保持星语 whole 语义。
                        for a in &fb.alternatives {
                            if alts.len() >= NOVA_ALT_POOL_MAX {
                                break;
                            }
                            if a.text.is_empty() || !seen.insert(a.text.clone()) {
                                continue;
                            }
                            alts.push(a.clone());
                        }
                    }
                    // 从块首音节起的词（同长度 / 更短 / 更长），对应星语 `words_from(block.first)`。
                    self.fill_block_alt_pool(
                        &mut alts,
                        &mut seen,
                        &first_text,
                        block_start,
                        block_len,
                        &alt_conf,
                    );
                    // 星语 `all_alternatives` 的 whole 分支：光标停在块尾（选中的是整词）时，
                    // 同长词列完后再补「块首音节单字」（星语 `more_chars(block.first)` +
                    // WHOLE_CHAR_RESERVE），否则停到块尾就只剩整词，前面那个字再也改不到。
                    // 放在组词之后，保持「整词在前、单字在后」的星语顺序。
                    if whole && block_len > 1 {
                        self.append_block_first_char_alts(
                            &mut alts,
                            block_start,
                            &alt_conf,
                        );
                    }
                    // 整串拼音换了焦点块时回到第 1 页，避免停在新块的越界页上；
                    // 输入与焦点都没变（如 AI 结果到达后的重算）时保留用户正在看的页码。
                    let anchor = (self.input_buffer.clone(), Some(syl_idx));
                    if self.nova_alt_page_anchor != anchor {
                        self.nova_alt_page = 0;
                        self.nova_alt_page_anchor = anchor;
                    }
                    self.nova_focus_alts = alts;
                    self.nova_alt_target_text = first_text;
                } else if !local_cands.is_empty() {
                    // 只有触屏点音节这条路径改展示顺序；此时第 0 项也是空格首选，所见即所得。
                    if self.touch_pick_reorder && self.touch_syllable_editing
                        && self.pinned_segments.is_empty()
                    {
                        local_cands = reorder_local_candidates_for_syllable_pick(local_cands);
                    }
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

        // 整句模式、光标在句尾（无焦点）：面板把备选列挂在「总览块」上（单块短词取该块；
        // 多块取第一个未固定且拿不准/被改写、带备选的块，否则第一个未固定带备选的块）。
        // 以前只有焦点态才构建备选池，句尾总览只能靠模型词块自带的几个备选，
        // 模型未返回 / HTTP 路径时整词一个备选都没有，单字同音字也没法翻页。
        if sentence_mode && cursor_focus_syllable.is_none() && self.nova_focus_alts.is_empty() {
            if let Some(first) = l2.candidates.first() {
                let first_text = first.text.clone();
                let mut blocks = self
                    .nova_blocks_for_text(&first_text)
                    .unwrap_or_else(|| fallback_blocks_from_candidate(first));
                remap_blocks_to_syllable_spans(&mut blocks, &first.syllable_spans);
                let overview_idx = if blocks.len() == 1 {
                    Some(0)
                } else {
                    blocks
                        .iter()
                        .position(|b| {
                            !b.pinned && (b.uncertain || b.corrected) && !b.alternatives.is_empty()
                        })
                        .or_else(|| {
                            blocks
                                .iter()
                                .position(|b| !b.pinned && !b.alternatives.is_empty())
                        })
                };
                if let Some(bi) = overview_idx {
                    let block = &blocks[bi];
                    let total_syls = self.last_syllable_spans.len();
                    let block_len = block
                        .end
                        .saturating_sub(block.start)
                        .max(1)
                        .min(total_syls.max(1));
                    let mut alt_conf: std::collections::HashMap<String, f32> =
                        std::collections::HashMap::new();
                    for a in &block.alternatives {
                        alt_conf.entry(a.text.clone()).or_insert(a.confidence);
                    }
                    let mut seen: std::collections::HashSet<String> =
                        std::collections::HashSet::new();
                    if !first_text.is_empty() {
                        seen.insert(first_text.clone());
                    }
                    let mut alts: Vec<CandidateBlockAlternative> = Vec::new();
                    for a in &block.alternatives {
                        if alts.len() >= NOVA_ALT_POOL_MAX {
                            break;
                        }
                        if a.text.is_empty() || !seen.insert(a.text.clone()) {
                            continue;
                        }
                        alts.push(a.clone());
                    }
                    if block_len == 1 {
                        // 单字：模型/兜底备选在前，词库同音字补到池上限，供翻页查看更多同音字。
                        self.fill_block_alt_pool(
                            &mut alts,
                            &mut seen,
                            &first_text,
                            block.start,
                            1,
                            &alt_conf,
                        );
                    } else if alts.is_empty() {
                        // 多字词且没有模型备选（模型未返回 / HTTP 路径）：用词库同长度同音词兜底。
                        // 第一遍排除纠错候选，不足 2 个再放宽，保证短词有 2–3 个备选可内联常显。
                        if let Some(bs) = self.last_syllable_spans.get(block.start).cloned() {
                            let cands = self.core.query_segment_alternatives_with_context(
                                &self.input_buffer,
                                bs.start,
                                bs.end,
                                None,
                                None,
                            );
                            for pass in 0..2 {
                                for c in &cands {
                                    if alts.len() >= 3 {
                                        break;
                                    }
                                    if c.text.chars().count() != block_len
                                        || c.text.chars().any(|ch| ch.is_ascii())
                                    {
                                        continue;
                                    }
                                    if pass == 0 && c.tag.starts_with("[纠错") {
                                        continue;
                                    }
                                    if !seen.insert(c.text.clone()) {
                                        continue;
                                    }
                                    alts.push(CandidateBlockAlternative {
                                        text: c.text.clone(),
                                        confidence: 0.0,
                                        from: Some(block.start),
                                    });
                                }
                                if alts.len() >= 2 {
                                    break;
                                }
                            }
                        }
                    }
                    if !alts.is_empty() {
                        let anchor = (self.input_buffer.clone(), None);
                        if self.nova_alt_page_anchor != anchor {
                            self.nova_alt_page = 0;
                            self.nova_alt_page_anchor = anchor;
                        }
                        self.nova_focus_alts = alts;
                        self.nova_alt_target_text = first_text;
                    }
                }
            }
        }

        self.current_candidates = l2.candidates;
        self.last_ai_hint = l2.active_semantic_hint;
        // 单字块整理：必须在 AI 重排之后做，重排会按 final_score 重排整张表
        self.regroup_partial_single_chars();
        // 表情放在 AI 重排之后：不进打分池；句中逐段选词（有固定的词块）时不插
        if self.emoji_candidates_enabled && self.pinned_segments.is_empty() {
            emoji::insert_emoji_candidates(&mut self.current_candidates, self.input_buffer.len());
        }
        // 打字时间线诊断：候选就绪（区分按键触发的规则候选 / Nova 异步修正）。
        if let Some(top) = self.current_candidates.first() {
            typing_log::candidates_ready(&top.text);
        }
    }

    /// 把「只覆盖了前几个音节的单字」收成连续的一块，多出来的挪到候选表末尾。
    ///
    /// 这类单字是分步组词的入口（打 `lishaxinqu` 想自己拼「立沙新区」，就得能选到「立」），
    /// 所以不能一路压到表尾 —— 但也不能按分数和词组混着排：`xmui`（xian'shi）里
    /// 「先/现」的分数和「县市」「现时」咬得很紧，排出来就是
    /// 「显示 现实 现时 **先 现** 先是」，单字把词组切成两截。
    ///
    /// 折中办法：单字保持原来的分数顺序，但**收成一块**放在第一个单字本来该出现的位置，
    /// 块内最多 `page_size`（上限 6）个 —— 第一页始终能选到组词要用的单字，剩下的排到表尾，
    /// 词组不再被零散单字隔开。
    ///
    /// 只收**没有覆盖整串编码**的单字（`consumed_len < n`）：敲 `xian` 时的「先」覆盖了全部
    /// 按键，它就该按分数待在最前面。个人记忆项不动 —— 用户自己选过的字，位置由记忆决定。
    fn regroup_partial_single_chars(&mut self) {
        let n = self.input_buffer.len();
        if n == 0 {
            return;
        }
        let cap = self.page_size.min(6);
        let all = std::mem::take(&mut self.current_candidates);
        let mut head: Vec<Candidate> = Vec::with_capacity(all.len());
        let mut block: Vec<Candidate> = Vec::new();
        let mut tail: Vec<Candidate> = Vec::new();
        let mut block_pos: Option<usize> = None;
        for c in all {
            let partial_single = c.consumed_len < n
                && !c.text.is_ascii()
                && c.text.chars().count() == 1
                && !c.tag.starts_with("[记忆");
            if !partial_single {
                head.push(c);
                continue;
            }
            if block.len() < cap {
                block_pos.get_or_insert(head.len());
                block.push(c);
            } else {
                tail.push(c);
            }
        }
        if let Some(pos) = block_pos {
            head.splice(pos..pos, block);
        }
        head.extend(tail);
        self.current_candidates = head;
    }

    /// 当前首选整句在拼音 `[start, end)` 上是否正好由几个完整的词块组成，拼起来（忽略显示用空格）就是 `text`。
    /// 句中选定这样的词，只是接受了整句里原来的字
    fn shown_sentence_spells(&self, start: usize, end: usize, text: &str) -> bool {
        let shown: Vec<&SegmentSpan> = self
            .last_full_segments
            .iter()
            .filter(|s| s.start >= start && s.end <= end)
            .collect();
        shown.first().is_some_and(|s| s.start == start)
            && shown.last().is_some_and(|s| s.end == end)
            && strip_whitespace(&shown.iter().map(|s| s.text.as_str()).collect::<String>())
                == strip_whitespace(text)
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
            // 这次 recompute 由 Nova 异步结果触发，候选就绪时记为「修正」。
            typing_log::begin_nova_phase();
            self.recompute_candidates();
        }
        self.build_view_model()
    }

    /// 动态应用并保存本地模型模式、AI 配置与模糊音配置。
    pub fn apply_persistent_config(&mut self, cfg: &ImePersistentConfig) {
        self.core.fuzzy_config = cfg.fuzzy_config.clone();
        self.core.shuangpin = cfg.shuangpin;
        self.set_page_size(cfg.candidate_appearance.page_size.max(1));

        let mut cfg = cfg.clone();
        cfg.normalize_model_mode();
        self.local_model_mode = cfg.local_model_mode;
        self.candidate_mode = cfg.candidate_mode;
        if cfg.local_model_mode != LocalModelMode::NovaGpt2 {
            // 切到 Qwen / 关闭时，彻底卸载 Nova 调度器，避免旧后台结果与缓存继续改候选。
            if let Some(nova) = self.nova.take() {
                nova.cancel_pending();
                nova.clear_cache();
            }
        }
        let mut llm_cfg = cfg.ai_config.clone();
        llm_cfg.sanitize_local_only();
        self.ai.cloud_client.config = llm_cfg;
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
        let full_text = self.last_full_sentence.clone();
        let full_code = self.learning_code_for_span(0, self.input_buffer.len(), None);
        let full_syl_code = self.learning_syllable_code_for_span(
            0,
            self.input_buffer.len(),
            None,
            None,
        );
        let has_pins = !self.pinned_segments.is_empty();
        // 主动改选：上屏的整句与第一次锁定之前显示的整句不同。只是逐段接受了显示的结果（选了前缀「我来」再按空格），
        // 与空格上屏没有区别
        let changed_by_user =
            has_pins && strip_whitespace(&full_text) != strip_whitespace(&self.sentence_before_pins);
        self.ai.invalidate_cache_for_pinyin(&full_code);
        self.ai.invalidate_cache_for_pinyin(&self.input_buffer);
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
        if has_pins {
            for pair in full_segments.windows(2) {
                self.core.learn_bigram(&pair[0].text, &pair[1].text);
            }
        }
        for seg in &full_segments {
            if seg.start < seg.end && seg.end <= full_code.len() {
                let seg_code = &full_code[seg.start..seg.end];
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

    fn commit_candidate_at_visible_index(&mut self, visible_idx: usize) -> KeyAction {
        let global_idx = self.current_page * self.page_size + visible_idx;
        self.commit_candidate_global_index(global_idx)
    }

    fn commit_candidate_global_index(&mut self, global_idx: usize) -> KeyAction {
        self.touch_pick_reorder = false;
        if global_idx >= self.current_candidates.len() {
            return KeyAction::EatAndUpdateUi(self.build_view_model());
        }
        let chosen = self.current_candidates[global_idx].clone();
        if self.is_t9_raw_digit_fallback(&chosen.text, &chosen.segment_spans) {
            return KeyAction::EatAndUpdateUi(self.build_view_model());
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
            self.ai.invalidate_cache_for_pinyin(&self.input_buffer);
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
        // 星语候选的 segment_spans 是候选文本字节偏移（汉字 3 字节），必须先换算回
        // 输入串字节偏移，否则双拼下会把尾部字截断（「移植功能」→「移植功」）。
        let input_spans = candidate_input_segment_spans(&chosen, n);
        let span_start = input_spans.first().map(|s| s.start).unwrap_or(0);
        let span_end = input_spans
            .last()
            .map(|s| s.end)
            .unwrap_or(chosen.consumed_len)
            .min(n);

        // 统一渐进分词锁定逻辑（无论在句尾选中「[前缀选词]」还是将光标置于某音节选词）：
        // 若选中的是局部词块（`span_start > 0 || span_end < n`），则将该词块锁定在 `pinned_segments` 中：
        // - 若全部音节均已选定（`first_unpinned >= n`），立即合成完整句子一并上屏！
        // - 若所选词块前方仍有未选音节（`first_unpinned < span_start`），立即跳回前方首个未选音节供用户选字；
        // - 否则向后推进到下一个未选音节（如选定「我来」后从 `ce shi yi xia` 开始）！
        if self.active_syllable_index().is_some() || span_start > 0 || span_end < n {
            let picked_on_tapped_syllable = self.on_tapped_syllable();
            let mut auto_preserved_t9_siblings = false;
            if !chosen.segment_spans.is_empty() {
                // 选的就是整句里这一段原来的字（如选前缀「我来」、改了前面的字之后按空格接受后面的「失败」）：
                // 只是接受了显示的结果，按空格上屏记，不算主动改选
                let accepts_shown = self.shown_sentence_spells(span_start, span_end, &chosen.text);
                if self.pinned_segments.is_empty() {
                    // 第一次锁定：记下锁定之前用户看到的整句，整句上屏时据此判断有没有改过
                    self.sentence_before_pins = self.last_full_sentence.clone();
                }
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
                for seg in &input_spans {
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
                let slice_code =
                    self.learning_code_for_span(span_start, span_end, Some(&chosen.preedit));
                let slice_syl_code = self.learning_syllable_code_for_span(
                    span_start,
                    span_end,
                    Some(&chosen.preedit),
                    Some(&chosen.syllable_spans),
                );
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
                let is_single_syllable = ime_core::pinyin::is_valid_or_alias_syllable(&slice_code)
                    || slice_code.len() <= 1
                    || chosen.text.chars().count() <= 1;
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
                self.ai.invalidate_cache_for_pinyin(&self.input_buffer);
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
            // 照搬星语 nova_focus_next：选完一块后焦点挪到右边下一块（光标放到下一个未锁定音节），
            // 刚锁定的块只留 pinned（绿），不再被「光标左侧音节」算成 focused 而显示成黄色。
            self.explicit_focus_syllable = self
                .last_syllable_spans
                .iter()
                .position(|sp| sp.start <= next_pos && next_pos < sp.end)
                .or_else(|| {
                    self.last_syllable_spans
                        .iter()
                        .position(|sp| sp.start >= next_pos)
                });
            if self.explicit_focus_syllable.is_none() && next_pos >= n {
                self.cursor_syllable_mode = false;
            }
            self.full_sentence_selected = false;
            self.current_page = 0;
            self.selected_candidate_index = 0;
            self.recompute_candidates();
            return KeyAction::EatAndUpdateUi(self.build_view_model());
        }

        let consumed = chosen.consumed_len.min(n);
        let consumed_code = self.learning_code_for_span(0, consumed, Some(&chosen.preedit));
        let consumed_syl_code = self.learning_syllable_code_for_span(
            0,
            consumed,
            Some(&chosen.preedit),
            Some(&chosen.syllable_spans),
        );
        // 按选词来学（只有一段或不超过 6 个字的整句也记下，多段时再学相邻词块的搭配和其中的词；
        // 不然只记 4 个字以内的单段词）：没要首选；或者有锁定词块（回到整句后选整句）
        let learn_as_choice = global_idx > 0 || !self.pinned_segments.is_empty();
        // 记录里算不算主动改选：没要首选；或者有锁定词块，而选中的整句与第一次锁定之前显示的不同。
        // 与原来显示的相同，说明只是逐段接受了显示的结果：照样按选词来学，只是不算主动改选
        let is_explicit = global_idx > 0
            || (!self.pinned_segments.is_empty()
                && strip_whitespace(&chosen.text) != strip_whitespace(&self.sentence_before_pins));

        if self.context_memory_enabled
            && !consumed_code.is_empty()
            && global_idx > 0
            && consumed == n
            && self.pinned_segments.is_empty()
        {
            // 用户没要首选、改选了别的整词：记住在这段上文下选的是它
            let context = self.context_before_cursor().to_string();
            self.core
                .learn_context_choice(&context, &consumed_code, &chosen.text);
        }

        self.ai.invalidate_cache_for_pinyin(&consumed_code);
        self.ai.invalidate_cache_for_pinyin(&self.input_buffer);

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
        // 打字时间线诊断：所有上屏都经过 append_history，在此结算整句。
        typing_log::committed(text);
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
        let end = (start + self.page_size).min(self.current_candidates.len());
        let visible_candidates = if start < end {
            self.current_candidates[start..end].to_vec()
        } else {
            Vec::new()
        };
        let selected_idx = if visible_candidates.is_empty() {
            0
        } else {
            self.selected_candidate_index
                .min(visible_candidates.len() - 1)
        };
        let active_syl = self.active_syllable_index();
        // 组合栏必须显示用户输入的**完整**编码。
        // `last_syllable_spans` 来自首选候选，而首选候选可能只覆盖能解码的前缀
        // （如小鹤双拼下 `dbhdjd` 首选是只吃掉 `dbh` 的「都不会」），直接拿它拼会丢掉尾部。
        // 这里以 input_buffer 为准补齐：中间的间隙与原样尾部各补一段 plain span
        // （text 留空，只有 code_key 用于显示），保证 spans 连续覆盖 [0, n)，一个字都不丢。
        // 补的段只用于显示与占位，点击时引擎侧 get 越界会安全忽略。
        let view_spans = {
            let buf = self.input_buffer.as_str();
            let n = buf.len();
            let mut spans: Vec<SegmentSpan> = Vec::with_capacity(self.last_syllable_spans.len() + 2);
            let mut cursor = 0usize;
            for s in &self.last_syllable_spans {
                let (start, end) = (s.start.min(n), s.end.min(n));
                // 空段、越界、与已覆盖区间重叠的脏数据一律跳过（正常解码不会产生）
                if start < cursor || start >= end {
                    continue;
                }
                if start > cursor {
                    spans.push(SegmentSpan::plain(
                        cursor,
                        start,
                        String::new(),
                        &buf[cursor..start],
                    ));
                }
                let mut span = s.clone();
                span.start = start;
                span.end = end;
                spans.push(span);
                cursor = end;
            }
            if cursor < n {
                spans.push(SegmentSpan::plain(cursor, n, String::new(), &buf[cursor..]));
            }
            spans
        };
        // 只有 view_spans 恰好连续覆盖 [0, n) 时才用音节串拼接（双拼下 code_key 可能是全拼展开，
        // 不能用字节数相等来判断）；否则退回原始按键串，保证组合栏一个字都不少。
        let fully_covered = {
            let mut cursor = 0usize;
            let mut ok = true;
            for s in &view_spans {
                if s.start != cursor {
                    ok = false;
                    break;
                }
                cursor = s.end;
            }
            ok && cursor == self.input_buffer.len()
        };
        let preedit = if fully_covered {
            view_spans
                .iter()
                .map(|s| s.code_key.as_str())
                .collect::<Vec<_>>()
                .join("'")
        } else {
            self.input_buffer.clone()
        };

        let mut full_sentence_parts: Vec<(String, bool)> = Vec::new();
        if self.last_full_segments.is_empty() || self.pinned_segments.is_empty() {
            if !self.last_full_sentence.is_empty() {
                full_sentence_parts.push((self.last_full_sentence.clone(), false));
            }
        } else {
            let full = self.last_full_sentence.as_str();
            let mut byte_cursor = 0usize;
            for seg in &self.last_full_segments {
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
            let (s, e) = (s.min(n), e.min(n));
            (s < e).then_some((s, e))
        });
        let mut candidate_blocks: Vec<Vec<CandidateBlockView>> = visible_candidates
            .iter()
            .map(|c| self.nova_blocks_for_text(&c.text).unwrap_or_default())
            .collect();
        // 整句模式下 Nova 是异步生成的：结果回来之前如果没有词块，UI 只能回退到传统
        // 候选列表，打字时就会在「星语面板 ↔ 传统列表」之间来回跳。这里先用词库
        // 分词给每个候选合成兜底词块（蓝色、无 share），面板样式从第一个键起就稳定，
        // Nova 结果到达后再由真实词块替换。
        let mut fallback_block_flags = vec![false; candidate_blocks.len()];
        for (i, cand) in visible_candidates.iter().enumerate() {
            if !candidate_blocks[i].is_empty() {
                continue;
            }
            let blocks = fallback_blocks_from_candidate(cand);
            if !blocks.is_empty() {
                candidate_blocks[i] = blocks;
                fallback_block_flags[i] = true;
            }
        }
        // 单字兜底：星语单字内联备选上限是首选 + 9 个备选（共 10 个）。
        // 不能只看同页其它单字候选——一页只有 5 个候选时只凑得出 4 个备选；
        // 直接从词库按当前音节查全部同音单字，取前 9 个。
        // 不只兜底块：Nova 词块（以及合并后的用户词单字块）没有备选时同样要补，
        // 否则 iOS 星语面板 / 经典候选栏内联备选只剩首选一个（传统候选模式不走整句备选池）。
        for i in 0..candidate_blocks.len() {
            if candidate_blocks[i].len() != 1 || !candidate_blocks[i][0].alternatives.is_empty() {
                continue;
            }
            let current = visible_candidates[i].text.clone();
            if current.chars().count() != 1 || current.is_ascii() {
                continue;
            }
            if visible_candidates[i].syllable_spans.len() != 1 {
                continue;
            }
            let sp = &visible_candidates[i].syllable_spans[0];
            let cands = self.core.query_segment_alternatives_with_context(
                &self.input_buffer,
                sp.start,
                sp.end,
                None,
                None,
            );
            let mut seen = std::collections::HashSet::new();
            seen.insert(current.clone());
            let mut alts: Vec<CandidateBlockAlternative> = Vec::new();
            for c in &cands {
                if alts.len() >= 9 {
                    break;
                }
                if c.text.chars().count() != 1 || c.text.chars().any(|ch| ch.is_ascii()) {
                    continue;
                }
                if !seen.insert(c.text.clone()) {
                    continue;
                }
                alts.push(CandidateBlockAlternative {
                    text: c.text.clone(),
                    confidence: 0.0,
                    from: None,
                });
            }
            if !alts.is_empty() {
                candidate_blocks[i][0].alternatives = alts;
            }
        }
        // 多字词兜底备选：模型词块未到达（或 HTTP 路径不带词块）时，用词库同长度同音词补齐，
        // 否则整词（如「测试」「文件」）在面板上完全没有备选列可展示。
        // 同样覆盖 Nova 词块：合并后的用户词块（如「星语」）只有空备选时也要按词库补等长同音词，
        // 不能只在整句模式靠 nova_focus_alts 才给备选——iOS 走传统候选模式时没有那份备选池。
        for i in 0..candidate_blocks.len() {
            let cand = &visible_candidates[i];
            // 混输候选文本带显示空格，词块坐标与音节文本都是去空白后的字符下标，按去空白字数比。
            let text_chars = cand.text.chars().filter(|c| !c.is_whitespace()).count();
            if text_chars < 2 || cand.text.is_ascii() {
                continue;
            }
            // 音节按汉字逐字对齐时才用字节区间查词库备选
            let syl_chars: usize = cand
                .syllable_spans
                .iter()
                .map(|s| s.text.chars().count())
                .sum();
            if syl_chars != text_chars {
                continue;
            }
            for block in candidate_blocks[i].iter_mut() {
                let block_len = block.end.saturating_sub(block.start);
                if !block.alternatives.is_empty() || block_len < 2 {
                    continue;
                }
                let mut byte_range: Option<(usize, usize)> = None;
                let mut cc = 0usize;
                for sp in &cand.syllable_spans {
                    let n = sp.text.chars().count();
                    let (s_char, e_char) = (cc, cc + n);
                    cc = e_char;
                    if s_char == block.start {
                        byte_range = Some((sp.start, sp.end));
                    }
                    if e_char == block.end {
                        if let Some((bs, _)) = byte_range {
                            byte_range = Some((bs, sp.end));
                        }
                        break;
                    }
                }
                let Some((bs, be)) = byte_range else {
                    continue;
                };
                let cands = self.core.query_segment_alternatives_with_context(
                    &self.input_buffer,
                    bs,
                    be,
                    None,
                    None,
                );
                // 内联备选上限（不含首选）：双字 7、三字 4、四字 3，更长词保持 3。
                // 与星语面板「首选+备选」共 10 / 8 / 5 / 4 个的口径对齐。
                let alt_limit = match block_len {
                    2 => 7,
                    3 => 4,
                    _ => 3,
                };
                let mut seen = std::collections::HashSet::new();
                seen.insert(block.text.clone());
                let mut alts: Vec<CandidateBlockAlternative> = Vec::new();
                for pass in 0..2 {
                    for c in &cands {
                        if alts.len() >= alt_limit {
                            break;
                        }
                        if c.text.chars().count() != block_len
                            || c.text.chars().any(|ch| ch.is_ascii())
                        {
                            continue;
                        }
                        if pass == 0 && c.tag.starts_with("[纠错") {
                            continue;
                        }
                        if !seen.insert(c.text.clone()) {
                            continue;
                        }
                        alts.push(CandidateBlockAlternative {
                            text: c.text.clone(),
                            confidence: 0.0,
                            from: Some(block.start),
                        });
                    }
                    // 第一遍（非纠错）已拿到 2 个就不再混入纠错候选
                    if alts.len() >= 2 {
                        break;
                    }
                }
                if !alts.is_empty() {
                    block.alternatives = alts;
                }
            }
        }
        // 混输时词块字符坐标 → 音节坐标（与编码行 `syllable_spans` / Tab 焦点一致）；
        // 必须放在上面的字符坐标兜底备选之后，否则多字词兜底按块下标查音节会错位。
        for (i, blocks) in candidate_blocks.iter_mut().enumerate() {
            if let Some(cand) = visible_candidates.get(i) {
                remap_blocks_to_syllable_spans(blocks, &cand.syllable_spans);
            }
        }
        // Nova 结果未就绪（刚锁定词块会作废缓存，异步重算要等模型回来）或未启用模型时，
        // 面板用词库兜底词块；兜底块同样要带上用户锁定的 pinned 语义，否则手动选词后
        // 词块会先变回蓝色、等异步结果回来才变绿，看起来像「手动选词不变绿」。
        if !self.pinned_segments.is_empty() {
            for (i, blocks) in candidate_blocks.iter_mut().enumerate() {
                if !fallback_block_flags.get(i).copied().unwrap_or(false) {
                    continue;
                }
                let Some(cand) = visible_candidates.get(i) else {
                    continue;
                };
                let ranges: Vec<(usize, usize)> = self
                    .pinned_segments
                    .iter()
                    .filter_map(|(&s, &(e, _))| {
                        let covered: Vec<usize> = cand
                            .syllable_spans
                            .iter()
                            .enumerate()
                            .filter(|(_, sp)| sp.start >= s && sp.end <= e)
                            .map(|(idx, _)| idx)
                            .collect();
                        covered
                            .first()
                            .zip(covered.last())
                            .map(|(&a, &b)| (a, b + 1))
                    })
                    .collect();
                if ranges.is_empty() {
                    continue;
                }
                for b in blocks.iter_mut() {
                    b.pinned = ranges.iter().any(|&(s, e)| b.start < e && b.end > s);
                }
            }
        }
        // 整句模式：按星语 focused_index 语义标记焦点块（光标左侧音节所在词块），
        // 并把该块的备选换成焦点音节/焦点块对应的候选，按左方向键时焦点从右往左逐块移动。
        // 备选允许比词块更长（如「候选」→「候选字」，选中会连后面一块一起替换），
        // 不再按块长过滤；只去重并限制每页 6 个（星语 MAX_ALTS）。
        let mut nova_inline_alts: Vec<CandidateBlockAlternative> = Vec::new();
        if self.candidate_mode == CandidateMode::Sentence {
            let focus_syl = self.sentence_focus_syllable();
            // 备选池按页切片（每页 NOVA_ALT_PAGE_SIZE 个），PageUp/PageDown 翻 nova_alt_page。
            let page_alts: Option<Vec<CandidateBlockAlternative>> = if self.nova_focus_alts.is_empty() {
                None
            } else {
                let pages = self
                    .nova_focus_alts
                    .len()
                    .div_ceil(NOVA_ALT_PAGE_SIZE)
                    .max(1);
                let page = self.nova_alt_page.min(pages - 1);
                let start = page * NOVA_ALT_PAGE_SIZE;
                let end = (start + NOVA_ALT_PAGE_SIZE).min(self.nova_focus_alts.len());
                Some(self.nova_focus_alts[start..end].to_vec())
            };
            for (ci, blocks) in candidate_blocks.iter_mut().enumerate() {
                let is_target = self.nova_alt_target_text.is_empty()
                    || visible_candidates
                        .get(ci)
                        .is_some_and(|c| c.text == self.nova_alt_target_text);
                if let Some(focus_syl) = focus_syl {
                    for b in blocks.iter_mut() {
                        b.focused = focus_syl >= b.start && focus_syl < b.end;
                    }
                    if !is_target {
                        continue;
                    }
                    let Some(fb) = blocks.iter_mut().find(|b| b.focused) else {
                        continue;
                    };
                    let Some(pool) = &page_alts else {
                        continue;
                    };
                    let mut seen = std::collections::HashSet::new();
                    seen.insert(fb.text.clone());
                    let alts: Vec<CandidateBlockAlternative> = pool
                        .iter()
                        .filter(|alt| !alt.text.is_empty() && seen.insert(alt.text.clone()))
                        .cloned()
                        .collect();
                    if !alts.is_empty() {
                        fb.alternatives = alts;
                    }
                } else {
                    // 光标在句尾（无焦点）：把总览块的备选换成按页切好的池
                    // （单块短词 / 多块里拿不准或未被固定、带备选的块）。
                    if !is_target {
                        continue;
                    }
                    let Some(pool) = &page_alts else {
                        continue;
                    };
                    let overview_idx = if blocks.len() == 1 {
                        Some(0)
                    } else {
                        blocks
                            .iter()
                            .position(|b| {
                                !b.pinned
                                    && (b.uncertain || b.corrected)
                                    && !b.alternatives.is_empty()
                            })
                            .or_else(|| {
                                blocks
                                    .iter()
                                    .position(|b| !b.pinned && !b.alternatives.is_empty())
                            })
                    };
                    let Some(bi) = overview_idx else {
                        continue;
                    };
                    let fb = &mut blocks[bi];
                    let fb_text = fb.text.clone();
                    let mut seen = std::collections::HashSet::new();
                    seen.insert(fb_text.clone());
                    let alts: Vec<CandidateBlockAlternative> = pool
                        .iter()
                        .filter(|alt| !alt.text.is_empty() && seen.insert(alt.text.clone()))
                        .cloned()
                        .collect();
                    if !alts.is_empty() {
                        fb.alternatives = alts;
                    }
                    // 单块短词（星语整句内联常显场景）：额外给出未按页切片的完整备选池，
                    // 让宿主能按用户设置的数量展示（单字默认要 7 个备选，超过每页 6 个）。
                    if blocks.len() == 1 {
                        let mut seen_inline = std::collections::HashSet::new();
                        seen_inline.insert(fb_text);
                        nova_inline_alts = self
                            .nova_focus_alts
                            .iter()
                            .filter(|alt| !alt.text.is_empty() && seen_inline.insert(alt.text.clone()))
                            .cloned()
                            .collect();
                    }
                }
            }
        }

        CandidateWindowViewModel {
            visible: true,
            preedit_text: preedit,
            raw_input: self.input_buffer.clone(),
            page_index: self.current_page,
            page_size: self.page_size,
            total_candidates: self.current_candidates.len(),
            visible_candidates,
            candidate_blocks,
            selected_candidate_index: selected_idx,
            full_sentence_selected: self.full_sentence_selected,
            active_scene_label: self.active_scene.label().to_string(),
            ai_semantic_hint: self.last_ai_hint.clone(),
            ghost_text_preview: None,
            composed_full_sentence: self.last_full_sentence.clone(),
            full_sentence_parts,
            syllable_spans: view_spans,
            top_segments: self.last_full_segments.clone(),
            cursor_byte_pos: self.cursor_pos,
            active_syllable_index: active_syl,
            edited_byte_range,
            t9_syllables: self.last_t9_syllables.clone(),
            nova_alt_page: if self.candidate_mode == CandidateMode::Sentence {
                let pages = self
                    .nova_focus_alts
                    .len()
                    .div_ceil(NOVA_ALT_PAGE_SIZE)
                    .max(1);
                self.nova_alt_page.min(pages - 1)
            } else {
                0
            },
            nova_alt_pages: if self.candidate_mode == CandidateMode::Sentence {
                self.nova_focus_alts.len().div_ceil(NOVA_ALT_PAGE_SIZE)
            } else {
                0
            },
            nova_inline_alts,
            nova_focus_alt_pool: {
                let mut seen = std::collections::HashSet::new();
                self.nova_focus_alts
                    .iter()
                    .filter(|alt| !alt.text.is_empty() && seen.insert(alt.text.clone()))
                    .cloned()
                    .collect()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_lexicon::CompiledLexicon;
    use std::path::PathBuf;

    fn cand(text: &str, tag: &str) -> Candidate {
        Candidate {
            text: text.to_string(),
            preedit: String::new(),
            consumed_len: 0,
            l1_cost: 0.0,
            final_score: 0.0,
            ai_boosted: false,
            tag: tag.to_string(),
            pronunciation_hint: None,
            segments: Vec::new(),
            segment_spans: Vec::new(),
            syllable_spans: Vec::new(),
            l1_colloc_bonus: 0.0,
            l1_inferred_colloc_bonus: 0.0,
            l1_reading_penalty: 0.0,
        }
    }

    /// 回归「候选重复：输入法一份 + 大模型一份」：词库候选与 Nova 同文本时，
    /// 必须从 L1 池移除词库版本，只留 Nova 携带词块/提权的那一份。
    #[test]
    fn nova_dedup_removes_lexicon_duplicate_of_same_text() {
        let mut cands = vec![
            cand("你在干嘛", "[词库]"),
            cand("你在干吗", "[词库]"),
            cand("你再干嘛", "[词库]"),
            cand("你怎么样", "[词库]"),
        ];
        let nova_texts: std::collections::HashSet<String> = ["你在干嘛", "你在干吗", "你再干嘛"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        dedup_candidates_against_texts(&mut cands, &nova_texts);
        // 三条与 Nova 同文本的都被移除，只剩词库独有的「你怎么样」。
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].text, "你怎么样");
    }

    /// 去重只按文本，且保留其它候选的相对次序。
    #[test]
    fn nova_dedup_keeps_non_matching_order() {
        let mut cands = vec![
            cand("甲", "[词库]"),
            cand("乙", "[词库]"),
            cand("丙", "[词库]"),
        ];
        let nova_texts: std::collections::HashSet<String> = ["乙"].iter().map(|s| s.to_string()).collect();
        dedup_candidates_against_texts(&mut cands, &nova_texts);
        assert_eq!(cands.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), vec!["甲", "丙"]);
    }

    /// 回归「编码显示对不上 / 时长时短」：Nova 候选的 syllable_spans 必须用
    /// 输入按键坐标（每音节 2 键），而不是生成汉字的 3 字节坐标。
    /// 长句（如 14 音节）用错坐标会超出 input_buffer 长度被截断，编码显示不全。
    #[test]
    fn nova_candidate_syllable_spans_use_key_coordinates() {
        // 小鹤双拼 "mogfuidjlihxxbjijbdsuivhbmgg" = 14 音节 × 2 键 = 28 字节
        let code = "mogfuidjlihxxbjijbdsuivhbmgg";
        let generated = "摩根士丹利华鑫基金董事长变更"; // 14 个汉字
        assert_eq!(code.len(), 28);
        assert_eq!(generated.chars().count(), 14);
        let src_spans: Vec<SegmentSpan> = generated
            .chars()
            .enumerate()
            .map(|(i, _)| {
                SegmentSpan::with_pinyin(
                    i * 2,
                    i * 2 + 2,
                    "",
                    &code[i * 2..i * 2 + 2],
                    "",
                )
            })
            .collect();
        let (seg, syl) = build_nova_candidate_spans(generated, &src_spans);
        assert_eq!(seg.len(), 14);
        assert_eq!(syl.len(), 14);
        // 编码行 span 必须连续覆盖 input_buffer 的 [0, 28)，每音节 2 字节。
        let mut cursor = 0usize;
        for (i, span) in syl.iter().enumerate() {
            assert_eq!(span.start, i * 2, "第 {i} 个音节起点应为按键坐标 {}", i * 2);
            assert_eq!(span.end, i * 2 + 2);
            assert_eq!(span.start, cursor, "编码 span 必须连续，否则编码行会被判为不完整");
            cursor = span.end;
        }
        assert_eq!(cursor, code.len(), "编码 span 必须覆盖整个输入缓冲");
        // 整句分段 span 则用汉字字节坐标（每字 3 字节），与编码 span 不同。
        assert_eq!(seg.last().unwrap().end, generated.len());
        assert!(seg.last().unwrap().end > syl.last().unwrap().end,
                "汉字坐标与按键坐标必须分开，不能共用一份 span");
    }

    /// 回归「第一次打候选不刷新、第二次才生效」：
    /// Nova 调度器会因模式切换 / 设置变更被反复 set_nova_generator 重建，
    /// UI 唤醒回调必须随之重装，否则异步结果写缓存后无人发通知，候选栏停旧画面。
    #[test]
    fn nova_notify_survives_scheduler_rebuild() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent().unwrap().parent().unwrap().to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let mut session = KeySession::new(
            ImeCoreEngine::new(lexicon.clone()),
            DualModeAiOrchestrator::default(),
        );
        session.set_nova_notify_callback(Arc::new(|| {}));

        let cfg = NovaConfig { enabled: true, ..NovaConfig::default() };
        // 用最轻的 PinyinGeneration 引擎构造调度器（不读 GGUF），只验证回调链路。
        let cfg = NovaConfig { engine: ime_ai::NovaEngine::PinyinGeneration, ..cfg };
        let gen = NovaGenerator::new(cfg, &lexicon).unwrap();

        // 第一次安装：调度器应自动带上持久回调。
        session.set_nova_generator(Some(gen));
        assert!(session.nova.as_ref().unwrap().has_notify_callback(),
                "首次安装的调度器应带 UI 回调");

        // 模拟模式切换：重建调度器（None → Some），回调必须自动重装。
        session.set_nova_generator(None);
        let gen2 = NovaGenerator::new(
            NovaConfig {
                enabled: true,
                engine: ime_ai::NovaEngine::PinyinGeneration,
                ..NovaConfig::default()
            },
            &lexicon,
        ).unwrap();
        session.set_nova_generator(Some(gen2));
        assert!(session.nova.as_ref().unwrap().has_notify_callback(),
                "调度器重建后回调丢失——异步结果算完也无法通知候选窗刷新");
    }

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
            page1_texts.contains(&"你再".to_string()),
            "Expected '你再' on Page 1, got: {:?}",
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
        assert!(
            vm_zj_edit.visible_candidates.iter().any(|c| c.text == "在")
                && vm_zj_edit.visible_candidates.iter().any(|c| c.text == "再"),
            "修改句中拼音后第 1 页应同时包含『在』与『再』两个单字前缀候选，实际: {:?}",
            vm_zj_edit.visible_candidates.iter().map(|c| &c.text).collect::<Vec<_>>()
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
        // 选定后方 `jia -> 加` 后，前方 `zai` 尚未选择，光标必须立即跳回 0 (`|zai`) 供用户选择前面的字！
        let vm_zj_after_jia = session.build_view_model();
        assert_eq!(vm_zj_after_jia.active_syllable_index, Some(0));
        assert_eq!(
            vm_zj_after_jia.full_sentence_parts,
            vec![("在".to_string(), false), ("加".to_string(), true)]
        );
        assert_eq!(vm_zj_after_jia.visible_candidates[0].text, "在加");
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
        let fan_idx = vm_fzl
            .visible_candidates
            .iter()
            .position(|c| c.text == "反")
            .expect("Expected '反' on first page of fanzhongli");
        session.process_key(VirtualKey::Digit((fan_idx + 1) as u8));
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

    /// 星语快速替换点击词块后必须变成锁定片段，否则下一次 Nova 异步刷新会把它冲掉。
    #[test]
    fn nova_quick_replacement_pins_block() {
        let mut session = new_test_session();
        session.input_buffer = "nihao".to_string();
        session.cursor_pos = session.input_buffer.len();
        let syllable_spans = vec![
            SegmentSpan::plain(0, 2, "你", "ni"),
            SegmentSpan::plain(2, 5, "好", "hao"),
        ];
        session.current_candidates = vec![Candidate {
            text: "你好".to_string(),
            preedit: "nihao".to_string(),
            consumed_len: session.input_buffer.len(),
            l1_cost: 0.0,
            final_score: 0.0,
            ai_boosted: false,
            tag: "[Nova test]".to_string(),
            pronunciation_hint: None,
            segments: vec!["你".to_string(), "好".to_string()],
            segment_spans: vec![
                SegmentSpan::plain(0, 3, "你", "ni"),
                SegmentSpan::plain(3, 6, "好", "hao"),
            ],
            syllable_spans: syllable_spans.clone(),
            l1_colloc_bonus: 0.0,
            l1_inferred_colloc_bonus: 0.0,
            l1_reading_penalty: 0.0,

        }];
        assert!(session.replace_nova_block(0, 0, 1, 0, "您"));
        assert_eq!(
            session.pinned_segments.get(&0).map(|(end, text)| (*end, text.as_str())),
            Some((2, "您")),
            "应按输入按键字节区间锁定被替换的词块"
        );
        assert_eq!(session.nova_blocks_by_text.len(), 0);
    }

    /// 整句面板数字键/点击备选：备选覆盖整段输入时直接上屏该备选（星语 choose()）。
    #[test]
    fn pick_nova_choice_commits_when_covering_whole_input() {
        let mut session = new_test_session();
        session.input_buffer = "ui".to_string();
        session.cursor_pos = 2;
        session.current_candidates = vec![Candidate {
            text: "是".to_string(),
            preedit: "ui".to_string(),
            consumed_len: 2,
            l1_cost: 0.0,
            final_score: 0.0,
            ai_boosted: false,
            tag: "[Nova test]".to_string(),
            pronunciation_hint: None,
            segments: vec!["是".to_string()],
            segment_spans: vec![SegmentSpan::plain(0, 2, "是", "ui")],
            syllable_spans: vec![SegmentSpan::plain(0, 2, "是", "ui")],
            l1_colloc_bonus: 0.0,
            l1_inferred_colloc_bonus: 0.0,
            l1_reading_penalty: 0.0,

        }];
        let act = session.pick_nova_choice(0, 0, 1, 0, "事");
        assert_eq!(
            act,
            KeyAction::EatAndCommit {
                committed_text: "事".to_string(),
                ghost_text: None,
            }
        );
        assert!(session.input_buffer.is_empty(), "整词备选应直接上屏并清空输入");
    }

    /// 星语候选的 segment_spans 是候选文本字节偏移（汉字 3 字节），
    /// 提交时若当成输入串字节偏移，双拼下会截断尾部（「移植功能」→「移植功」）。
    #[test]
    fn nova_commit_keeps_shuangpin_sentence_tail() {
        let mut session = new_test_session();
        // 双拼输入 yi vi gs ng = 移植功能（每音节 2 字节，共 8 字节）
        session.input_buffer = "yivigsng".to_string();
        session.cursor_pos = 4;
        session.cursor_syllable_mode = true;
        session.explicit_focus_syllable = Some(1);
        session.pinned_segments.insert(0, (4, "移植".to_string()));
        session.sentence_before_pins = "抑制功能".to_string();
        session.last_full_sentence = "移植功能".to_string();
        // Nova 候选：segment_spans 按候选文本字节，syllable_spans 按输入串字节
        let syl_spans = vec![
            SegmentSpan::plain(0, 2, "移", "yi"),
            SegmentSpan::plain(2, 4, "植", "vi"),
            SegmentSpan::plain(4, 6, "功", "gs"),
            SegmentSpan::plain(6, 8, "能", "ng"),
        ];
        session.last_syllable_spans = syl_spans.clone();
        session.last_full_segments = syl_spans.clone();
        session.current_candidates = vec![Candidate {
            text: "移植功能".to_string(),
            preedit: "yivigsng".to_string(),
            consumed_len: 8,
            l1_cost: 0.0,
            final_score: 0.0,
            ai_boosted: false,
            tag: "[Nova test]".to_string(),
            pronunciation_hint: None,
            segments: vec!["移植".to_string(), "功能".to_string()],
            segment_spans: vec![
                SegmentSpan::plain(0, 3, "移", "yi"),
                SegmentSpan::plain(3, 6, "植", "vi"),
                SegmentSpan::plain(6, 9, "功", "gs"),
                SegmentSpan::plain(9, 12, "能", "ng"),
            ],
            syllable_spans: syl_spans,
            l1_colloc_bonus: 0.0,
            l1_inferred_colloc_bonus: 0.0,
            l1_reading_penalty: 0.0,
        }];
        let act = session.commit_candidate_global_index(0);
        assert!(
            matches!(&act, KeyAction::EatAndCommit { committed_text, .. } if committed_text == "移植功能"),
            "整句上屏不能丢末尾字，实际 {act:?}"
        );
    }

    fn type_str(session: &mut KeySession, s: &str) {
        for ch in s.chars() {
            session.process_key(VirtualKey::Char(ch));
        }
    }

    /// 星语手动选字：光标停在词组中间时，前排是该音节的同音单字，且翻页继续是单字；
    /// 整词块的备选（如「得了」带的「干」）不能混进来。选定单字后自动与后续编码拆块。
    #[test]
    fn sentence_cursor_midword_lists_syllable_chars_first() {
        let mut s = new_test_session();
        s.set_shuangpin(ShuangpinScheme::Xiaohe);
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, "gjcvdele");
        assert_eq!(s.last_full_sentence, "干脆得了");
        let blocks = s.build_view_model().candidate_blocks[0].clone();
        assert_eq!(
            blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(),
            vec!["干脆", "得了"]
        );

        // 光标停在 de 后（「得了」块的第一个音节后面，块内非块尾）
        let de_end = s.last_syllable_spans[2].end;
        s.cursor_pos = de_end;
        s.cursor_syllable_mode = true;
        s.recompute_candidates();
        assert_eq!(s.sentence_focus_syllable(), Some(2), "焦点应是 de 音节");

        let alts: Vec<&str> = s.nova_focus_alts.iter().map(|a| a.text.as_str()).collect();
        // 前几个必须是 de 的同音单字，星语实测 的/得/地/德 都在最前
        let head = &alts[..4];
        assert!(
            head.iter().all(|t| matches!(*t, "的" | "地" | "得" | "德")),
            "前 4 个备选应是 de 的同音单字，实际: {head:?}（全部 {alts:?}）"
        );
        // 整词块「得了」的备选「干」是 gan 的字，不能混进 de 的候选列
        assert!(!alts.contains(&"干"), "不应混入非当前音节的字: {alts:?}");
        // 单字应全部排在组词之前：de 的单字（的/地/得/德/嘚/锝/底）都在任一 2 字词之前
        let first_word = alts.iter().position(|t| t.chars().count() > 1).unwrap_or(alts.len());
        assert!(
            alts[..first_word].iter().all(|t| t.chars().count() == 1),
            "单字应全部排在组词前: {alts:?}"
        );
        // 翻页后仍是 de 的单字（同音字够多，超过一页）
        assert!(alts.len() > NOVA_ALT_PAGE_SIZE, "单字备选应够翻页: {alts:?}");

        // 选 de 的单字后，自动与后面编码拆成独立词块
        let pick = alts[0].to_string();
        let from = s.nova_focus_alts[0].from.unwrap_or(2);
        s.replace_nova_block(0, 2, 4, from, &pick);
        let vm = s.build_view_model();
        let texts: Vec<&str> = vm.candidate_blocks[0].iter().map(|b| b.text.as_str()).collect();
        assert!(
            texts.len() >= 3 && texts[1] == pick && texts[2] == "了",
            "选定单字后应与后续编码拆块，实际: {texts:?}"
        );
    }

    /// 无 Nova 模型时，星语词块兜底备选要够内联备选用：
    /// 单字最多 9 个备选（首选 + 9 共 10 个），双字最多 7 个备选（首选 + 7 共 8 个）。
    #[test]
    fn fallback_blocks_offer_inline_alternative_counts() {
        let mut single = new_test_session();
        type_str(&mut single, "shi");
        let vm = single.build_view_model();
        let blocks = vm.candidate_blocks.first().cloned().unwrap_or_default();
        let first = vm
            .visible_candidates
            .first()
            .map(|c| c.text.as_str())
            .unwrap_or("");
        assert_eq!(blocks.len(), 1, "单字应为一个词块: {first} {blocks:?}");
        let alts: Vec<&str> = blocks[0].alternatives.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(alts.len(), 9, "单字兜底备选应满 9 个（{first}）: {alts:?}");
        assert!(!alts.contains(&first), "备选不能包含首选 {first}: {alts:?}");

        let mut double = new_test_session();
        type_str(&mut double, "shishi");
        let vm = double.build_view_model();
        let blocks = vm.candidate_blocks.first().cloned().unwrap_or_default();
        let first = vm
            .visible_candidates
            .first()
            .map(|c| c.text.as_str())
            .unwrap_or("");
        assert_eq!(blocks.len(), 1, "双字词应为一个词块: {first} {blocks:?}");
        let alts: Vec<&str> = blocks[0].alternatives.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(alts.len(), 7, "双字兜底备选应满 7 个（{first}）: {alts:?}");
        assert!(!alts.contains(&first), "备选不能包含首选 {first}: {alts:?}");
    }

    /// 双拼下「敲了半个词就把整个词顶上来」的回归：`hzxr`（hou'xuan，2 音节）不能召回
    /// 三字的「候选词」（hzxrci）—— 它第三个字的按键压根没敲过。
    #[test]
    fn test_shuangpin_prefix_recall_does_not_exceed_typed_syllables() {
        let mut session = new_test_session();
        session.set_shuangpin(ime_core::ShuangpinScheme::Xiaohe);
        // 先打完整编码选一次，让「候选词」进个人词库（前缀补全就是靠它召回的）
        type_str(&mut session, "hzxrci");
        let idx = session
            .current_candidates
            .iter()
            .position(|c| c.text == "候选词")
            .expect("词库里应有「候选词」");
        session.select_candidate(idx);
        session.cancel_composition();

        type_str(&mut session, "hzxr");
        let texts: Vec<&str> = session
            .current_candidates
            .iter()
            .map(|c| c.text.as_str())
            .collect();
        assert!(
            !texts.contains(&"候选词"),
            "敲 hzxr 只到 hou'xuan 两个音节，不该召回三字的「候选词」: {texts:?}"
        );
        assert_eq!(session.current_candidates[0].text, "候选");
    }

    /// `xmui` 在小鹤里是 `xian'shi`（2 音节），**不该**召回三音节的「西安市」；
    /// 要打「西安市」得敲 6 键的 `xianui`（xi + an + shi）。
    ///
    /// 双拼每 2 键一个音节是自洽的：一旦让 4 键的 `xmui` 枚举出 3 音节的候选，
    /// 音节栏高亮和「点音节改写」就没法把第 2、3 音节映射到各自的按键区间了。
    #[test]
    fn test_shuangpin_does_not_recall_more_syllables_than_keys() {
        let mut session = new_test_session();
        session.set_shuangpin(ime_core::ShuangpinScheme::Xiaohe);

        type_str(&mut session, "xmui");
        let short: Vec<&str> = session
            .current_candidates
            .iter()
            .map(|c| c.text.as_str())
            .collect();
        assert!(
            !short.contains(&"西安市"),
            "`xmui` 只有 xian'shi 两个音节，不该召回三音节的「西安市」: {short:?}"
        );
        assert_eq!(short[0], "显示");
        session.cancel_composition();

        type_str(&mut session, "xianui");
        let long: Vec<&str> = session
            .current_candidates
            .iter()
            .map(|c| c.text.as_str())
            .collect();
        assert_eq!(
            long[0], "西安市",
            "`xianui`（xi'an'shi）才该召回「西安市」，实际: {long:?}"
        );
    }

    /// 预编辑显示模式：双拼下「原始按键」必须按 span 的字节区间从 `raw_input` 切出真实按键，
    /// 「拼音编码」显示展开后的全拼；不能都用 `code_key`（本分支双拼 span 的 `code_key` 已是全拼）。
    #[test]
    fn test_shuangpin_preedit_display_raw_keys_vs_pinyin() {
        let mut session = new_test_session();
        session.set_shuangpin(ime_core::ShuangpinScheme::Xiaohe);
        type_str(&mut session, "xmui");
        let vm = session.build_view_model();
        assert_eq!(vm.syllable_spans.len(), 2);
        assert_eq!(vm.raw_input, "xmui");
        assert_eq!(vm.syllable_spans[0].display_text_in(&vm.raw_input, false), "xm");
        assert_eq!(vm.syllable_spans[1].display_text_in(&vm.raw_input, false), "ui");
        assert_eq!(vm.syllable_spans[0].display_text_in(&vm.raw_input, true), "xian");
        assert_eq!(vm.syllable_spans[1].display_text_in(&vm.raw_input, true), "shi");
    }

    /// 只覆盖前几个音节的单字：必须收成连续的一块（不夹在词组中间），且第一页能选到组词入口
    #[test]
    fn test_partial_single_chars_form_one_block() {
        let mut session = new_test_session();
        session.set_shuangpin(ime_core::ShuangpinScheme::Xiaohe);
        type_str(&mut session, "xmui"); // xian'shi
        let n = session.input_buffer.len();
        assert_eq!(n, 4);
        let partial = |c: &Candidate| {
            c.consumed_len < n && !c.text.is_ascii() && c.text.chars().count() == 1
        };
        let flags: Vec<bool> = session
            .current_candidates
            .iter()
            .map(|c| partial(c))
            .collect();
        let mut runs = 0usize;
        let mut prev = false;
        for &flag in &flags {
            if flag && !prev {
                runs += 1;
            }
            prev = flag;
        }
        let texts: Vec<&str> = session
            .current_candidates
            .iter()
            .map(|c| c.text.as_str())
            .collect();
        // 前端一块（第一页能用）+ 表尾一块（多出来的单字），中间不能再有零散单字
        assert_eq!(runs, 2, "单字被拆成 {runs} 段，候选表: {texts:?}");
        assert!(
            flags.last() == Some(&true),
            "多出来的单字应排在表尾: {texts:?}"
        );
        // 词组排在单字块之前
        assert_eq!(texts[0], "显示");
        assert_eq!(texts[1], "现实");
        // 组词入口（先 / 现）必须在第一页
        assert!(
            texts[..8].contains(&"先") && texts[..8].contains(&"现"),
            "第一页应有「先」「现」: {texts:?}"
        );
    }

    /// `lishaxinqu` 没有现成词组时，仍要能用第一个音节的单字手动组词（用户报过「缺少立字」）
    #[test]
    fn test_first_syllable_chars_available_for_manual_composition() {
        let mut session = new_test_session();
        type_str(&mut session, "lishaxinqu");
        let texts: Vec<&str> = session
            .current_candidates
            .iter()
            .map(|c| c.text.as_str())
            .collect();
        let pos = texts.iter().position(|t| *t == "立").unwrap_or_else(|| {
            panic!("「li」的单字候选里应有「立」，实际: {texts:?}");
        });
        assert!(
            pos < 12,
            "「立」在第 {pos} 位，太靠后选不到，实际: {texts:?}"
        );
        // 选中「立」只是把它钉住（拼音串原样保留），候选随即切到下一个音节
        session.select_candidate(pos);
        assert_eq!(session.input_buffer, "lishaxinqu");
        let next: Vec<&str> = session
            .current_candidates
            .iter()
            .map(|c| c.text.as_str())
            .collect();
        assert!(
            next.contains(&"沙"),
            "选完「立」应能接着选「沙」，实际: {next:?}"
        );
    }

    /// 双拼下首音节的同音单字必须和全拼一样全 —— 这是手动组词的前提。
    ///
    /// 以前「补齐首音节全部同音单字」那段在双拼下整段跳过（原始输入是按键不是拼音，
    /// 直接切片会查错字），于是首音节只剩晶格里碰巧残留的几个：`liuaxbqu` 只出
    /// 「里 力 理 李」，「立」不在里面，用户想自己拼「立沙新区」就断了。
    /// 现在改从首选整句的音节切分里取真实全拼（`SegmentSpan::pinyin`）再查。
    #[test]
    fn test_shuangpin_first_syllable_has_full_homophone_set() {
        let mut full = new_test_session();
        let mut shuang = new_test_session();
        shuang.set_shuangpin(ime_core::ShuangpinScheme::Xiaohe);

        // li / sha 两个音节各取一组，覆盖单字母声母与双字母声母
        for (full_input, sp_input, want) in [
            ("li", "li", "立"),
            ("sha", "ua", "沙"),
        ] {
            type_str(&mut full, full_input);
            let full_chars: Vec<String> = full
                .current_candidates
                .iter()
                .filter(|c| c.text.chars().count() == 1 && !c.text.is_ascii())
                .map(|c| c.text.clone())
                .collect();
            full.cancel_composition();

            type_str(&mut shuang, sp_input);
            let sp_chars: Vec<String> = shuang
                .current_candidates
                .iter()
                .filter(|c| c.text.chars().count() == 1 && !c.text.is_ascii())
                .map(|c| c.text.clone())
                .collect();
            shuang.cancel_composition();

            // 全拼会因模糊音多出几个别音字（`sha` 里混进 sa 的「撒 洒 飒」），双拼按键
            // 严格解码不模糊，所以不比集合相等，只比「同频排序下最常用的一批」和数量级
            assert!(
                sp_chars.len() + 3 >= full_chars.len(),
                "双拼 {sp_input} 只有 {} 个单字，全拼 {full_input} 有 {} 个",
                sp_chars.len(),
                full_chars.len()
            );
            assert!(
                sp_chars.len() >= 15,
                "双拼 {sp_input} 的单字候选只有 {} 个，太少（以前这里只剩 4 个）",
                sp_chars.len()
            );
            assert_eq!(
                &sp_chars[..3],
                &full_chars[..3],
                "双拼 {sp_input} 的高频单字顺序应与全拼一致"
            );
            assert!(
                sp_chars.iter().any(|c| c == want),
                "双拼 {sp_input} 的单字候选里应有「{want}」，实际: {sp_chars:?}"
            );
        }
    }

    /// 四音节双拼长句：首音节的单字要能选到，才能手动组词
    #[test]
    fn test_shuangpin_long_sentence_keeps_composable_first_syllable() {
        let mut session = new_test_session();
        session.set_shuangpin(ime_core::ShuangpinScheme::Xiaohe);
        // li'ua'xb'qu = li'sha'xin'qu（小鹤：ua=沙、xb=新）
        type_str(&mut session, "liuaxbqu");
        let texts: Vec<&str> = session
            .current_candidates
            .iter()
            .map(|c| c.text.as_str())
            .collect();
        assert_eq!(texts[0], "丽莎新区");
        let pos = texts.iter().position(|t| *t == "立").unwrap_or_else(|| {
            panic!("「li」的单字候选里应有「立」，实际: {texts:?}");
        });
        assert!(
            pos < 12,
            "「立」在第 {pos} 位，太靠后选不到，实际: {texts:?}"
        );
        // 选中「立」之后能接着选下一个音节
        session.select_candidate(pos);
        let next: Vec<&str> = session
            .current_candidates
            .iter()
            .map(|c| c.text.as_str())
            .collect();
        assert!(
            next.contains(&"沙"),
            "选完「立」应能接着选「沙」，实际: {next:?}"
        );
    }

    // ------------------------------------------------------------------
    // 全拼 / 双拼 候选一致性
    //
    // 双拼只是全拼的键位映射（`sha` 在小鹤里是 `ua`），不是另一套输入法：
    // 同一句话敲全拼和敲双拼，候选表必须一样。不一致就是 bug —— 用户报的
    // 「双拼打 liuaxbqu 没有『立』」就是这类：全拼有 88 个 li 单字，双拼只有 4 个。
    // ------------------------------------------------------------------

    /// 关掉模糊音与纠错，只比「同一串拼音的确定性输出」
    ///
    /// 模糊音是拼音层面的：全拼敲 `sha` 会带上 sa 的「撒 洒 飒」，双拼按键严格解码不会，
    /// 那是设计差异不是 bug，会淹没真正的问题。
    fn strict_session(lexicon: &CompiledLexicon, scheme: ShuangpinScheme) -> KeySession {
        let mut engine = ImeCoreEngine::new(lexicon.clone());
        engine.fuzzy_config = FuzzyPinyinConfig {
            z_zh: false,
            c_ch: false,
            s_sh: false,
            n_l: false,
            f_h: false,
            in_ing: false,
            en_eng: false,
            an_ang: false,
            typo_correction: false,
        };
        engine.shuangpin = scheme;
        KeySession::new(engine, DualModeAiOrchestrator::default())
    }

    fn strict_candidates(
        lexicon: &CompiledLexicon,
        scheme: ShuangpinScheme,
        input: &str,
    ) -> Vec<Candidate> {
        let mut session = strict_session(lexicon, scheme);
        type_str(&mut session, input);
        session.current_candidates
    }

    /// 按方案把音节序列编成按键串（`["li","sha"]` → 小鹤 `liua`）
    fn keys_for(scheme: ShuangpinScheme, syllables: &[&str]) -> Option<String> {
        let table = scheme.scheme()?;
        let mut keys = String::new();
        for syl in syllables {
            keys.push_str(&String::from_utf8_lossy(&table.encode(syl)?));
        }
        Some(keys)
    }

    /// 语料：切分唯一、纯中文、不含英文原样与半音节前缀的常用输入
    const PARITY_CORPUS: &[&[&str]] = &[
        &["li"],
        &["hou", "xuan"],
        &["zhong", "guo"],
        &["zhe", "ge", "ci"],
        &["fan", "zhong", "li"],
        &["li", "sha", "xin", "qu"],
        &["shu", "ru", "fa"],
        &["ni", "hao"],
        &["dui", "bu", "qi"],
        &["zhong", "wen", "shu", "ru"],
        &["an", "zhuang"],
        &["chun", "tian"],
    ];

    /// 全拼与双拼的候选表必须逐条相同（含顺序）——七个方案全覆盖
    #[test]
    #[ignore = "Nova 引擎数据未接入当前分支"]
    fn test_shuangpin_candidates_match_full_pinyin() {
        let lexicon = test_lexicon();
        for scheme in ShuangpinScheme::ALL {
            for syllables in PARITY_CORPUS {
                let full_input: String = syllables.concat();
                let keys = keys_for(scheme, syllables).unwrap_or_else(|| {
                    panic!("{} 编不出 `{full_input}`", scheme.id())
                });
                let full = strict_candidates(lexicon, ShuangpinScheme::None, &full_input);
                let sp = strict_candidates(lexicon, scheme, &keys);
                let full_texts: Vec<&str> = full.iter().map(|c| c.text.as_str()).collect();
                let sp_texts: Vec<&str> = sp.iter().map(|c| c.text.as_str()).collect();
                assert_eq!(
                    sp_texts, full_texts,
                    "{} 下 `{keys}`（全拼 `{full_input}`）的候选与全拼不一致",
                    scheme.id()
                );
            }
        }
    }

    /// 一个候选能否用双拼按键表示：每个音节的全拼都要能编回输入里对应的那两键
    fn representable_in_shuangpin(
        candidate: &Candidate,
        keys: &str,
        scheme: ShuangpinScheme,
    ) -> bool {
        let Some(table) = scheme.scheme() else {
            return true;
        };
        if candidate.syllable_spans.is_empty() {
            return false;
        }
        candidate.syllable_spans.iter().all(|span| {
            let Some(slice) = keys.get(span.start..span.end) else {
                return false;
            };
            let pinyin = if span.pinyin.is_empty() {
                span.code_key.as_str()
            } else {
                span.pinyin.as_str()
            };
            if pinyin.is_empty() {
                return false;
            }
            table
                .encode(pinyin)
                .is_some_and(|code| &code[..] == slice.as_bytes())
        })
    }

    /// 同一个「音节序列」（全拼用 `'` 显式隔开音节），全拼与双拼的候选表必须整表相同。
    ///
    /// 这才是「双拼是全拼的键位映射」的准确说法：双拼每 2 键解一个音节，它编码的是
    /// 音节序列（`xian'shi`），不是那串没有边界的全拼字母（`xianshi`）—— 后者还能切成
    /// `xi'an'shi`，双拼想表达那个得敲 6 键（`xianui`），不是 `xmui`。
    /// 所以比的是「同音节序列」，不是「同字母串」。
    #[test]
    #[ignore = "Nova 引擎数据未接入当前分支"]
    fn test_shuangpin_matches_full_pinyin_with_syllable_boundaries() {
        let lexicon = test_lexicon();
        let corpus: &[&[&str]] = &[
            &["hou", "xuan"],
            &["zhong", "guo"],
            &["ni", "hao"],
            &["li", "sha", "xin", "qu"],
            &["fan", "zhong", "li"],
        ];
        for scheme in ShuangpinScheme::ALL {
            for syllables in corpus {
                let full_input = syllables.join("'");
                let keys = keys_for(scheme, syllables)
                    .unwrap_or_else(|| panic!("{} 编不出 `{full_input}`", scheme.id()));
                let full = strict_candidates(lexicon, ShuangpinScheme::None, &full_input);
                let sp = strict_candidates(lexicon, scheme, &keys);
                let full_texts: Vec<&str> = full.iter().map(|c| c.text.as_str()).collect();
                let sp_texts: Vec<&str> = sp.iter().map(|c| c.text.as_str()).collect();
                assert_eq!(
                    sp_texts, full_texts,
                    "{} 下 `{keys}`（音节 `{full_input}`）的候选与全拼不一致",
                    scheme.id()
                );
            }
        }
    }

    /// 凡是能用双拼按键表示出来的候选，双拼里必须都在
    ///
    /// 比「整表相等」更结实：整表相等做不到，因为全拼多出一些双拼根本表示不了的候选 ——
    /// `xianshi` 能切出 `xi'an'shi`（西安市），双拼 `xmui` 只有 2 个音节装不下；
    /// `beijing` 能出英文原样 `Beijing`，双拼按键不是英文；`women` 能出「我么」
    /// （`me` 是 `men` 的半音节），双拼每音节固定 2 键也没有半音节。
    /// 这些是表示能力的差异，不是丢词。反过来，能表示的就必须有 —— 丢一个都是 bug。
    #[test]
    fn test_shuangpin_keeps_every_representable_candidate() {
        let lexicon = test_lexicon();
        let corpus: &[&[&str]] = &[
            &["bei", "jing", "shi"],
            &["wo", "men", "yi", "qi"],
            &["xian", "shi"],
            &["zi", "ran", "ma"],
            &["tian", "qi", "yu", "bao"],
            &["ji", "suan", "ji"],
            &["shou", "ji", "hao"],
            &["xie", "xie"],
            &["zao", "shang", "hao"],
            &["ming", "tian", "jian"],
            &["pin", "yin", "shu", "ru"],
            &["li", "sha"],
            &["bei", "jing"],
        ];
        for scheme in ShuangpinScheme::ALL {
            for syllables in corpus {
                let full_input: String = syllables.concat();
                let Some(keys) = keys_for(scheme, syllables) else {
                    continue;
                };
                let full = strict_candidates(lexicon, ShuangpinScheme::None, &full_input);
                let sp = strict_candidates(lexicon, scheme, &keys);
                let sp_texts: Vec<&str> = sp.iter().map(|c| c.text.as_str()).collect();
                let lost: Vec<&str> = full
                    .iter()
                    .filter(|c| !sp_texts.contains(&c.text.as_str()))
                    .filter(|c| representable_in_shuangpin(c, &keys, scheme))
                    .map(|c| c.text.as_str())
                    .collect();
                assert!(
                    lost.is_empty(),
                    "{} 下 `{keys}`（全拼 `{full_input}`）丢了本可表示的候选: {lost:?}",
                    scheme.id()
                );
            }
        }
    }

    /// 双拼末尾孤立键按声母补全（`xmu` = xian + 半截 shi）。
    ///
    /// 小鹤 `u` 是 `sh` 的键，不是拼音字母；以前尾部补全拿按键 `u` 去拼音 trie 查前缀，
    /// 什么都查不到，于是 `xmu` 只剩「先 u」中英混输 + 一堆单字，出不了「显示」。
    /// 对照全拼 `xians`（同样是 xian + 半个 shi）本来就能出「显示 / 先生 / 现实」。
    #[test]
    #[ignore = "Nova 引擎数据未接入当前分支"]
    fn test_shuangpin_trailing_initial_completes_words() {
        let mut session = new_test_session();
        session.set_shuangpin(ime_core::ShuangpinScheme::Xiaohe);
        type_str(&mut session, "xmu");
        let texts: Vec<&str> = session
            .current_candidates
            .iter()
            .map(|c| c.text.as_str())
            .collect();
        for word in ["显示", "先生", "现实"] {
            assert!(
                texts.contains(&word),
                "`xmu`（xian + 半截 shi）应补出「{word}」，实际: {texts:?}"
            );
        }
        assert_eq!(texts[0], "显示");
        assert!(
            texts.contains(&"先") && texts.contains(&"现"),
            "首音节 xian 的单字也要在（`xmu` 不是纯整词输入）: {texts:?}"
        );
        session.cancel_composition();

        // 非 sh/zh/ch 的单键照样按字母本身补全：`xmv` 的 `v` 是小鹤的 zh
        type_str(&mut session, "xmv");
        let texts: Vec<&str> = session
            .current_candidates
            .iter()
            .map(|c| c.text.as_str())
            .collect();
        assert!(
            texts.contains(&"限制"),
            "`xmv`（xian + 半截 zhi）应补出「限制」，实际: {texts:?}"
        );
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
        assert_eq!(s.sentence_before_pins, orig_full, "第一次锁定时记下原来的整句");
        assert_eq!(s.current_candidates[0].text, "失败");
        match s.process_key(VirtualKey::Space) {
            KeyAction::EatAndCommit { committed_text, .. } => assert_eq!(committed_text, alt_full),
            act => panic!("expected commit, got {act:?}"),
        }
        assert_eq!(record_of(&s, "shiyan", alt_prefix), Some((6.5, 1)));
        assert_eq!(record_of(&s, "shibai", "失败"), Some((2.8, 0)), "失败 只是被接受，与空格上屏相同");
        assert_eq!(record_of(&s, "shiyanshibai", alt_full), Some((6.5, 1)), "整句与原来的不同");
        assert!(s.sentence_before_pins.is_empty(), "输入结束后清空");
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

    #[test]
    fn test_sentence_before_pins_never_outlives_its_input() {
        // 锁定之后改拼音：记下的整句作废，含锁定词块的上屏照旧按主动改选算
        let mut s = new_test_session();
        type_str(&mut s, "wolaiceshi");
        pick(&mut s, "我来", 5);
        assert_eq!(s.sentence_before_pins, "我来测试");
        type_str(&mut s, "yixia");
        assert!(!s.pinned_segments.is_empty(), "接着输入的拼音追加在后面，「我来」仍然锁定");
        assert!(s.sentence_before_pins.is_empty());
        // 再锁定一段也不会补记（不知道改拼音之前用户看到的是什么）
        pick(&mut s, "测试", 10);
        assert!(s.sentence_before_pins.is_empty());
        s.cancel_composition();

        // 退格把锁定全部撤销：清空，下次锁定时重新记
        type_str(&mut s, "wolaiceshi");
        pick(&mut s, "我来", 5);
        assert_eq!(s.sentence_before_pins, "我来测试");
        s.process_key(VirtualKey::Backspace);
        assert!(s.pinned_segments.is_empty());
        assert!(s.sentence_before_pins.is_empty());
        assert_eq!(s.input_buffer, "wolaiceshi", "退格先撤销锁定，不删字母");

        // 在句中删一个字母：同样清空
        pick(&mut s, "我来", 5);
        assert_eq!(s.sentence_before_pins, "我来测试");
        s.process_key(VirtualKey::Right);
        s.process_key(VirtualKey::Delete);
        assert!(s.sentence_before_pins.is_empty());

        // 取消输入：清空
        s.cancel_composition();
        assert!(s.sentence_before_pins.is_empty());
        type_str(&mut s, "wolaiceshi");
        assert!(s.sentence_before_pins.is_empty(), "新的输入从空开始");
    }

    #[test]
    fn test_persistent_config_roundtrip_with_explicit_path() {
        let dir = std::env::temp_dir().join(format!("ime_session_cfg_{}", std::process::id()));
        let path = dir.join("nested").join("ime_config.json");
        let mut cfg = ImePersistentConfig::default();
        cfg.local_model_mode = LocalModelMode::QwenRerank;
        cfg.normalize_model_mode();
        cfg.shuangpin = ShuangpinScheme::Xiaohe;
        cfg.candidate_layout = CandidateLayout::Vertical;
        cfg.save_to(&path).unwrap();
        let loaded = ImePersistentConfig::load_from(&path);
        assert_eq!(loaded.local_model_mode, LocalModelMode::QwenRerank);
        assert!(loaded.ai_config.enabled);
        assert_eq!(loaded.shuangpin, ShuangpinScheme::Xiaohe);
        assert_eq!(loaded.candidate_layout, CandidateLayout::Vertical);
        // 旧配置（无 shuangpin / candidate_layout 字段）应回退到全拼 + 横排
        let legacy: ImePersistentConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.shuangpin, ShuangpinScheme::None);
        assert_eq!(legacy.candidate_layout, CandidateLayout::Horizontal);
        // 文件缺失或损坏时退回默认值
        assert_eq!(
            ImePersistentConfig::load_from(&dir.join("missing.json")).ai_config.enabled,
            ImePersistentConfig::default().ai_config.enabled
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_local_model_mode_migrates_legacy_switches_and_keeps_exclusive() {
        let dir = std::env::temp_dir().join(format!("ime_session_mode_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("ime_config.json");

        // 旧 Qwen 本地配置：没有 local_model_mode，但 ai_config.enabled=true 且指向本机 → QwenRerank
        let mut legacy = serde_json::to_value(ImePersistentConfig::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("local_model_mode");
        legacy["ai_config"]["enabled"] = serde_json::json!(true);
        legacy["ai_config"]["api_base"] = serde_json::json!("http://127.0.0.1:18434/v1");
        legacy["ai_config"]["model"] = serde_json::json!("qwen2.5-1.5b-builtin");
        std::fs::write(&path, legacy.to_string()).unwrap();
        let loaded = ImePersistentConfig::load_from(&path);
        assert_eq!(loaded.local_model_mode, LocalModelMode::QwenRerank);
        assert!(loaded.ai_config.enabled);
        assert!(!loaded.nova_config.enabled);

        // 旧 Nova 配置优先于 Qwen
        legacy["nova_config"]["enabled"] = serde_json::json!(true);
        std::fs::write(&path, legacy.to_string()).unwrap();
        let loaded = ImePersistentConfig::load_from(&path);
        assert_eq!(loaded.local_model_mode, LocalModelMode::NovaGpt2);
        assert!(!loaded.ai_config.enabled);
        assert!(loaded.nova_config.enabled);

        // 新模式显式保存为 Off 时，不再被旧开关误迁移回模型模式
        let mut cfg = ImePersistentConfig::default();
        cfg.ai_config.enabled = true;
        cfg.nova_config.enabled = true;
        cfg.save_to(&path).unwrap();
        let loaded = ImePersistentConfig::load_from(&path);
        assert_eq!(loaded.local_model_mode, LocalModelMode::Off);
        assert!(!loaded.ai_config.enabled);
        assert!(!loaded.nova_config.enabled);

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

        // 7) `rangyouxiajiao` 分步选「让」后联想「右下角」，以及 `ImePersistentConfig::status_bar_pos` 记忆坐标序列化往返验证
        s.cancel_composition();
        type_str(&mut s, "rangyouxiajiao");
        assert_eq!(s.current_candidates[0].text, "让右下角");
        let rang_idx = s.current_candidates.iter().position(|c| c.text == "让").unwrap();
        s.select_candidate(rang_idx);
        assert_eq!(s.last_full_sentence, "让右下角");
        assert_eq!(s.current_candidates[0].text, "右下角");

        let mut cfg = ImePersistentConfig::default();
        assert_eq!(cfg.status_bar_pos, None);
        cfg.status_bar_pos = Some((1480, 960));
        let json = serde_json::to_string(&cfg).unwrap();
        let loaded: ImePersistentConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.status_bar_pos, Some((1480, 960)));
        let legacy: ImePersistentConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.status_bar_pos, None);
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
        let pool = ime_ai::select_scoring_pool(&s.current_candidates);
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
    fn test_shuangpin_xiaohe_matches_full_pinyin_and_learns_full_pinyin_key() {
        let mut full = new_test_session();
        let mut sp = new_test_session();
        sp.set_shuangpin(ime_core::ShuangpinScheme::Xiaohe);
        let cases = [
            ("nihc", "nihao"),
            ("jbtmtmqihfhc", "jintiantianqihenhao"),
            ("xmzduiufmeuijm", "xianzaishishenmeshijian"),
            ("vsgouiyigewwdadegojx", "zhongguoshiyigeweidadeguojia"),
            ("ulpbhfhcys", "shuangpinhenhaoyong"),
        ];
        for (keys, full_keys) in cases {
            full.cancel_composition();
            sp.cancel_composition();
            type_str(&mut full, full_keys);
            type_str(&mut sp, keys);
            let full_top = full.current_candidates.first().map(|c| c.text.clone());
            let sp_top = sp.current_candidates.first().map(|c| c.text.clone());
            assert_eq!(sp_top, full_top, "{keys} / {full_keys}");
            assert!(sp_top.is_some());
        }
        // 上屏后个人词库按全拼音节记录，切回全拼也能召回
        sp.cancel_composition();
        type_str(&mut sp, "nihc");
        let _ = sp.process_key(VirtualKey::Space);
        assert!(!sp.core.user_dict.top_user_records("nihao").is_empty());
        assert!(sp.core.user_dict.top_user_records("nihc").is_empty());
    }

    /// 双拼三音节整句不能被 2 音节前缀词挤掉（issue: `wodezz` 只显示「我的」、第三字丢失）。
    /// 小鹤下 `zz`=`zou`，6 键 = 3 音节；L1 首位是全长整句，但 `[整句备选]` 分数低于 2 字前缀词，
    /// L2 重排会把前缀词顶上首位。这里锁定「首选覆盖整串输入 + 预编辑含 3 个音节」。
    #[test]
    fn test_shuangpin_three_syllable_full_length_wins_over_prefix() {
        let mut sp = new_test_session();
        sp.set_shuangpin(ime_core::ShuangpinScheme::Xiaohe);
        // (双拼编码, 期望首选整句, 全拼对照)
        let cases = [
            ("wodezz", "我的走", "wodezou"),
            ("dazizz", "打字走", "dazizou"),
            ("wowozz", "我我走", "wowozou"),
        ];
        for (keys, expected, full_keys) in cases {
            sp.cancel_composition();
            type_str(&mut sp, keys);
            let vm = sp.build_view_model();
            let top = &vm.visible_candidates[0];
            assert_eq!(top.text, expected, "双拼 {keys} 首选应为三字整句");
            assert_eq!(top.consumed_len, keys.len(), "双拼 {keys} 首选必须覆盖整串输入");
            assert_eq!(vm.syllable_spans.len(), 3, "双拼 {keys} 预编辑应有 3 个音节");

            // 与全拼对照：同一全拼串的首选字应一致
            let mut full = new_test_session();
            type_str(&mut full, full_keys);
            assert_eq!(
                full.current_candidates[0].text, expected,
                "全拼 {full_keys} 对照首选"
            );
        }
    }

    #[test]
    fn test_legacy_cloud_config_load_from_migrates_to_local_only() {
        let dir = std::env::temp_dir().join(format!(
            "rust_ai_ime_legacy_cfg_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("ime_config.json");
        let legacy_json = r#"{
            "ai_config": {
                "enabled": true,
                "provider": "OpenAiChatGpt",
                "api_base": "https://api.openai.com/v1",
                "api_key": "sk-legacy-secret",
                "model": "gpt-4.1-mini",
                "saved_profiles": {
                    "AnthropicClaude": {
                        "api_base": "https://api.anthropic.com/v1",
                        "api_key": "sk-ant-legacy",
                        "model": "claude-3-5-haiku-latest"
                    }
                },
                "timeout_ms": 1200
            },
            "fuzzy_config": {
                "z_zh": true,
                "c_ch": true,
                "s_sh": true,
                "an_ang": false,
                "en_eng": false,
                "in_ing": false,
                "n_l": true,
                "f_h": false,
                "typo_correction": true
            },
            "status_bar_pos": [1520, 940]
        }"#;
        std::fs::write(&path, legacy_json).unwrap();

        let loaded = ImePersistentConfig::load_from(&path);
        assert_eq!(loaded.ai_config.provider, ime_ai::AiProvider::LocalQwen);
        assert!(
            !loaded.ai_config.enabled,
            "旧云端配置迁移后必须自动关闭联网开关，防止误连远端"
        );
        assert!(ime_ai::is_loopback_http_url(&loaded.ai_config.api_base));
        assert_eq!(loaded.status_bar_pos, Some((1520, 940)));
        assert!(loaded.fuzzy_config.n_l);
        assert!(!loaded.fuzzy_config.an_ang);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    // ===================== 组合栏编码显示 / 分词匹配回归 =====================
    //
    // 用户可见症状（PC 与 iOS 共用同一份 view model：PC 渲染 preedit_text，iOS 渲染 syllable_spans）：
    //   1. 输入 `dbhdjd` 编码栏只显示 `db h` —— 首选候选只覆盖了能解码的前缀
    //      （小鹤双拼下首选是只吃掉 `dbh` 的「都不会」），尾部按键被丢掉。
    //   2. 匹配不上时候选像被藏起来 / 半截输入被压到候选末尾，用户以为输入法失灵。
    //   3. 双拼历史问题：单键候选栏空、奇数键 `wom` 组词被压到候选末尾、
    //      2 键解不出音节 `hn` 时候选为空、长串把原始按键串当英文候选。
    //
    // 这里用不变量守，而不是逐个快照：
    //   - preedit 去掉分隔符 `'` 必须逐键等于用户输入；
    //   - syllable_spans 必须从 0 开始、首尾相接、无空洞地覆盖整串；
    //   - 候选不能为空，且候选的消费长度不能超过输入的键数。
    // 任何改动破坏其中一条，下面的测试都会立刻变红。

    fn workspace_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    }

    /// 整套测试共用一个编译词库（200MB+，每个测试各加载一次太慢）
    fn test_lexicon() -> &'static CompiledLexicon {
        static LEXICON: std::sync::OnceLock<CompiledLexicon> = std::sync::OnceLock::new();
        LEXICON.get_or_init(|| CompiledLexicon::load_or_build_default(workspace_root()).unwrap())
    }

    fn session_with(scheme: ShuangpinScheme) -> KeySession {
        let core = ImeCoreEngine::new(test_lexicon().clone());
        let ai = DualModeAiOrchestrator::default();
        let mut session = KeySession::new(core, ai);
        session.set_shuangpin(scheme);
        session
    }

    fn type_keys(session: &mut KeySession, input: &str) {
        for ch in input.chars() {
            session.process_key(VirtualKey::Char(ch));
        }
    }

    /// 组合栏里去掉音节分隔符后的按键串
    fn key_chars(text: &str) -> String {
        text.chars().filter(|c| *c != '\'').collect()
    }

    /// 视图侧的核心不变量：编码栏与音节区间都必须完整覆盖用户敲下的每一个键。
    fn assert_view_covers_every_key(vm: &CandidateWindowViewModel, input: &str, ctx: &str) {
        assert!(vm.visible, "{ctx}：组合中视图必须可见");
        assert_eq!(
            key_chars(&vm.preedit_text),
            input,
            "{ctx}：编码栏必须完整显示输入，实际 preedit={:?}",
            vm.preedit_text
        );

        let mut cursor = 0usize;
        let mut rebuilt = String::new();
        for span in &vm.syllable_spans {
            assert_eq!(
                span.start,
                cursor,
                "{ctx}：音节区间必须首尾相接（无空洞/无重叠），实际 spans={:?}",
                vm.syllable_spans
                    .iter()
                    .map(|s| (s.start, s.end, s.code_key.as_str()))
                    .collect::<Vec<_>>()
            );
            assert!(span.end > span.start, "{ctx}：音节区间不能为空");
            cursor = span.end;
            rebuilt.push_str(&span.code_key);
        }
        assert_eq!(cursor, input.len(), "{ctx}：音节区间必须覆盖到输入末尾");
        assert_eq!(
            key_chars(&rebuilt),
            input,
            "{ctx}：音节区间拼起来必须逐键等于输入"
        );
    }

    /// 任何输入的编码栏都必须完整：正常词、乱码、单键、半截、超长串，
    /// 全拼与各双拼方案一个都不能例外。
    #[test]
    #[ignore = "Nova 引擎数据未接入当前分支"]
    fn view_model_always_shows_every_typed_key() {
        let cases = [
            // 用户实际报的：小鹤双拼下首选只吃 `dbh`，旧版编码栏只剩 `db h`
            "dbhdjd",
            // 在其后继续乱敲
            "dbhdjdjwq",
            // 完全解不出音节的乱码
            "bbb",
            "zzz",
            "qqqq",
            "xkdjfl",
            "oj",
            // 半截：末音节不完整
            "wsm",
            "hn",
            "xmz",
            // 单键：双拼每个音节固定 2 键，第一键时凑不出完整音节
            "w",
            "h",
            "n",
            // 正常输入（不能被这套逻辑误伤）
            "xnhd",
            "wo",
            "nihc",
            "wom",
            "nihcm",
            // 长串：曾经把原始按键串当英文候选
            "xmzduiveyhde",
        ];
        for scheme in std::iter::once(ShuangpinScheme::None).chain(ShuangpinScheme::ALL) {
            let label = scheme.label();
            for &input in &cases {
                let mut session = session_with(scheme);
                type_keys(&mut session, input);
                let vm = session.build_view_model();
                let ctx = format!("{label} 输入 {input:?}");
                assert_view_covers_every_key(&vm, input, &ctx);
                assert!(
                    !vm.visible_candidates.is_empty(),
                    "{ctx}：候选不能为空（空候选 = 输入法看起来失灵）"
                );
                for cand in &vm.visible_candidates {
                    assert!(
                        cand.consumed_len <= input.len(),
                        "{ctx}：候选「{}」消费了 {} 键，超过输入的 {} 键",
                        cand.text,
                        cand.consumed_len,
                        input.len()
                    );
                }
            }
        }
    }

    /// 首选候选只覆盖前缀时（AI / 个人记忆把部分匹配的词排到首位），
    /// 编码栏仍然必须补全到整串输入。这里直接把 spans 截成前缀来构造该场景。
    #[test]
    #[ignore = "Nova 引擎数据未接入当前分支"]
    fn view_model_pads_tail_when_top_candidate_covers_prefix_only() {
        let mut session = session_with(ShuangpinScheme::Xiaohe);
        type_keys(&mut session, "dbhdjd");
        let prefix: Vec<SegmentSpan> = session
            .last_syllable_spans
            .iter()
            .filter(|s| s.end <= 3)
            .cloned()
            .collect();
        assert!(!prefix.is_empty(), "构造前提：应能取到覆盖 `dbh` 的前缀音节");
        session.last_syllable_spans = prefix;

        let vm = session.build_view_model();
        assert_view_covers_every_key(&vm, "dbhdjd", "首选只覆盖前缀");
        assert_eq!(
            vm.preedit_text, "db'h'djd",
            "编码栏应补成完整的三段，实际 {:?}",
            vm.preedit_text
        );
    }

    /// 逐键输入 / 逐键删除过程中，每一步的编码栏都必须完整。
    /// 用户报的第二个症状就是「删掉一个编码后编码栏又不对了」——
    /// 只测终态会漏掉中间某一步的截断。
    #[test]
    #[ignore = "Nova 引擎数据未接入当前分支"]
    fn view_model_stays_complete_while_typing_and_deleting() {
        let mut session = session_with(ShuangpinScheme::Xiaohe);
        let mut typed = String::new();
        for ch in "dbhdjd".chars() {
            typed.push(ch);
            session.process_key(VirtualKey::Char(ch));
            let vm = session.build_view_model();
            assert_view_covers_every_key(&vm, &typed, &format!("逐键输入到 {typed:?}"));
        }
        // 逐键退格：每删一个键，剩余编码仍然必须完整显示
        while !typed.is_empty() {
            session.process_key(VirtualKey::Backspace);
            typed.pop();
            let vm = session.build_view_model();
            if typed.is_empty() {
                assert!(
                    vm.preedit_text.is_empty(),
                    "删空后编码栏应为空，实际 {:?}",
                    vm.preedit_text
                );
            } else {
                assert_view_covers_every_key(&vm, &typed, &format!("退格到 {typed:?}"));
            }
        }
    }

    /// 双拼历史问题逐条钉死：单键不空、奇数键组词、长串不出原始按键候选。
    /// 这些都是真机上踩过的回归，具体结果写死在断言里，防止再退化。
    #[test]
    fn shuangpin_history_regressions_stay_fixed() {
        // ① 只敲一个声母：候选不能为空，首选应与全拼的声母结果一致
        let mut quanpin = session_with(ShuangpinScheme::None);
        type_keys(&mut quanpin, "w");
        let quanpin_top = quanpin.build_view_model().visible_candidates[0]
            .text
            .clone();
        assert_eq!(quanpin_top, "我", "全拼 `w` 的首选应是「我」");
        for scheme in ShuangpinScheme::ALL {
            let mut session = session_with(scheme);
            type_keys(&mut session, "w");
            let vm = session.build_view_model();
            assert!(
                !vm.visible_candidates.is_empty(),
                "{}：只敲一个键时候选不能为空",
                scheme.label()
            );
            assert_eq!(
                vm.visible_candidates[0].text,
                quanpin_top,
                "{}：单键首选应与全拼一致",
                scheme.label()
            );
        }

        // ② 奇数键：整音节 + 下一个音节的声母，组出的词必须覆盖全部按键并排在首选
        for (input, expected) in [
            ("wom", "我们"),
            ("nid", "你的"),
            ("tam", "他们"),
            ("nihcm", "你好吗"),
        ] {
            let mut session = session_with(ShuangpinScheme::Xiaohe);
            type_keys(&mut session, input);
            let vm = session.build_view_model();
            let top = vm
                .visible_candidates
                .first()
                .unwrap_or_else(|| panic!("小鹤 {input:?} 不该没有候选"));
            assert_eq!(top.text, expected, "小鹤 {input:?} 首选应是「{expected}」");
            assert_eq!(
                top.consumed_len,
                input.len(),
                "小鹤 {input:?} 的「{expected}」必须消费全部按键"
            );
        }

        // ③ 长串已经解出中文时，不能把原始按键串当英文候选塞给用户
        let mut session = session_with(ShuangpinScheme::Xiaohe);
        type_keys(&mut session, "xmzduiveyhde");
        let vm = session.build_view_model();
        assert_eq!(
            vm.visible_candidates[0].text, "现在是这样的",
            "长串首选应是「现在是这样的」"
        );
        assert!(
            !vm.visible_candidates.iter().any(|c| c.text == "xmzduiveyhde"),
            "候选栏不该出现原始按键串：{:?}",
            vm.visible_candidates
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>()
        );
    }

    /// 分号键方案（微软 / 搜狗 / 紫光用 `;` 打 `ing`）：`;` 是编码的一部分，
    /// 编码栏必须原样显示，不能被当成标点切开或丢掉。
    #[test]
    #[ignore = "Nova 引擎数据未接入当前分支"]
    fn semicolon_scheme_preedit_keeps_the_semicolon_key() {
        for scheme in [
            ShuangpinScheme::MsPy,
            ShuangpinScheme::Sogou,
            ShuangpinScheme::Ziguang,
        ] {
            let table = scheme.scheme().expect("双拼方案键位表");
            let input = table
                .encode("bing")
                .map(|code| String::from_utf8(code.to_vec()).unwrap())
                .unwrap_or_else(|| panic!("{} 编不出「bing」", table.label));
            assert!(
                input.contains(';'),
                "{} 的 bing 应落在分号键上，实际 {input:?}",
                table.label
            );

            let mut session = session_with(scheme);
            type_keys(&mut session, &input);
            let vm = session.build_view_model();
            let ctx = format!("{} 输入 {input:?}", table.label);
            assert_view_covers_every_key(&vm, &input, &ctx);
            assert!(
                vm.preedit_text.contains(';'),
                "{ctx}：编码栏必须保留分号，实际 {:?}",
                vm.preedit_text
            );
            assert!(
                !vm.visible_candidates.is_empty(),
                "{ctx}：应有候选"
            );
        }
    }

    /// 删词（Windows 单 Delete / iOS 长按）与清空记忆：两端 UI 最终都落到这两个方法。
    /// 删除按「可见候选下标」定位，删后必须立刻重排，让被记忆顶起来的词掉下去。
    #[test]
    fn forget_candidate_and_clear_memory_take_effect() {
        let mut session = session_with(ShuangpinScheme::None);
        // 教引擎反复选「誓言」：主动改选每次 +6.5，几次就把该编码的首选顶成它
        for _ in 0..3 {
            session.core.user_dict.record_commit("shiyan", "誓言", None);
        }
        type_keys(&mut session, "shiyan");
        let vm = session.build_view_model();
        let before = vm
            .visible_candidates
            .iter()
            .position(|c| c.text == "誓言")
            .unwrap_or_else(|| {
                panic!(
                    "词典里应有「誓言」，实际前六：{:?}",
                    vm.visible_candidates
                        .iter()
                        .take(6)
                        .map(|c| c.text.as_str())
                        .collect::<Vec<_>>()
                )
            });
        assert!(
            before < 3,
            "个人记忆应把「誓言」顶到前列，实际第 {before} 位"
        );

        // 长按删词前先问「能不能删」：来自个人记忆 → true；纯系统词库词 → false
        assert!(
            session.can_forget_visible_candidate(before),
            "个人记忆候选长按应可删（才弹删除按钮）"
        );

        let (removed, after) = session.forget_visible_candidate(before);
        assert!(removed, "该候选来自个人记忆，应当删到");
        let after_pos = after
            .visible_candidates
            .iter()
            .position(|c| c.text == "誓言");
        assert!(
            after_pos.is_none_or(|i| i > before),
            "删记忆后「誓言」应下降或消失：删前第 {before} 位，删后 {after_pos:?}"
        );
        assert!(
            session.core.user_dict.records.is_empty(),
            "该编码的词频记录应清空"
        );

        // 同一位置再删：个人记忆已经没有了（词库自带的词删不掉，返回 false）
        let (removed_again, _) = session.forget_visible_candidate(before.min(after.visible_candidates.len().saturating_sub(1)));
        assert!(!removed_again, "没有个人记忆可删时应返回 false");
        assert!(
            !session.can_forget_visible_candidate(before),
            "删完个人记忆后长按不该再弹删除按钮"
        );

        // 清空全部个人记忆：词频记录清空，候选仍按系统词库正常给出
        session.core.user_dict.record_commit("women", "我们", None);
        assert!(!session.core.user_dict.records.is_empty());
        let cleared = session.clear_user_memory();
        assert!(
            session.core.user_dict.records.is_empty(),
            "清空后不该有任何词频记录"
        );
        assert!(
            !cleared.visible_candidates.is_empty(),
            "清空记忆不影响系统词库，候选仍应正常"
        );
    }

    /// 固定输出「那是用起来」的假 Nova 打分后端：不依赖真实 GGUF / llama.cpp。
    struct FixedNovaScorer;

    struct FixedNovaSession {
        next_node: usize,
        /// 节点句柄 -> 已生成字数（根节点为 0）
        depths: HashMap<usize, usize>,
    }

    impl ime_ai::NovaScoreSession for FixedNovaSession {
        fn append(&mut self, items: &[(usize, i64)]) -> Result<Vec<usize>, ime_ai::ScoreError> {
            let mut out = Vec::with_capacity(items.len());
            for (parent, _token) in items {
                let depth = self.depths.get(parent).copied().unwrap_or(0) + 1;
                let node = self.next_node;
                self.next_node += 1;
                self.depths.insert(node, depth);
                out.push(node);
            }
            Ok(out)
        }

        fn logprob(&mut self, node: usize, targets: &[i64]) -> Result<Vec<f64>, ime_ai::ScoreError> {
            // token id 与测试词表一致：0=[CLS]，1..=5=那/是/用/起/来。
            // depth 为已生成字数，下一个字固定取 preferred。
            let depth = self.depths.get(&node).copied().unwrap_or(0);
            let preferred = (depth + 1).min(5) as i64;
            Ok(targets
                .iter()
                .map(|&t| if t == preferred { 0.0 } else { -10.0 })
                .collect())
        }

        fn release(&mut self, _node: usize) {}
    }

    impl ime_ai::NovaScorer for FixedNovaScorer {
        fn model_id(&self) -> String {
            "fixed-nova".to_string()
        }

        fn short_tag(&self) -> String {
            "Nova test".to_string()
        }

        fn begin(
            &self,
            _base_tokens: &[i64],
        ) -> Result<Box<dyn ime_ai::NovaScoreSession>, ime_ai::ScoreError> {
            let mut depths = HashMap::new();
            depths.insert(0, 0);
            Ok(Box::new(FixedNovaSession { next_node: 1, depths }))
        }
    }

    fn ziranma_code(syllable: &str) -> String {
        let scheme = ime_core::ShuangpinScheme::Ziranma
            .scheme()
            .expect("自然码方案应存在");
        let [a, b] = scheme.encode(syllable).expect("应是有效音节");
        String::from_utf8_lossy(&[a, b]).to_string()
    }

    /// 只在测试临时目录里写一份最小 GGUF（仅 `tokenizer.ggml.tokens`）和 charmap。
    fn write_fixed_nova_model(tag: &str, pairs: &[(&str, char)]) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "ime_session_nova_{}_{}",
            tag,
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut tokens: Vec<String> = vec!["[CLS]".to_string()];
        for (_, ch) in pairs {
            tokens.push(ch.to_string());
        }
        let mut gguf = Vec::new();
        gguf.extend_from_slice(b"GGUF");
        gguf.extend_from_slice(&3u32.to_le_bytes());
        gguf.extend_from_slice(&0u64.to_le_bytes()); // tensor_count
        gguf.extend_from_slice(&1u64.to_le_bytes()); // kv_count
        let key = b"tokenizer.ggml.tokens";
        gguf.extend_from_slice(&(key.len() as u64).to_le_bytes());
        gguf.extend_from_slice(key);
        gguf.extend_from_slice(&9u32.to_le_bytes()); // ARRAY
        gguf.extend_from_slice(&8u32.to_le_bytes()); // STRING
        gguf.extend_from_slice(&(tokens.len() as u64).to_le_bytes());
        for tok in &tokens {
            gguf.extend_from_slice(&(tok.len() as u64).to_le_bytes());
            gguf.extend_from_slice(tok.as_bytes());
        }
        let model_path = dir.join("fixed-nova.gguf");
        std::fs::write(&model_path, &gguf).unwrap();

        let mut charmap = String::new();
        for (syllable, ch) in pairs {
            charmap.push_str(&format!("{}\t{}\n", ziranma_code(syllable), ch));
        }
        let charmap_path = dir.join("charmap.tsv");
        std::fs::write(&charmap_path, &charmap).unwrap();
        (model_path, charmap_path)
    }

    /// 回归：Nova 模式下用「那 / 使用 / 起来」逐段手动选词，不能被模型整句「那是用起来」覆盖。
    /// 曾经的 bug：锁词后 `recompute_candidates` 仍用整条拼音请求 Nova，缓存命中后把整句
    /// 插回首位（并提权），最后上屏成了「那是用起来」。
    #[test]
    #[ignore = "Nova 引擎数据未接入当前分支"]
    fn test_pinned_manual_choice_is_not_overwritten_by_nova_sentence() {
        use ime_ai::{NovaConfig, NovaEngine, NovaGenerator};
        use std::time::{Duration, Instant};

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let pairs = [("na", '那'), ("shi", '是'), ("yong", '用'), ("qi", '起'), ("lai", '来')];
        let (model_path, charmap_path) = write_fixed_nova_model("pin", &pairs);
        let cfg = NovaConfig {
            enabled: true,
            engine: NovaEngine::Gpt2Charmap,
            model_path: model_path.to_string_lossy().to_string(),
            charmap_path: charmap_path.to_string_lossy().to_string(),
            prompt_prefix: String::new(),
            ..NovaConfig::default()
        };
        let generator = NovaGenerator::new(cfg, &lexicon)
            .unwrap()
            .with_scorer(Arc::new(FixedNovaScorer));
        let _ = std::fs::remove_file(&model_path);
        let _ = std::fs::remove_file(&charmap_path);

        let mut session = KeySession::new(
            ImeCoreEngine::new(lexicon.clone()),
            DualModeAiOrchestrator::default(),
        );
        session.local_model_mode = LocalModelMode::NovaGpt2;
        session.set_nova_generator(Some(generator));

        type_str(&mut session, "nashiyongqilai");
        let deadline = Instant::now() + Duration::from_secs(10);
        while session.nova_result_pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!session.nova_result_pending(), "Nova 后台计算超时");
        session.refresh_candidates_after_ai();
        let shown: Vec<&str> = session.current_candidates.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(shown.first().copied(), Some("那是用起来"), "Nova 整句应为首选：{shown:?}");
        assert!(session.current_candidates[0].tag.contains("Nova"), "{shown:?}");

        // 手动选「那」：锁定词块后不应再走 Nova 整句生成
        assert!(
            matches!(pick(&mut session, "那", 2), KeyAction::EatAndUpdateUi(_)),
            "应能选中「那」"
        );
        assert!(!session.pinned_segments.is_empty(), "「那」应锁定");
        let after_na: Vec<String> = session
            .current_candidates
            .iter()
            .map(|c| format!("{}[{}]", c.text, c.tag))
            .collect();
        assert!(
            !session.current_candidates.iter().any(|c| c.tag.contains("Nova")),
            "锁词后不应再混入 Nova 整句候选：{after_na:?}"
        );
        assert!(!session.nova_result_pending(), "锁词后不应再提交 Nova 整句请求");

        // 继续手动选「使用」→「起来」，上屏应为用户选的「那使用起来」
        match pick(&mut session, "使用", 9) {
            KeyAction::EatAndUpdateUi(_) => {}
            other => panic!("选「使用」应只更新候选，实际 {other:?}"),
        }
        match pick(&mut session, "起来", 14) {
            KeyAction::EatAndCommit { committed_text, .. } => {
                assert_eq!(committed_text, "那使用起来");
            }
            other => panic!("选「起来」应上屏「那使用起来」，实际 {other:?}"),
        }
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!(
            "ime_session_nova_pin_{}",
            std::process::id()
        )));
    }

    /// 回归：词库对整串输入已有可信整词（如「翻页键」）时，Nova 字级 beam 生成的同音生造组合
    /// （如「范爷减」）不能靠提权把它从首位挤掉——否则用户打完最后编码后正确整词反而消失。
    /// 模型结果仍保留在候选池里，用户可在整句面板查看/点选。
    ///
    /// 同时覆盖「结果不稳定」：反复刷新、且中途模拟用户翻页/选中导航，首位都必须稳定在整词，
    /// 不能在整词与模型生造句之间跳动（用户反馈的「偶尔对、经常不同」）。
    #[test]
    #[ignore = "Nova 引擎数据未接入当前分支"]
    fn test_lexicon_exact_word_not_pushed_down_by_nova_homophone() {
        use ime_ai::{NovaConfig, NovaEngine, NovaGenerator};
        use std::time::{Duration, Instant};

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent().unwrap().parent().unwrap().to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();

        // 先确认词库里「翻页键」是完整覆盖输入的单段整词（本测试的前提）。
        let mut plain = KeySession::new(ImeCoreEngine::new(lexicon.clone()), DualModeAiOrchestrator::default());
        type_str(&mut plain, "fanyejian");
        let exact = plain.current_candidates.iter().find(|c| c.text == "翻页键");
        assert!(
            exact.is_some_and(|c| c.segments.len() == 1 && c.consumed_len == "fanyejian".len()),
            "词库应有整词「翻页键」：{:?}",
            plain.current_candidates.iter().take(6).map(|c| &c.text).collect::<Vec<_>>()
        );

        // fixed scorer 让 beam 输出生造组合「范爷减」，而词库整词是「翻页键」。
        let pairs = [
            ("fan", '范'), ("ye", '爷'), ("jian", '减'),
            ("fan", '翻'), ("ye", '页'), ("jian", '键'),
        ];
        let (model_path, charmap_path) = write_fixed_nova_model("diag", &pairs);
        let cfg = NovaConfig {
            enabled: true, engine: NovaEngine::Gpt2Charmap,
            model_path: model_path.to_string_lossy().to_string(),
            charmap_path: charmap_path.to_string_lossy().to_string(),
            prompt_prefix: String::new(), ..NovaConfig::default()
        };
        let generator = NovaGenerator::new(cfg, &lexicon).unwrap().with_scorer(Arc::new(FixedNovaScorer));
        let _ = std::fs::remove_file(&model_path);
        let _ = std::fs::remove_file(&charmap_path);
        let mut session = KeySession::new(ImeCoreEngine::new(lexicon), DualModeAiOrchestrator::default());
        session.local_model_mode = LocalModelMode::NovaGpt2;
        session.set_nova_generator(Some(generator));
        type_str(&mut session, "fanyejian");
        let deadline = Instant::now() + Duration::from_secs(10);
        while session.nova_result_pending() && Instant::now() < deadline { std::thread::sleep(Duration::from_millis(2)); }
        session.refresh_candidates_after_ai();

        let top = session.current_candidates.first().expect("应有候选");
        assert_eq!(top.text, "翻页键", "词库可信整词应保持在首位：{:?}",
            session.current_candidates.iter().take(6).map(|c| c.text.as_str()).collect::<Vec<_>>());
        // 模型结果不能整个丢失：仍在候选池里供整句面板查看。
        assert!(
            session.current_candidates.iter().any(|c| c.text == "范爷减"),
            "Nova 生造组合应保留在候选池里：{:?}",
            session.current_candidates.iter().map(|c| c.text.as_str()).collect::<Vec<_>>()
        );

        // 稳定性：反复 refresh、并模拟用户翻到下一页/选中非首项，首位都不能跳到生造句。
        for round in 0..5 {
            if round % 2 == 1 {
                session.current_page = 0;
                session.selected_candidate_index = 1;
                session.full_sentence_selected = true;
            } else {
                session.current_page = 0;
                session.selected_candidate_index = 0;
                session.full_sentence_selected = false;
            }
            session.refresh_candidates_after_ai();
            assert_eq!(
                session.current_candidates.first().map(|c| c.text.as_str()),
                Some("翻页键"),
                "第 {round} 轮刷新后首位应稳定在词库整词"
            );
        }
    }

    /// 回归：用户锁定词块后模型不能整体失效——改选一个字后其余词块仍应带模型置信度
    /// （不再全部 0%），且锁定的字不能被模型整句改回去。
    #[test]
    #[ignore = "Nova 引擎数据未接入当前分支"]
    fn test_nova_still_scores_after_pin() {
        use ime_ai::{NovaConfig, NovaEngine, NovaGenerator};
        use std::time::{Duration, Instant};

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let pairs = [("na", '那'), ("shi", '是'), ("yong", '用'), ("qi", '起'), ("lai", '来')];
        let (model_path, charmap_path) = write_fixed_nova_model("pin-score", &pairs);
        let cfg = NovaConfig {
            enabled: true,
            engine: NovaEngine::Gpt2Charmap,
            model_path: model_path.to_string_lossy().to_string(),
            charmap_path: charmap_path.to_string_lossy().to_string(),
            prompt_prefix: String::new(),
            ..NovaConfig::default()
        };
        let generator = NovaGenerator::new(cfg, &lexicon)
            .unwrap()
            .with_scorer(Arc::new(FixedNovaScorer));
        let _ = std::fs::remove_file(&model_path);
        let _ = std::fs::remove_file(&charmap_path);

        let mut session = KeySession::new(
            ImeCoreEngine::new(lexicon.clone()),
            DualModeAiOrchestrator::default(),
        );
        session.local_model_mode = LocalModelMode::NovaGpt2;
        session.set_nova_generator(Some(generator));

        type_str(&mut session, "nashiyongqilai");
        let deadline = Instant::now() + Duration::from_secs(10);
        while session.nova_result_pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        session.refresh_candidates_after_ai();

        // 模拟用户在整句面板点焦点块改字：把第 1 块「是」改成「用」（pick_nova_choice 路径）
        let act = session.pick_nova_choice(0, 1, 2, 1, "用");
        assert!(matches!(act, KeyAction::EatAndUpdateUi(_)), "应更新候选：{act:?}");
        assert!(!session.pinned_segments.is_empty(), "改选应锁定该段");

        let vm = session.build_view_model();
        let first = vm.visible_candidates.first().expect("应有候选");
        let blocks = vm
            .candidate_blocks
            .first()
            .expect("整句模式应有词块");
        assert!(
            blocks.iter().any(|b| b.confidence > 0.0),
            "锁定词块后模型应继续打分，置信度不应全为 0：{blocks:?}"
        );
        assert!(
            blocks.iter().any(|b| b.pinned),
            "用户选中的词块应标 pinned：{blocks:?}"
        );
        assert!(
            first.text.starts_with('那'),
            "用户选字不能被模型整句改回：{}",
            first.text
        );
    }

    /// 端到端：星语 Nova 模型模式下，输入小鹤双拼「本机已有模型是应该会直接写出」，
    /// 后台模型重排完成后首选应为目标句。需要本机探针 llama-server 在线（见
    /// `ime-ai/src/nova.rs` 的 `live_nova_sentence_choice`）：
    /// `cargo test -p ime-session live_nova_sentence_choice_end_to_end -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_nova_sentence_choice_end_to_end() {
        use ime_ai::{NovaConfig, NovaEngine, NovaGenerator};
        use std::time::{Duration, Instant};

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let cases = [
            (
                "http://127.0.0.1:19436/v1",
                NovaEngine::Gpt2Charmap,
                "D:/tmp/nova_models/nova-1-lite.gguf",
                "D:/WorkSpace/nova-model/charmap.tsv",
                "输入法整句：",
            ),
            (
                "http://127.0.0.1:19437/v1",
                NovaEngine::Gpt2Charmap,
                "D:/tmp/rust_stripped.gguf",
                "D:/WorkSpace/nova-model/charmap.tsv",
                "",
            ),
            (
                "http://127.0.0.1:19438/v1",
                NovaEngine::PinyinGeneration,
                "D:/tmp/nova_models/nova-1-large.gguf",
                "",
                "下面是一句通顺的中文：",
            ),
            (
                "http://127.0.0.1:19439/v1",
                NovaEngine::PinyinGeneration,
                "D:/tmp/ultra_extract/model.gguf",
                "",
                "下面是一句通顺的中文：",
            ),
        ];
        for (api_base, engine, model_path, charmap_path, prompt_prefix) in cases {
            let cfg = NovaConfig {
                enabled: true,
                api_base: api_base.to_string(),
                engine,
                model_path: model_path.to_string(),
                charmap_path: charmap_path.to_string(),
                prompt_prefix: prompt_prefix.to_string(),
                ..NovaConfig::default()
            };
            let gen = NovaGenerator::new(cfg, &lexicon).unwrap();
            let mut session = KeySession::new(
                ImeCoreEngine::new(lexicon.clone()),
                DualModeAiOrchestrator::default(),
            );
            session.local_model_mode = LocalModelMode::NovaGpt2;
            session.set_nova_generator(Some(gen));
            session.set_shuangpin(ime_core::ShuangpinScheme::Xiaohe);
            // 小鹤双拼：本(bf) 机(ji) 已(yi) 有(yz) 模(mo) 型(xk) 是(ui) 应(yk) 该(gd) 会(hv) 直(vi) 接(jp) 写(xp) 出(iu)
            type_str(&mut session, "bfjiyiyzmoxkuiykgdhvvijpxpiu");
            let deadline = Instant::now() + Duration::from_secs(20);
            while session.nova_result_pending() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(!session.nova_result_pending(), "{api_base} 超时未返回 Nova 结果");
            session.refresh_candidates_after_ai();
            let top = session.current_candidates.first().map(|c| c.text.clone());
            println!("== {api_base} {:?} -> 首选 {top:?}", engine);
            assert_eq!(
                top.as_deref(),
                Some("本机已有模型是应该会直接写出"),
                "api_base={api_base}"
            );
        }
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
    /// 回归「打完编码首屏显示的不是 Nova 首选，按左方向键移动光标后才正确」：
    /// 服务启动时只安装了 Nova 生成器、没把持久化配置里的 NovaGpt2 同步进会话，
    /// `local_model_mode` 停在 Off → Nova 整句被按「补充候选」压到词库后面、`nova_promoted`
    /// 恒为 None，首屏显示词库首选（如「测试」「握」）；按 ← 走局部音节候选时，
    /// 候选文本又恰好命中 `nova_blocks_by_text` 拿到模型词块，看起来反而正确。
    /// 现在 `set_nova_generator(Some(_))` 自身必须把会话切到 NovaGpt2，模型整句排第一且词块对齐。
    #[test]
    fn installing_nova_generator_promotes_model_sentence_to_front() {
        use ime_ai::{NovaConfig, NovaEngine, NovaGenerator};
        use std::time::{Duration, Instant};

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let pairs = [("na", '那'), ("shi", '是'), ("yong", '用'), ("qi", '起'), ("lai", '来')];
        let (model_path, charmap_path) = write_fixed_nova_model("promote", &pairs);
        let cfg = NovaConfig {
            enabled: true,
            engine: NovaEngine::Gpt2Charmap,
            model_path: model_path.to_string_lossy().to_string(),
            charmap_path: charmap_path.to_string_lossy().to_string(),
            prompt_prefix: String::new(),
            ..NovaConfig::default()
        };
        let generator = NovaGenerator::new(cfg, &lexicon)
            .unwrap()
            .with_scorer(Arc::new(FixedNovaScorer));
        let _ = std::fs::remove_file(&model_path);
        let _ = std::fs::remove_file(&charmap_path);

        // 模拟服务启动路径：不手动设 local_model_mode（默认 Off），只安装生成器。
        let mut session = KeySession::new(
            ImeCoreEngine::new(lexicon.clone()),
            DualModeAiOrchestrator::default(),
        );
        assert_eq!(session.local_model_mode, LocalModelMode::Off);
        session.set_nova_generator(Some(generator));
        assert_eq!(
            session.local_model_mode,
            LocalModelMode::NovaGpt2,
            "安装 Nova 生成器后会话必须进入星语 NovaGpt2 模式"
        );

        type_str(&mut session, "nashiyongqilai");
        let deadline = Instant::now() + Duration::from_secs(10);
        while session.nova_result_pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!session.nova_result_pending(), "Nova 后台计算超时");
        let vm = session.refresh_candidates_after_ai();
        assert_eq!(
            vm.visible_candidates.first().map(|c| c.text.as_str()),
            Some("那是用起来"),
            "Nova 整句必须为首选，不能被压到词库候选后面"
        );
        let blocks = vm.candidate_blocks.first().cloned().unwrap_or_default();
        let block_text: String = blocks.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(block_text, "那是用起来", "首屏词块必须拼出首选整句文本");
        assert!(
            blocks.iter().all(|b| b.end > b.start),
            "词块区间必须有效：{blocks:?}"
        );
    }

    /// 对齐星语 nova_lm.cc 的 repick_min_syllables：短输入（<3 音节）且无上文时，
    /// 模型只给备选/橙色提示，不覆盖词库 + 用户词频的首选（避免"先显示是、模型回来又改"的跳变）。
    #[test]
    fn nova_can_repick_matches_xingyu_short_input_rule() {
        // 单字、2 字词无上文：不让模型改首选
        assert!(!nova_can_repick(1, false), "单字无上文不应 repick");
        assert!(!nova_can_repick(2, false), "2 字词无上文不应 repick");
        // 3 音节及以上：模型照常 repick（星语 repick_min_syllables = 3）
        assert!(nova_can_repick(3, false), "3 音节应允许 repick");
        assert!(nova_can_repick(5, false), "长句应允许 repick");
        // 有左侧上文：哪怕单字/2 字词也允许 repick（星语 can_repick 的 context 分支）
        assert!(nova_can_repick(1, true), "单字有上文应允许 repick");
        assert!(nova_can_repick(2, true), "2 字词有上文应允许 repick");
    }

    /// 双拼旧词库记录是按原始按键写入的（如 `hzxr -> 候选`），
    /// 构造记忆候选时必须解成全拼音节，否则 Nova 会拿 `hz`/`xr` 当拼音码生成「黑旋」。
    #[test]
    #[ignore = "Nova 引擎数据未接入当前分支"]
    fn shuangpin_legacy_key_records_decode_to_full_pinyin_spans() {
        let mut session = new_test_session();
        session.set_shuangpin(ShuangpinScheme::Xiaohe);
        session
            .core
            .user_dict
            .record_commit_ex("hzxr", "候选", None, true);
        let l1 = session.core.decode_with_pins(
            "hzxr",
            session.active_scene,
            "",
            &Default::default(),
        );
        let cand = l1
            .candidates
            .iter()
            .find(|c| c.text == "候选")
            .expect("应召回记忆候选「候选」");
        let pinyins: Vec<&str> = cand.syllable_spans.iter().map(|s| s.pinyin.as_str()).collect();
        assert_eq!(pinyins, vec!["hou", "xuan"], "记忆候选音节必须是全拼");
    }

    /// 双拼整句编码下误存的单字记忆（`tadehzxrzihc -> 号`）不能顶掉整句首选。
    #[test]
    fn shuangpin_whole_sentence_key_single_char_memory_is_ignored() {
        let mut session = new_test_session();
        session.set_shuangpin(ShuangpinScheme::Xiaohe);
        session
            .core
            .user_dict
            .record_commit_ex("tadehzxrzihc", "号", None, true);
        let l1 = session.core.decode_with_pins(
            "tadehzxrzihc",
            session.active_scene,
            "",
            &Default::default(),
        );
        let top = l1.candidates.first().expect("应有候选");
        assert_ne!(top.text, "号", "整句编码下误存的单字不能成为首选");
        assert!(
            top.text.chars().count() >= 4,
            "整句输入应优先整句/多字候选，实际 {}",
            top.text
        );
        assert!(
            top.syllable_spans.iter().all(|s| s.pinyin != "hz" && s.pinyin != "xr" && s.pinyin != "hc"),
            "音节 span 必须携带全拼而非双拼按键: {:?}",
            top.syllable_spans.iter().map(|s| s.pinyin.as_str()).collect::<Vec<_>>()
        );
    }

    /// 双拼下提交候选时，用户词库必须按全拼编码记账（`ceshi`），不能写原始按键（`ceui`）。
    #[test]
    fn shuangpin_commit_records_full_pinyin_key() {
        let mut session = new_test_session();
        session.set_shuangpin(ShuangpinScheme::Xiaohe);
        type_str(&mut session, "ceui");
        let idx = session
            .current_candidates
            .iter()
            .position(|c| c.text == "测试")
            .expect("应能解出「测试」");
        assert!(idx < session.page_size, "「测试」应在第一页");
        session.select_visible_candidate(idx);
        assert!(
            session.core.user_dict.custom_words.contains_key("ceshi"),
            "应按全拼编码 ceshi 记录: {:?}",
            session.core.user_dict.custom_words.keys().collect::<Vec<_>>()
        );
        assert!(
            !session.core.user_dict.custom_words.contains_key("ceui"),
            "不能把双拼原始按键写进用户词库"
        );
    }

    /// 整句焦点块备选可翻页：备选池超过一页（6 个）时，PageDown/PageUp 翻的是备选列，
    /// 不动经典候选的 current_page；每页只把 6 个备选交给 UI。
    #[test]
    fn test_nova_alternatives_paging() {
        let mut session = new_test_session();
        session.candidate_mode = CandidateMode::Sentence;
        type_str(&mut session, "nihao");
        // 直接铺一个 14 项的焦点备选池，模拟词库同音词很多（如 ye → 业/夜/叶/野/爷/…）。
        session.nova_focus_alts = (0..14)
            .map(|i| CandidateBlockAlternative {
                text: format!("备{i:02}"),
                confidence: 0.0,
                from: Some(0),
            })
            .collect();
        session.nova_alt_page = 0;
        // 让首选整句有一个覆盖 0..2 的焦点块，好让 build_view_model 把备选挂上去。
        if let Some(first) = session.current_candidates.first_mut() {
            first.syllable_spans = vec![
                SegmentSpan::plain(0, 2, "你", "ni"),
                SegmentSpan::plain(2, 5, "好", "hao"),
            ];
        }
        session.cursor_pos = 1; // 光标落在第 0 个音节上 → 有焦点块
        session.cursor_syllable_mode = true;

        let page0 = session.build_view_model();
        let alts0: Vec<String> = page0.candidate_blocks[0]
            .iter()
            .find(|b| b.focused)
            .map(|b| b.alternatives.iter().map(|a| a.text.clone()).collect())
            .unwrap_or_default();
        assert_eq!(alts0.len(), 6, "第 1 页应只给 6 个备选：{alts0:?}");
        assert_eq!(alts0[0], "备00");
        assert_eq!(page0.nova_alt_pages, 3, "14 项应分 3 页");

        session.process_key(VirtualKey::PageDown);
        let page1 = session.build_view_model();
        let alts1: Vec<String> = page1.candidate_blocks[0]
            .iter()
            .find(|b| b.focused)
            .map(|b| b.alternatives.iter().map(|a| a.text.clone()).collect())
            .unwrap_or_default();
        assert_eq!(alts1[0], "备06", "翻到第 2 页应从第 7 项开始：{alts1:?}");
        assert_eq!(page1.nova_alt_page, 1);
        assert_eq!(
            session.current_page, 0,
            "整句模式翻页不应改动经典候选页码"
        );

        // 再翻到最后一页（只有 2 项），再翻不应越界。
        session.process_key(VirtualKey::PageDown);
        let page2 = session.build_view_model();
        let alts2: Vec<String> = page2.candidate_blocks[0]
            .iter()
            .find(|b| b.focused)
            .map(|b| b.alternatives.iter().map(|a| a.text.clone()).collect())
            .unwrap_or_default();
        assert_eq!(alts2.len(), 2, "最后一页应只剩 2 项：{alts2:?}");
        session.process_key(VirtualKey::PageDown);
        assert_eq!(session.nova_alt_page, 2, "不应翻过最后一页");

        session.process_key(VirtualKey::PageUp);
        assert_eq!(session.nova_alt_page, 1, "PageUp 应回到上一页");
    }

    /// 整句模式按 ←：照搬星语 nova_tree_keys/focused_index：
    /// ← 每次只移动一个字母编码，焦点落在光标左侧字母所在音节对应的词块，
    /// 从右往左逐音节移动，并在焦点块上展开备选；整句候选本身保持不变。
    #[test]
    fn sentence_mode_left_arrow_focuses_block_left_of_cursor() {
        let mut session = new_test_session();
        session.set_shuangpin(ShuangpinScheme::Xiaohe);
        session.candidate_mode = CandidateMode::Sentence;
        type_str(&mut session, "tadehzxrzihc");
        assert_eq!(session.last_syllable_spans.len(), 6);

        // 光标在句尾：没有焦点（总览块模式）。
        let vm_end = session.build_view_model();
        assert_eq!(vm_end.active_syllable_index, None);
        let first_end = &vm_end.candidate_blocks[0];
        assert!(
            first_end.iter().all(|b| !b.focused),
            "句尾不应有焦点块: {first_end:?}"
        );

        // 第一次 ←：光标落到最后一个字母 c 前（h|c），光标左侧字母 h 属于 hc(5)，
        // 焦点块是覆盖 hc 的词块（星语截图里是「好」，备选是 hao 的同音字）。
        session.process_key(VirtualKey::Left);
        assert_eq!(session.cursor_pos, 11, "← 一次只移动一个字母");
        let vm1 = session.build_view_model();
        assert_eq!(vm1.active_syllable_index, Some(5));
        assert!(
            vm1.nova_inline_alts.is_empty(),
            "焦点态不输出内联备选池，内联只用于句尾总览的单块短词"
        );
        let fb1 = vm1.candidate_blocks[0]
            .iter()
            .find(|b| b.focused)
            .expect("应按光标左侧字母所在音节聚焦一个词块");
        assert!(
            fb1.start <= 5 && fb1.end > 5,
            "焦点块应覆盖 hc(5)，实际 {:?}",
            fb1
        );
        assert!(!fb1.alternatives.is_empty(), "焦点块应展开备选");
        assert!(
            session.current_candidates.iter().any(|c| c.text.chars().count() == 6),
            "整句模式不应把候选列表替换成局部音节候选: {:?}",
            session
                .current_candidates
                .iter()
                .map(|c| c.text.as_str())
                .take(5)
                .collect::<Vec<_>>()
        );

        // 第二次 ←：光标到 i|h（pos 10），左侧字母 i 属于 zi(4) → 焦点「字」。
        session.process_key(VirtualKey::Left);
        assert_eq!(session.cursor_pos, 10);
        let vm2 = session.build_view_model();
        let fb2 = vm2.candidate_blocks[0]
            .iter()
            .find(|b| b.focused)
            .expect("第二次 ← 应有焦点块");
        assert!(
            fb2.start <= 4 && fb2.end > 4,
            "焦点块应覆盖 zi(4)，实际 {:?}",
            fb2
        );
        assert!(
            fb2.start <= 4 && fb2.end > 4,
            "焦点块应覆盖 zi(4)，实际 {:?}",
            fb2
        );

        // 第三次 ←：光标到 z|i（pos 9），仍在 zi 音节内 → 焦点块不变。
        session.process_key(VirtualKey::Left);
        assert_eq!(session.cursor_pos, 9);
        let vm3 = session.build_view_model();
        let fb3 = vm3.candidate_blocks[0]
            .iter()
            .find(|b| b.focused)
            .expect("第三次 ← 应有焦点块");
        assert_eq!(
            (fb3.start, fb3.end),
            (fb2.start, fb2.end),
            "同一音节内移动字母，焦点块不变"
        );

        // 第四次 ←：光标到 r|z（pos 8），左侧字母 r 属于 xr(3) → 焦点「候选」(hz+xr)。
        session.process_key(VirtualKey::Left);
        assert_eq!(session.cursor_pos, 8);
        let vm4 = session.build_view_model();
        let fb4 = vm4.candidate_blocks[0]
            .iter()
            .find(|b| b.focused)
            .expect("第四次 ← 应有焦点块");
        assert!(
            fb4.start <= 3 && fb4.end > 3,
            "焦点块应覆盖 xr(3)，实际 {:?}",
            fb4
        );
        assert_ne!(
            (fb3.start, fb3.end),
            (fb4.start, fb4.end),
            "焦点应从 zi 词块左移到覆盖 xr 的词块"
        );
        // 焦点块备选：可以包含比词块更长的组词（如「候选」→「候选字」），
        // 每个备选带自己的起始音节（光标音节单字 from = 光标音节，组词 from = 块首音节）。
        assert!(
            fb4.alternatives.iter().any(|a| a.text.chars().count() > 2),
            "焦点块备选应包含跨到后面词块的更长组词: {:?}",
            fb4.alternatives
        );
        assert!(
            fb4.alternatives.iter().any(|a| a.text.chars().count() == 1),
            "焦点块备选应包含更短的单字（重新切分）: {:?}",
            fb4.alternatives
        );

        // 回到句尾：焦点消失。
        session.process_key(VirtualKey::End);
        let vm_end2 = session.build_view_model();
        assert_eq!(vm_end2.active_syllable_index, None);
        assert!(vm_end2.candidate_blocks[0].iter().all(|b| !b.focused));
    }

    /// 整句模式 Tab：照搬星语 jump_block，在候选词块之间向后跳，光标停在词块编码末尾，
    /// 高亮该块并显示该块备选；没有焦点时从第一块开始，到最后一块循环回第一块。
    #[test]
    fn sentence_tab_focuses_word_blocks_in_order() {
        let mut s = new_test_session();
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, "taliuanihao");
        let spans = s.last_syllable_spans.clone();
        let blocks = s.build_view_model().candidate_blocks[0].clone();
        assert!(blocks.len() >= 2, "需要多词块整句，实际: {blocks:?}");
        assert!(blocks.iter().all(|b| !b.focused), "初始句尾无焦点: {blocks:?}");
        assert_eq!(s.cursor_pos, s.input_buffer.len());

        for (i, block) in blocks.iter().enumerate() {
            let act = s.process_key(VirtualKey::Tab);
            assert!(matches!(act, KeyAction::EatAndUpdateUi(_)));
            let vm = s.build_view_model();
            let focused: Vec<_> = vm.candidate_blocks[0]
                .iter()
                .filter(|b| b.focused)
                .collect();
            assert_eq!(focused.len(), 1, "Tab 第 {} 下应只高亮一个词块: {focused:?}", i + 1);
            assert_eq!(focused[0].text, block.text, "Tab 第 {} 下焦点块", i + 1);
            assert_eq!((focused[0].start, focused[0].end), (block.start, block.end));
            let end_byte = spans[block.end - 1].end;
            assert_eq!(
                s.cursor_pos, end_byte,
                "Tab 第 {} 下光标应停在「{}」编码末尾",
                i + 1,
                block.text
            );
            assert!(
                !focused[0].alternatives.is_empty(),
                "Tab 第 {} 下应显示「{}」的备选",
                i + 1,
                block.text
            );
        }

        // 已到最后一块：再按 Tab 循环回第一块。
        let first = blocks.first().unwrap();
        let first_end = spans[first.end - 1].end;
        s.process_key(VirtualKey::Tab);
        assert_eq!(s.cursor_pos, first_end, "末块再按 Tab 应回到第一块编码末尾");
        let vm = s.build_view_model();
        let focused = vm.candidate_blocks[0]
            .iter()
            .find(|b| b.focused)
            .expect("循环后第一块应有焦点");
        assert_eq!(focused.text, first.text);
        assert!(
            !focused.alternatives.is_empty(),
            "循环回第一块后仍应显示该块备选"
        );
    }

    /// 整句模式 Shift+Tab：在单个音节的编码之间向后跳，光标停在音节编码末尾，
    /// 显示该音节单字的备选；没有焦点时从第一个字开始，到最后一个音节循环回第一个。
    #[test]
    fn sentence_shift_tab_focuses_syllables_with_char_alternatives() {
        let mut s = new_test_session();
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, "jintiantianqizhenhao");
        let spans = s.last_syllable_spans.clone();
        assert!(spans.len() >= 3, "需要多音节整句: {spans:?}");

        for (i, span) in spans.iter().enumerate() {
            let act = s.process_key(VirtualKey::ShiftTab);
            assert!(matches!(act, KeyAction::EatAndUpdateUi(_)));
            let vm = s.build_view_model();
            let focused: Vec<_> = vm.candidate_blocks[0]
                .iter()
                .filter(|b| b.focused)
                .collect();
            assert_eq!(focused.len(), 1, "Shift+Tab 第 {} 下应高亮一个词块: {focused:?}", i + 1);
            assert!(
                i >= focused[0].start && i < focused[0].end,
                "Shift+Tab 第 {} 下焦点块应覆盖该音节: {:?}",
                i + 1,
                focused[0]
            );
            assert_eq!(
                s.cursor_pos, span.end,
                "Shift+Tab 第 {} 下光标应停在音节编码末尾",
                i + 1
            );
            let alts = &focused[0].alternatives;
            assert!(!alts.is_empty(), "Shift+Tab 第 {} 下应显示备选", i + 1);
            assert!(
                alts[0].text.chars().count() == 1 && !alts[0].text.is_ascii(),
                "Shift+Tab 第 {} 下应优先显示该音节的单字备选，实际: {:?}",
                i + 1,
                alts.iter().map(|a| a.text.as_str()).collect::<Vec<_>>()
            );
        }

        // 已到最后一个音节：再按 Shift+Tab 循环回第一个音节。
        let first_end = spans.first().unwrap().end;
        s.process_key(VirtualKey::ShiftTab);
        assert_eq!(s.cursor_pos, first_end, "末音节再按 Shift+Tab 应回到首音节编码末尾");
        let vm = s.build_view_model();
        let focused = vm.candidate_blocks[0]
            .iter()
            .find(|b| b.focused)
            .expect("循环后首音节所在词块应有焦点");
        assert!(
            focused.start == 0 && focused.end > 0,
            "循环后应高亮第一个音节所在词块: {:?}",
            focused
        );
    }

    /// Tab 聚焦整词（光标停在块尾）后再按 Shift+Tab：先进入该词块第一个字，
    /// 光标落到第一个音节编码末尾并显示单字备选。
    #[test]
    fn sentence_shift_tab_from_block_focus_enters_first_char() {
        let mut s = new_test_session();
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, "taliuanihao");
        let spans = s.last_syllable_spans.clone();
        let blocks = s.build_view_model().candidate_blocks[0].clone();
        let multi = blocks
            .iter()
            .position(|b| b.end - b.start >= 2)
            .unwrap_or_else(|| panic!("需要多字词块整句: {blocks:?}"));

        // Tab 依次跳到第 multi 个词块（多字词，如「六啊」）。
        for _ in 0..=multi {
            s.process_key(VirtualKey::Tab);
        }
        let block = &blocks[multi];
        assert_eq!(s.cursor_pos, spans[block.end - 1].end);
        assert!(!s.nova_syllable_focus);

        s.process_key(VirtualKey::ShiftTab);
        assert_eq!(
            s.cursor_pos, spans[block.start].end,
            "从整词焦点按 Shift+Tab 应落到该词第一个字的编码末尾"
        );
        assert!(s.nova_syllable_focus);
        let vm = s.build_view_model();
        let focused = vm.candidate_blocks[0]
            .iter()
            .find(|b| b.focused)
            .expect("应有焦点块");
        assert_eq!(focused.text, block.text);
        assert_eq!(
            focused.alternatives[0].text.chars().count(),
            1,
            "应优先显示第一个字的单字备选: {:?}",
            focused.alternatives.iter().map(|a| a.text.as_str()).collect::<Vec<_>>()
        );
    }

    /// 经典候选模式下 Tab 仍保持原行为：输入中途跳选第一个纯英文候选（没有英文候选就只刷新视图），
    /// 不被整句焦点逻辑接管；Shift+Tab 放行给宿主。
    #[test]
    fn classic_mode_tab_still_picks_first_ascii_candidate() {
        let mut s = new_test_session();
        type_str(&mut s, "nihao");
        assert_eq!(s.candidate_mode, CandidateMode::Traditional);
        let before_cursor = s.cursor_pos;
        let act = s.process_key(VirtualKey::Tab);
        assert!(
            matches!(act, KeyAction::EatAndUpdateUi(_) | KeyAction::EatAndCommit { .. }),
            "经典模式 Tab 应保持原行为"
        );
        assert_eq!(s.cursor_pos, before_cursor, "经典模式 Tab 不应移动拼音光标");
        assert_eq!(s.explicit_focus_syllable, None);
        assert!(!s.nova_syllable_focus);

        let act = s.process_key(VirtualKey::ShiftTab);
        assert!(matches!(act, KeyAction::PassThrough), "经典模式 Shift+Tab 应放行");
    }

    /// 触屏点音节改字的一屏排布：4 个同音单字 → 1~2 个多字词 → 其余原序。
    #[test]
    fn touch_syllable_pick_puts_four_single_chars_before_words() {
        let mut session = new_test_session();
        session.set_shuangpin(ShuangpinScheme::Xiaohe);
        session.touch_syllable_editing = true; // iOS 键盘才开这条触屏路径
        type_str(&mut session, "ceuidazingbungcrgd");
        session.click_pinyin_syllable(1, None); // ui = shi

        let vm = session.build_view_model();
        let texts: Vec<String> = vm
            .visible_candidates
            .iter()
            .map(|c| c.text.clone())
            .collect();
        assert!(texts.len() >= 5, "局部候选应够一屏: {texts:?}");
        assert!(
            texts[..4].iter().all(|t| {
                t.chars().count() == 1 && !t.chars().any(|ch| ch.is_ascii())
            }),
            "前 4 个应是同音单字: {:?}",
            &texts[..4]
        );
        assert!(
            texts.iter().skip(4).take(2).any(|t| t.chars().count() > 1),
            "第 5~6 个应出现多字词: {texts:?}"
        );
        assert!(
            texts.iter().position(|t| t == "十大").is_some_and(|i| i >= 4),
            "「十大」不该再压在单字前: {texts:?}"
        );
    }

    // =====================================================================
    // 输入 / 编码焦点 / 候选显示 回归集
    //
    // 这一组固化真机上反复出现、且已修复的问题，防止后续改动重新引入：
    //   R1 点预编辑栏音节 → 焦点必须是「点的那个音节」而不是它左边那个
    //      （整句焦点按「光标左侧字母」算，点音节时光标落在音节起点会错位）。
    //   R2 句中改完前一个音节再点下一个音节 → 下一个音节的备选不能丢。
    //   R3 光标停在词块末尾（星语 whole）→ 仍要保留块首音节单字备选。
    //   R4 方向键走出点选音节 / 回句尾 / 清空输入 → 显式焦点覆盖值必须失效。
    //   R5 方向键移动 / 翻页重建焦点备选 → 模型置信度（概率%）不能被清零。
    // =====================================================================

    /// R1 + R2：句中改字。点 `li` 聚焦 `li`、点 `ua` 聚焦 `ua`；改完 `li` 再点
    /// `ua` 仍要拿到 `ua` 的单字备选。历史 bug：点 ua 焦点落在 li，或改完 li 后
    /// ua 位置只剩整词，导致无法逐字修改。
    #[test]
    #[ignore = "Nova 引擎数据未接入当前分支"]
    fn regression_click_syllable_focus_and_mid_sentence_repick() {
        let mut s = new_test_session();
        s.set_shuangpin(ShuangpinScheme::Xiaohe);
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, "taliuanihao");
        assert_eq!(s.last_syllable_spans.len(), 6);
        assert_eq!(&s.input_buffer[2..4], "li");
        assert_eq!(&s.input_buffer[4..6], "ua");

        // 点 li（光标落在 li 起点）：焦点必须是 li，不是左边的 ta。
        s.click_pinyin_syllable(1, None);
        assert_eq!(s.sentence_focus_syllable(), Some(1));
        let li_alts: Vec<&str> = s.nova_focus_alts.iter().map(|a| a.text.as_str()).collect();
        assert!(
            li_alts.iter().any(|t| *t == "立"),
            "li 的备选应含「立」: {li_alts:?}"
        );
        // 前 4 个应是 li 的同音单字，不是前一个音节 ta 的字。
        assert!(
            li_alts[..4].iter().all(|t| matches!(*t, "力" | "理" | "李" | "立")),
            "点 li 的前 4 个应是 li 单字: {:?}",
            &li_alts[..4]
        );

        // 改 li → 立（pin 该段）。
        let block = s.build_view_model().candidate_blocks[0]
            .iter()
            .find(|b| b.focused)
            .cloned()
            .expect("应有焦点块");
        let choice = s.nova_focus_alts.iter()
            .find(|a| a.text == "立")
            .cloned()
            .expect("li 备选应含「立」");
        s.pick_nova_choice(0, block.start, block.end, choice.from.unwrap_or(1), "立");
        assert!(
            !s.pinned_segments.is_empty(),
            "改选 li 应锁定该段，实际 pins={:?}",
            s.pinned_segments
        );

        // 再点 ua：焦点必须是 ua，且仍能改 ua 的单字。
        s.click_pinyin_syllable(2, None);
        assert_eq!(s.sentence_focus_syllable(), Some(2));
        let ua_alts: Vec<&str> = s.nova_focus_alts.iter().map(|a| a.text.as_str()).collect();
        assert!(
            ua_alts.iter().any(|t| *t == "啥" || *t == "傻" || *t == "杀"),
            "改完 li 后点 ua 仍应有 ua 的同音单字: {ua_alts:?}"
        );
    }

    /// R3：光标停在块尾（星语 whole）时仍要有首音节单字可选，不能整列只剩整词。
    /// 历史 bug：光标移到词块尾部就只列同长整词，块首那个字再也改不到。
    #[test]
    fn regression_block_end_keeps_single_char_alternatives() {
        let mut s = new_test_session();
        s.set_shuangpin(ShuangpinScheme::Xiaohe);
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, "taliuanihao");
        // 光标停在 li 末尾（同时是 ua 起点）：焦点仍是覆盖 li 的块，且处于块尾。
        s.cursor_pos = 4;
        s.cursor_syllable_mode = true;
        s.recompute_candidates();
        let alts: Vec<&str> = s.nova_focus_alts.iter().map(|a| a.text.as_str()).collect();
        assert!(
            alts.iter().any(|t| *t == "他" || *t == "她" || *t == "它"),
            "块尾应保留块首音节单字（星语 more_chars(block.first)）: {alts:?}"
        );
    }

    /// R4a：方向键走出点选音节后，显式焦点覆盖值必须失效，回到星语「光标左侧字母」语义。
    /// 历史 bug（本轮引入显式焦点时的风险点）：点 ua 后按 → 若覆盖值一直卡住，
    /// 焦点不会跟着光标走到下一个音节，用户会觉得「光标动了但候选不变」。
    #[test]
    fn regression_explicit_focus_cleared_when_arrow_leaves_syllable() {
        let mut s = new_test_session();
        s.set_shuangpin(ShuangpinScheme::Xiaohe);
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, "taliuanihao");
        assert_eq!(&s.input_buffer[4..6], "ua"); // ua = 音节 2，区间 [4..6)

        s.click_pinyin_syllable(2, None); // 点 ua → 显式焦点=2，光标落在 ua 起点 4
        assert_eq!(s.sentence_focus_syllable(), Some(2));
        assert_eq!(s.cursor_pos, 4);

        s.process_key(VirtualKey::Right); // → pos=5，仍在 ua 内，覆盖值应保留
        assert_eq!(s.sentence_focus_syllable(), Some(2), "光标还在 ua 内时焦点不应跳走");

        s.process_key(VirtualKey::Right); // → pos=6，光标离开 ua 区间，覆盖值应失效
        assert_eq!(s.cursor_pos, 6);
        assert_eq!(s.explicit_focus_syllable, None, "走出点选音节后显式焦点应清空");
        // pos=6 时左侧字母 pos=5 仍属 ua，按星语义焦点仍是 ua(2)（不是失效就算下一音节）。
        assert_eq!(s.sentence_focus_syllable(), Some(2), "左侧字母仍属 ua，焦点保持 ua(2)");

        s.process_key(VirtualKey::Right); // → pos=7，左侧字母 pos=6 属于 ni
        assert_eq!(s.cursor_pos, 7);
        assert_eq!(s.sentence_focus_syllable(), Some(3), "焦点应随左侧字母进入 ni(3)");
    }

    /// R4b：回句尾 / 清空输入时必须清掉显式焦点。
    /// 历史 bug：点过音节后回句尾，残留的焦点会让总览块仍被误标 focused，
    /// 下一句输入也可能继承上一句的焦点音节。
    #[test]
    fn regression_explicit_focus_cleared_on_end_and_reset() {
        let mut s = new_test_session();
        s.set_shuangpin(ShuangpinScheme::Xiaohe);
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, "taliuanihao");
        s.click_pinyin_syllable(2, None);
        assert_eq!(s.sentence_focus_syllable(), Some(2));

        s.return_cursor_to_end(); // End / 鼠标点句尾
        assert_eq!(s.explicit_focus_syllable, None, "回句尾应清显式焦点");
        assert_eq!(s.sentence_focus_syllable(), None, "句尾无焦点（总览块模式）");
        let vm = s.build_view_model();
        assert!(
            vm.candidate_blocks[0].iter().all(|b| !b.focused),
            "句尾不应有 focused 块: {:?}",
            vm.candidate_blocks[0]
        );

        // 再点一个音节后清空输入，焦点同样不能残留到下一句。
        s.click_pinyin_syllable(1, None);
        assert_eq!(s.sentence_focus_syllable(), Some(1));
        s.reset_input_state();
        assert_eq!(s.explicit_focus_syllable, None, "清空输入应清显式焦点");
    }

    /// R4c：点选音节后直接改拼音（切分会变），显式焦点必须失效回到光标语义。
    /// 历史 bug：改拼音后音节下标已变，若还沿用旧的显式焦点会高亮错音节。
    #[test]
    fn regression_explicit_focus_invalid_after_pinyin_edit() {
        let mut s = new_test_session();
        s.set_shuangpin(ShuangpinScheme::Xiaohe);
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, "taliuanihao");
        s.click_pinyin_syllable(2, None); // 点 ua → 覆盖值=2
        assert_eq!(s.sentence_focus_syllable(), Some(2));

        // 模拟改拼音：置位编辑标记后，即使覆盖值还在也必须忽略它。
        s.last_op_was_pinyin_edit = true;
        // 光标在 ua 起点 4，左侧字母属于 li(1)，应回到光标语义而非仍是 ua(2)。
        assert_ne!(
            s.sentence_focus_syllable(),
            Some(2),
            "改拼音后不应再沿用旧的点选焦点"
        );
    }

    /// R5：方向键移动 / 翻页重建焦点备选时，词库补齐的备选必须沿用 Nova 已算出的
    /// 置信度，不能硬编码成 0。历史 bug：光标一移动、一翻页，整列概率就全变 0%。
    /// 走真实 Nova 路径（FixedNovaScorer + write_fixed_nova_model），先取一条带模型分
    /// 的备选，反复移动光标 + 翻页重建，断言同一写法的置信度不丢。
    #[test]
    #[ignore = "Nova 引擎数据未接入当前分支"]
    fn regression_focus_alts_refill_confidence_after_cursor_move_and_page() {
        use ime_ai::{NovaConfig, NovaEngine, NovaGenerator};
        use std::time::{Duration, Instant};

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent().unwrap().parent().unwrap().to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let pairs = [("na", '那'), ("shi", '是'), ("yong", '用'), ("qi", '起'), ("lai", '来')];
        let (model_path, charmap_path) = write_fixed_nova_model("alt-conf", &pairs);
        let cfg = NovaConfig {
            enabled: true,
            engine: NovaEngine::Gpt2Charmap,
            model_path: model_path.to_string_lossy().to_string(),
            charmap_path: charmap_path.to_string_lossy().to_string(),
            prompt_prefix: String::new(),
            ..NovaConfig::default()
        };
        let generator = NovaGenerator::new(cfg, &lexicon)
            .unwrap()
            .with_scorer(Arc::new(FixedNovaScorer));
        let _ = std::fs::remove_file(&model_path);
        let _ = std::fs::remove_file(&charmap_path);

        let mut s = KeySession::new(
            ImeCoreEngine::new(lexicon),
            DualModeAiOrchestrator::default(),
        );
        s.local_model_mode = LocalModelMode::NovaGpt2;
        s.candidate_mode = CandidateMode::Sentence;
        s.set_nova_generator(Some(generator));
        type_str(&mut s, "nashiyongqilai");
        let deadline = Instant::now() + Duration::from_secs(10);
        while s.nova_result_pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        s.refresh_candidates_after_ai();

        // 光标落在首音节，取一条带模型置信度的备选作为基准。
        s.cursor_pos = 1;
        s.cursor_syllable_mode = true;
        s.recompute_candidates();
        let seed = s.nova_focus_alts.iter()
            .find(|a| a.confidence > 0.0)
            .cloned()
            .unwrap_or_else(|| panic!("模型就绪后焦点备选应有非零置信度: {:?}", s.nova_focus_alts));

        // 光标在同一音节内左右移动 + 翻页：每次重建后，同一写法的置信度必须保留，
        // 不能像历史 bug 那样被词库补齐逻辑覆盖成 0%。
        for _ in 0..3 {
            s.process_key(VirtualKey::Left);
            s.recompute_candidates();
            s.process_key(VirtualKey::Right);
            s.recompute_candidates();
            s.process_key(VirtualKey::PageDown);
            let kept = s.nova_focus_alts.iter()
                .find(|a| a.text == seed.text)
                .map(|a| a.confidence)
                .unwrap_or(0.0);
            assert!(
                (kept - seed.confidence).abs() < 1e-6,
                "写法 {} 的置信度在移动/翻页后应保持 {}，实际 {}；全部备选={:?}",
                seed.text, seed.confidence, kept, s.nova_focus_alts
            );
        }
    }

    /// 双拼自造词写进去必须能召回：写入键是全拼（memory_code_for），召回键曾经是双拼原始码，
    /// 导致词库外的自造词写进去却永远召不回。这里用真实的 decoder 解码验证双拼自造词重新输入后冒出来。
    #[test]
    fn shuangpin_custom_word_is_recalled_after_commit() {
        let mut s = session_with(ShuangpinScheme::Xiaohe);
        // 前置：没有个人记忆时，词库本身不该给出「立沙新区」
        type_keys(&mut s, "liuaxbqu");
        let baseline = s.build_view_model();
        assert!(
            !baseline.visible_candidates.iter().any(|c| c.text == "立沙新区"),
            "前置条件：词库本身不该有「立沙新区」"
        );
        s.process_key(VirtualKey::Escape);

        // 教一个词库外的双拼自造词：键与写入侧一致（全拼 ' 连接、normalize）
        s.core.user_dict.record_commit("li'sha'xin'qu", "立沙新区", None);
        assert!(
            s.core.user_dict.top_user_records("lishaxinqu")
                .iter().any(|r| r.text == "立沙新区"),
            "写入键应为全拼 normalize 形式"
        );

        // 重新输入同样的双拼码：decoder 召回必须把双拼码解回全拼键才能查到
        type_keys(&mut s, "liuaxbqu");
        let vm = s.build_view_model();
        let texts: Vec<&str> = vm.visible_candidates.iter().map(|c| c.text.as_str()).collect();
        assert!(
            texts.iter().any(|t| *t == "立沙新区"),
            "双拼自造词应被召回，实际候选={texts:?}"
        );
    }

    /// 键盘「添加词条」入口写入的词条：全拼输入即可召回为首选（英文保留大小写），
    /// 双拼下输入同一词的全拼编码也能召回
    #[test]
    fn add_user_word_recalls_english_and_chinese() {
        // 全拼：手动加 github → GitHub
        let mut s = session_with(ShuangpinScheme::None);
        assert!(s.core.add_user_word("github", "GitHub"));
        type_keys(&mut s, "github");
        let vm = s.build_view_model();
        let texts: Vec<&str> = vm.visible_candidates.iter().map(|c| c.text.as_str()).collect();
        assert!(
            texts.first() == Some(&"GitHub"),
            "手动添加的英文词应排在候选首位，实际候选={texts:?}"
        );
        s.process_key(VirtualKey::Escape);

        // 双拼：编码填全拼，输入双拼按键也能召回
        let mut s = session_with(ShuangpinScheme::Xiaohe);
        assert!(s.core.add_user_word("lishaxinqu", "立沙新区"));
        type_keys(&mut s, "liuaxbqu");
        let vm = s.build_view_model();
        let texts: Vec<&str> = vm.visible_candidates.iter().map(|c| c.text.as_str()).collect();
        assert!(
            texts.iter().any(|t| *t == "立沙新区"),
            "手动添加的中文词在双拼下应被召回，实际候选={texts:?}"
        );
    }

    /// 手动添加的英文词要真正进入整句混输词图：候选栏首选保留大小写，
    /// 点词块展开的备选池也能召回，不像旧版只按整段输入查记忆而漏掉。
    #[test]
    fn manual_english_words_participate_in_sentence_and_alt_pool() {
        let mut s = session_with(ShuangpinScheme::None);
        s.candidate_mode = CandidateMode::Sentence;
        assert!(s.core.add_user_word("keepass", "KeePass"));
        assert!(s.core.add_user_word("pc", "PC"));
        assert!(s.core.add_user_word("webdav", "WebDAV"));

        // 整句混输：小写前缀照常中文，手动词尾保留原始大小写
        type_keys(&mut s, "woyongkeepass");
        let top = s
            .current_candidates
            .first()
            .map(|c| c.text.clone())
            .unwrap_or_default();
        assert!(
            top.contains("KeePass") && !top.contains("keepass"),
            "首选应保留手动词条大小写，实际首选={top:?}，候选={:?}",
            s.current_candidates.iter().map(|c| &c.text).collect::<Vec<_>>()
        );
        assert!(top.starts_with("我用"), "小写前缀仍应解码成中文: {top:?}");

        // 备选池：英文词块所在音节区间的备选要含手动英文词（不被 ASCII 过滤丢掉）
        let syl_idx = s
            .last_syllable_spans
            .iter()
            .position(|sp| sp.text.eq_ignore_ascii_case("keepass"))
            .expect("整句应有 keepass 英文音节");
        let pool = s.nova_block_alt_pool(syl_idx, syl_idx + 1);
        assert!(
            pool.iter().any(|a| a.text == "KeePass"),
            "英文词块备选池应召回手动词条 KeePass，实际备选={:?}",
            pool.iter().map(|a| a.text.as_str()).collect::<Vec<_>>()
        );

        // 另两个手动词同样能在整句混输中出候选
        s.process_key(VirtualKey::Escape);
        type_keys(&mut s, "woyongpc");
        assert!(
            s.current_candidates
                .iter()
                .any(|c| c.text.contains("PC") && c.text.starts_with("我用")),
            "woyongpc 首选应含 PC，实际={:?}",
            s.current_candidates.iter().map(|c| &c.text).collect::<Vec<_>>()
        );
        s.process_key(VirtualKey::Escape);
        type_keys(&mut s, "shiyongwebdav");
        assert!(
            s.current_candidates
                .iter()
                .any(|c| c.text.contains("WebDAV") && c.text.starts_with("使用")),
            "shiyongwebdav 首选应含 WebDAV，实际={:?}",
            s.current_candidates.iter().map(|c| &c.text).collect::<Vec<_>>()
        );

        // 同一编码下手动添加多个大小写变体：整句候选与备选池都要召回另一条，不能只留一条
        assert!(s.core.add_user_word("webdav", "WEBDAV"));
        s.process_key(VirtualKey::Escape);
        type_keys(&mut s, "shiyongwebdav");
        // 候选栏（整句首选）：同编码大小写变体里按代价取最优展示（此时最新添加的 WEBDAV 领先）
        let top = s
            .current_candidates
            .first()
            .map(|c| c.text.clone())
            .unwrap_or_default();
        assert!(
            top.starts_with("使用") && top.contains("WEBDAV"),
            "同编码两个手动词条时整句首选应召回手动词条，实际={top:?}"
        );
        let texts: Vec<&str> = s
            .current_candidates
            .iter()
            .map(|c| c.text.as_str())
            .collect();
        assert!(
            texts.iter().any(|t| t.contains("WEBDAV")),
            "整句候选栏应包含手动词条 WEBDAV: {texts:?}"
        );
        let syl_idx = s
            .last_syllable_spans
            .iter()
            .position(|sp| sp.text.eq_ignore_ascii_case("webdav"))
            .expect("整句应有 webdav 英文音节");
        let pool = s.nova_block_alt_pool(syl_idx, syl_idx + 1);
        assert!(
            pool.iter().any(|a| a.text == "WebDAV") && pool.iter().any(|a| a.text == "WEBDAV"),
            "备选池应同时召回同编码的大小写变体: {:?}",
            pool.iter().map(|a| a.text.as_str()).collect::<Vec<_>>()
        );

        // 只打英文编码本身时，候选栏首选也应是手动英文词（大小写按用户填写）
        s.process_key(VirtualKey::Escape);
        type_keys(&mut s, "webdav");
        let top = s
            .current_candidates
            .first()
            .map(|c| c.text.clone())
            .unwrap_or_default();
        assert!(
            top == "WEBDAV" || top == "WebDAV",
            "webdav 候选栏首选应命手动英文词，实际={top:?}"
        );

        // 中英混输中途的大写（小写前缀 + 大写英文词）不受影响
        s.process_key(VirtualKey::Escape);
        type_keys(&mut s, "wozaiyongRust");
        assert!(
            s.current_candidates
                .first()
                .is_some_and(|c| c.text.contains("Rust") && c.text.starts_with("我在用")),
            "wozaiyongRust 混输应正常，实际={:?}",
            s.current_candidates.iter().map(|c| &c.text).collect::<Vec<_>>()
        );
    }

    /// 大写字母参与的区间不再生成中文拼音候选：`A` 只出英文，
    /// `KeePass` 里的 `ee`/`ass` 也不被拆成拼音单字；小写输入照常出中文。
    #[test]
    fn uppercase_input_does_not_produce_chinese_candidates() {
        let mut s = session_with(ShuangpinScheme::None);
        type_keys(&mut s, "A");
        let texts: Vec<String> = s
            .build_view_model()
            .visible_candidates
            .iter()
            .map(|c| c.text.clone())
            .collect();
        assert_eq!(texts.first().map(String::as_str), Some("A"), "{texts:?}");
        assert!(
            texts.iter().all(|t| t.is_ascii()),
            "大写输入只应出英文候选: {texts:?}"
        );

        s.process_key(VirtualKey::Escape);
        type_keys(&mut s, "KeePass");
        let texts: Vec<String> = s
            .build_view_model()
            .visible_candidates
            .iter()
            .map(|c| c.text.clone())
            .collect();
        assert!(!texts.is_empty());
        assert!(
            texts.iter().all(|t| t.is_ascii()),
            "KeePass 大写输入不应拆出中文候选: {texts:?}"
        );

        s.process_key(VirtualKey::Escape);
        type_keys(&mut s, "a");
        let texts: Vec<String> = s
            .build_view_model()
            .visible_candidates
            .iter()
            .map(|c| c.text.clone())
            .collect();
        assert!(
            texts.iter().any(|t| !t.is_ascii()),
            "小写 a 仍应有中文候选，确认未误伤: {texts:?}"
        );
    }

    /// 小鹤双拼下英文用户词参与中英混输：英文词边界不因双拼 2 键滑动音节被误判为切音节，
    /// 大写英文词（Shift 上档）只遮住英文词本身，后面的拼音照常出中文。
    #[test]
    fn manual_english_words_mixed_with_xiaohe_and_uppercase() {
        let mut s = session_with(ShuangpinScheme::Xiaohe);
        s.candidate_mode = CandidateMode::Sentence;
        assert!(s.core.add_user_word("keepassxc", "KeePassXC"));
        assert!(s.core.add_user_word("keepass", "KeePass"));
        assert!(s.core.add_user_word("github", "GitHub"));

        let cases = [
            ("keepassxcdeuujuku", "KeePassXC", "的数据库"),
            ("keepassderrjm", "KeePass", "的软件"),
            ("Githubderrjm", "GitHub", "的软件"),
        ];
        for (code, english, chinese) in cases {
            s.process_key(VirtualKey::Escape);
            type_keys(&mut s, code);
            let vm = s.build_view_model();
            let top = vm
                .visible_candidates
                .first()
                .map(|c| c.text.clone())
                .unwrap_or_default();
            assert!(
                top.contains(english) && top.ends_with(chinese),
                "{code} 首选应含 {english} + {chinese}，实际={top:?}，候选={:?}",
                vm.visible_candidates.iter().map(|c| &c.text).collect::<Vec<_>>()
            );
            let block_texts: Vec<&str> = vm
                .candidate_blocks
                .first()
                .map(|blocks| blocks.iter().map(|b| b.text.as_str()).collect())
                .unwrap_or_default();
            let block_joined: String = block_texts.concat();
            assert!(
                block_texts.first() == Some(&english)
                    && block_joined == format!("{english}{chinese}"),
                "{code} 词块应为 {english} + {chinese}，实际={block_texts:?}"
            );
        }

        // 不添加手动词时，内置英文词 github 同样只遮住英文词本身，后面照常出中文
        let mut plain = session_with(ShuangpinScheme::Xiaohe);
        plain.candidate_mode = CandidateMode::Sentence;
        type_keys(&mut plain, "Githubderrjm");
        let plain_top = plain
            .current_candidates
            .first()
            .map(|c| c.text.clone())
            .unwrap_or_default();
        assert!(
            plain_top.to_ascii_lowercase().contains("github") && plain_top.ends_with("的软件"),
            "内置 github 大写混输应出 github + 的软件，实际={plain_top:?}"
        );

        // 全拼同样：大写英文词后接中文拼音不被整段吞成裸英文
        let mut full = session_with(ShuangpinScheme::None);
        full.candidate_mode = CandidateMode::Sentence;
        assert!(full.core.add_user_word("github", "GitHub"));
        type_keys(&mut full, "Githubderuanjian");
        let top = full
            .current_candidates
            .first()
            .map(|c| c.text.clone())
            .unwrap_or_default();
        assert!(
            top.contains("GitHub") && top.ends_with("的软件"),
            "全拼 Githubderuanjian 应出 GitHub + 的软件，实际={top:?}"
        );
    }




    /// 回归：拼音切分 span 必须回填 pinyin，否则 nova_spans 判定恒失败，
    /// 多字整句输入时 GPT 模型整句永远不提交（单字恰好走别的路径才生效）。
    /// 全拼与双拼都必须让模型整句成为首位、带 Nova tag 与对齐词块。
    #[test]
    fn nova_multi_syllable_generator_is_submitted_with_full_pinyin_spans() {
        use ime_ai::{NovaConfig, NovaEngine, NovaGenerator};
        use std::time::{Duration, Instant};

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent().unwrap().parent().unwrap().to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let pairs = [("na", '那'), ("shi", '是'), ("yong", '用'), ("qi", '起'), ("lai", '来')];
        let (model_path, charmap_path) = write_fixed_nova_model("fullpinyin", &pairs);
        let cfg = NovaConfig {
            enabled: true,
            engine: NovaEngine::Gpt2Charmap,
            model_path: model_path.to_string_lossy().to_string(),
            charmap_path: charmap_path.to_string_lossy().to_string(),
            prompt_prefix: String::new(),
            ..NovaConfig::default()
        };

        for scheme in [ShuangpinScheme::None, ShuangpinScheme::Xiaohe] {
            let generator = NovaGenerator::new(cfg.clone(), &lexicon)
                .unwrap()
                .with_scorer(Arc::new(FixedNovaScorer));
            let mut session = strict_session(&lexicon, scheme);
            session.set_nova_generator(Some(generator));
            let input = match scheme {
                ShuangpinScheme::None => "nashiyongqilai".to_string(),
                _ => keys_for(scheme, &["na", "shi", "yong", "qi", "lai"]).unwrap(),
            };
            type_str(&mut session, &input);
            let deadline = Instant::now() + Duration::from_secs(10);
            while session.nova_result_pending() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
            session.refresh_candidates_after_ai();
            let vm = session.build_view_model();
            let top = vm.visible_candidates.first().expect("应有候选");
            assert_eq!(top.text, "那是用起来", "{scheme:?} 模型整句应为首选");
            assert!(top.tag.contains("Nova"), "{scheme:?} 首选必须来自 Nova 模型而非词库: {}", top.tag);
            let blocks: Vec<&str> = vm.candidate_blocks.first().map(|b| {
                b.iter().map(|x| x.text.as_str()).collect()
            }).unwrap_or_default();
            assert_eq!(blocks.concat(), "那是用起来", "{scheme:?} 词块应拼出模型整句");
        }

        let _ = std::fs::remove_file(&model_path);
        let _ = std::fs::remove_file(&charmap_path);
    }

    /// 用固定词表 + `FixedNovaScorer` 起一个整句模式会话（不依赖真实 GGUF），
    /// 输入后等 Nova 结果返回并刷新候选。
    fn fixed_nova_session(
        lexicon: &CompiledLexicon,
        tag: &str,
        pairs: &[(&str, char)],
        scheme: ShuangpinScheme,
        input: &str,
    ) -> KeySession {
        use ime_ai::{NovaConfig, NovaEngine, NovaGenerator};
        use std::time::{Duration, Instant};

        let (model_path, charmap_path) = write_fixed_nova_model(tag, pairs);
        let cfg = NovaConfig {
            enabled: true,
            engine: NovaEngine::Gpt2Charmap,
            model_path: model_path.to_string_lossy().to_string(),
            charmap_path: charmap_path.to_string_lossy().to_string(),
            prompt_prefix: String::new(),
            ..NovaConfig::default()
        };
        let generator = NovaGenerator::new(cfg, lexicon)
            .unwrap()
            .with_scorer(Arc::new(FixedNovaScorer));
        let _ = std::fs::remove_file(&model_path);
        let _ = std::fs::remove_file(&charmap_path);

        let mut session = strict_session(lexicon, scheme);
        session.candidate_mode = CandidateMode::Sentence;
        session.set_nova_generator(Some(generator));
        type_str(&mut session, input);
        let deadline = Instant::now() + Duration::from_secs(10);
        while session.nova_result_pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!session.nova_result_pending(), "Nova 后台计算超时");
        let _ = session.refresh_candidates_after_ai();
        session
    }

    /// 回归：模型把长尾整词「忒宽了」抬到高频组合「退款 + 了」前面。
    /// 词库 cost 受多音节长度折扣影响，长尾整词的原始词频远低于「退款」，
    /// 模型只看 token 概率时会在 3 音节无上文的短句里推翻明显更常用的写法。
    #[test]
    fn regression_nova_keeps_common_word_phrase_over_low_freq_whole_word() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent().unwrap().parent().unwrap().to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).unwrap();
        let pairs = [("tui", '忒'), ("kuan", '宽'), ("le", '了')];
        let input = keys_for(ShuangpinScheme::Xiaohe, &["tui", "kuan", "le"]).unwrap();
        let session = fixed_nova_session(
            &lexicon, "tuikuanle", &pairs, ShuangpinScheme::Xiaohe, &input,
        );
        let vm = session.build_view_model();
        let top = vm.visible_candidates.first().expect("应有候选");
        assert_eq!(top.text, "退款了", "常用词组合不应被长尾整词顶掉: {:?}", top.text);
        let blocks: Vec<String> = vm.candidate_blocks.first().map(|bs| {
            bs.iter().map(|b| b.text.clone()).collect()
        }).unwrap_or_default();
        assert_eq!(blocks, vec!["退款", "了"], "首选应按词切块而不是整词/单字: {blocks:?}");
    }

    /// 回归：全拼单音节 span 曾漏填 `pinyin`（`split_edge_into_syllables` 提前 return），
    /// 导致 `recompute_candidates` 的 `nova_spans` 判定跳过 Nova：
    /// 全拼单字首选「是」拿不到模型置信度与备选（双拼 `ui` 因解码路径不同才有）。
    #[test]
    fn single_syllable_span_fills_pinyin_for_nova_spans() {
        let lexicon = test_lexicon();

        let mut full = strict_session(lexicon, ShuangpinScheme::None);
        type_str(&mut full, "shi");
        assert_eq!(full.last_syllable_spans.len(), 1, "全拼 shi 应切出 1 个音节");
        assert_eq!(
            full.last_syllable_spans[0].pinyin, "shi",
            "全拼单音节 span 必须回填 pinyin，否则 Nova 备选不生效"
        );

        let mut sp = strict_session(lexicon, ShuangpinScheme::Xiaohe);
        type_str(&mut sp, "ui");
        assert_eq!(sp.last_syllable_spans.len(), 1, "小鹤 ui 应解码为 1 个音节");
        assert_eq!(sp.last_syllable_spans[0].pinyin, "shi");
    }

    /// 回归「短词没有备选 / 首选被模型改掉」：
    /// 2 音节无上文时模型不 repick，同文本的词库候选必须原样留在原位（tag 仍是词库），
    /// 同时挂上模型的词块置信度与备选列（如「测试」→ 侧视/侧室/策士）。
    #[test]
    fn nova_short_word_keeps_lexicon_top_and_attaches_model_alts() {
        let lexicon = test_lexicon();
        // 模型首选「测试」（与词库同文本），词库候选保留原位后仍应拿到模型词块与备选。
        let pairs = [
            ("ce", '测'),
            ("shi", '试'),
            ("ce", '侧'),
            ("shi", '视'),
        ];
        let session = fixed_nova_session(
            lexicon,
            "shortword",
            &pairs,
            ShuangpinScheme::None,
            "ceshi",
        );
        let vm = session.build_view_model();
        let top = vm.visible_candidates.first().expect("应有候选");
        assert_eq!(top.text, "测试", "短词无上文首选应保持词库『测试』");
        assert!(
            !top.tag.contains("Nova"),
            "短词无上文时首选必须是词库候选本体，不能被高成本 Nova 版本替换: {}",
            top.tag
        );
        let blocks = vm.candidate_blocks.first().cloned().unwrap_or_default();
        assert_eq!(
            blocks.iter().map(|b| b.text.as_str()).collect::<String>(),
            "测试",
            "首选词块应拼出『测试』: {blocks:?}"
        );
        let block = blocks.first().expect("应有词块");
        assert!(
            block.confidence > 0.5,
            "词块应带模型置信度（不是空壳词块）: {block:?}"
        );
        assert!(
            !block.alternatives.is_empty(),
            "词块必须挂上备选列（模型备选或词库同音词）: {block:?}"
        );
    }

    /// 回归「ui 先显示是马上被改 / 首页备选没有时 / 备选翻页坏掉」：
    /// 单字无上文时首选保持词库「是」，词块带模型备选「时」；
    /// 句尾总览备选池补满同音字可翻多页，PageDown 翻备选页而非经典候选页；
    /// 输入与焦点不变的重算不把用户正在看的页冲回第 1 页；备选页只挂在归属候选上。
    #[test]
    fn nova_single_char_overview_alt_pool_pages_and_survives_recompute() {
        let lexicon = test_lexicon();
        let pairs = [("shi", '是'), ("shi", '时'), ("shi", '事')];
        let mut session = fixed_nova_session(
            lexicon,
            "singlechar",
            &pairs,
            ShuangpinScheme::None,
            "shi",
        );
        let vm = session.build_view_model();
        assert_eq!(
            vm.visible_candidates.first().map(|c| c.text.as_str()),
            Some("是"),
            "单字无上文首选必须稳定在词库『是』: {:?}",
            vm.visible_candidates.iter().take(5).map(|c| c.text.as_str()).collect::<Vec<_>>()
        );
        assert!(
            vm.nova_alt_pages >= 2,
            "单字总览备选池应用同音字补到可翻页，实际 {} 页",
            vm.nova_alt_pages
        );
        let page0: Vec<String> = vm.candidate_blocks[0][0]
            .alternatives
            .iter()
            .map(|a| a.text.clone())
            .collect();
        assert!(
            page0.iter().any(|t| t == "时"),
            "首页备选必须含模型备选『时』（用户要按 1 就能上『时』）: {page0:?}"
        );
        // 单块短词额外给出未按页切片的完整内联池（iOS 内联常显单字默认要 7 个备选 > 每页 6 个）
        assert!(
            vm.nova_inline_alts.len() >= 7,
            "单块短词应给出完整内联备选池（至少 7 个备选）: {:?}",
            vm.nova_inline_alts
        );
        let inline_head: Vec<String> = vm
            .nova_inline_alts
            .iter()
            .take(page0.len())
            .map(|a| a.text.clone())
            .collect();
        assert_eq!(inline_head, page0, "内联池前缀应与首页备选一致");
        let pages = vm.nova_alt_pages;

        // PageDown 翻到第 2 页备选
        session.process_key(VirtualKey::PageDown);
        let vm1 = session.refresh_candidates();
        assert_eq!(vm1.nova_alt_page, 1, "PageDown 应翻到备选第 2 页");
        let page1: Vec<String> = vm1.candidate_blocks[0][0]
            .alternatives
            .iter()
            .map(|a| a.text.clone())
            .collect();
        assert!(!page1.is_empty(), "第 2 页备选不应为空");
        assert_ne!(page1, page0, "第 2 页备选应是另一列词");
        assert!(page1.len() <= 6, "每页备选不超过 6 个: {page1:?}");

        // 非归属候选（『时』）不能套用首选『是』的备选页
        if let Some(i) = vm1.visible_candidates.iter().position(|c| c.text == "时") {
            if let Some(other) = vm1.candidate_blocks.get(i).and_then(|bs| bs.first()) {
                let other_alts: Vec<String> =
                    other.alternatives.iter().map(|a| a.text.clone()).collect();
                assert_ne!(
                    other_alts, page1,
                    "备选池只属于首选『是』，不能串到同页的『时』上"
                );
            }
        }

        // 输入与焦点都不变的重算（模拟 AI 结果到达）保留用户正在看的页码
        let vm1b = session.refresh_candidates();
        assert_eq!(
            vm1b.nova_alt_page, 1,
            "输入与焦点未变时重算不应把备选页冲回第 1 页"
        );

        // 翻到末页后继续 PageDown 不越界
        for _ in 0..pages + 2 {
            session.process_key(VirtualKey::PageDown);
        }
        let vm_last = session.refresh_candidates();
        assert_eq!(
            vm_last.nova_alt_page,
            pages - 1,
            "末页再按 PageDown 不应越界"
        );
        session.process_key(VirtualKey::PageUp);
        let vm_prev = session.refresh_candidates();
        assert_eq!(vm_prev.nova_alt_page, pages - 2, "PageUp 应回退一页");

        // 焦点变化（←）后回到第 1 页
        session.process_key(VirtualKey::Left);
        let vm_focus = session.refresh_candidates();
        assert_eq!(vm_focus.nova_alt_page, 0, "焦点变化后备选页码应回到第 1 页");
    }

    /// 中英混输分段映射：中文 span 走拼音步、英文 span 逐字符展开为字面步并保留大小写；
    /// 三者等长且与输出字符一一对应；纯中文时 aligned_spans 与原 spans 完全一致。
    #[test]
    fn mixed_nova_input_splits_pinyin_and_literal_chars() {
        let spans = vec![
            SegmentSpan::with_pinyin(0, 2, "我", "wo", "wo"),
            SegmentSpan::with_pinyin(2, 4, "在", "zl", "zai"),
            SegmentSpan::with_pinyin(4, 8, "Rust", "rust", "rust"),
            SegmentSpan::with_pinyin(8, 10, "写", "xw", "xie"),
        ];
        let (steps, mask, aligned, has_pinyin) = mixed_nova_input(&spans).unwrap();
        assert!(has_pinyin);
        assert_eq!(steps, vec!["wo", "zai", "R", "u", "s", "t", "xie"]);
        assert_eq!(mask, vec![false, false, true, true, true, true, false]);
        assert_eq!(aligned.len(), steps.len());
        assert_eq!(aligned.len(), mask.len());
        // 字面步保留规范大小写，中文步保留全拼；输入区间沿用规则 span
        assert_eq!(aligned[2].text, "R");
        assert_eq!(aligned[2].start, 4);
        assert_eq!(aligned[2].end, 8);
        assert_eq!(aligned[6].text, "写");
        assert_eq!(aligned[6].pinyin, "xie");

        // 纯中文：aligned 与原 spans 逐字段一致，mask 全 false
        let cn = vec![
            SegmentSpan::with_pinyin(0, 2, "你", "ni", "ni"),
            SegmentSpan::with_pinyin(2, 5, "好", "hk", "hao"),
        ];
        let (s2, m2, a2, hp2) = mixed_nova_input(&cn).unwrap();
        assert!(hp2);
        assert_eq!(s2, vec!["ni", "hao"]);
        assert_eq!(m2, vec![false, false]);
        assert_eq!(a2, cn);

        // 纯英文：has_pinyin=false，调用方据此跳过 Nova
        let en = vec![SegmentSpan::with_pinyin(0, 3, "CPU", "cpu", "cpu")];
        let (s3, m3, a3, hp3) = mixed_nova_input(&en).unwrap();
        assert!(!hp3);
        assert_eq!(s3, vec!["C", "P", "U"]);
        assert_eq!(m3, vec![true, true, true]);
        assert_eq!(a3.len(), 3);
    }

    /// 用户词（如专名「星语」）在规则阶段能成整块，Nova 回来后却只按编译词库切成单字/二字词；
    /// merge_user_word_blocks 应按用户词把相邻块合并回整块，不改文本、不改其它未命中用户词的块。
    #[test]
    fn merge_user_word_blocks_keeps_user_word_as_one_block() {
        use ime_ai::NovaAlternative;
        let mut user_dict = ime_core::user_dict::UserDict::new();
        // 用户学习/添加过「星语」(xing yu)
        user_dict.record_commit("xing'yu", "星语", None);
        user_dict.rebuild_derived_indexes();

        let mk_block = |text: &str, start: usize, end: usize, conf: f64| NovaBlock {
            text: text.to_string(),
            start,
            end,
            confidence: conf,
            alternatives: vec![NovaAlternative { text: format!("{text}备"), confidence: 0.1 }],
            pinned: false,
            focused: false,
            corrected: false,
            uncertain: false,
        };
        // Nova 把「星语输入法」切成「星 / 语 / 输入法」
        let blocks = vec![
            mk_block("星", 0, 1, 0.89),
            mk_block("语", 1, 2, 0.67),
            mk_block("输入法", 2, 5, 1.0),
        ];
        let spans = vec![
            SegmentSpan::plain(0, 2, "星", "xing"),
            SegmentSpan::plain(2, 4, "语", "yu"),
            SegmentSpan::plain(4, 10, "输", "shu"),
            SegmentSpan::plain(10, 13, "入", "ru"),
            SegmentSpan::plain(13, 16, "法", "fa"),
        ];
        let merged = merge_user_word_blocks(&blocks, &user_dict, &spans);
        let texts: Vec<&str> = merged.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, vec!["星语", "输入法"], "用户词「星语」应合并成整块: {texts:?}");
        assert_eq!(merged[0].start, 0);
        assert_eq!(merged[0].end, 2);
        assert_eq!(merged[0].confidence, 0.67, "合并块置信度取块内最小值");
        assert_eq!(merged[0].alternatives.len(), 2, "合并块备选应去重合并");

        // 无用户词时不改变任何切分
        let empty_dict = ime_core::user_dict::UserDict::new();
        let unchanged = merge_user_word_blocks(&blocks, &empty_dict, &spans);
        assert_eq!(unchanged.len(), 3);

        // 命中用户词的块要清掉模型按编译词库词频打的 corrected（否则用户词永远显示紫块）
        let corrected_blocks: Vec<NovaBlock> = blocks
            .iter()
            .map(|b| NovaBlock { corrected: true, ..b.clone() })
            .collect();
        let merged = merge_user_word_blocks(&corrected_blocks, &user_dict, &spans);
        assert!(!merged[0].corrected, "用户词块不应保留 corrected: {:?}", merged[0]);

        // 锁定（pinned）的块必须独立成块，不能和相邻块合并成整块
        let mut pinned_blocks = blocks.clone();
        pinned_blocks[0].pinned = true;
        let merged = merge_user_word_blocks(&pinned_blocks, &user_dict, &spans);
        let texts: Vec<&str> = merged.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, vec!["星", "语", "输入法"], "锁定块不应被用户词吞并: {texts:?}");
        assert!(merged[0].pinned);

        // 5 字用户词（星语输入法）不应把整句吞成一整块，仍按更短的「星语」+「输入法」切
        user_dict.record_commit("xing'yu'shu'ru'fa", "星语输入法", None);
        user_dict.rebuild_derived_indexes();
        let merged = merge_user_word_blocks(&blocks, &user_dict, &spans);
        let texts: Vec<&str> = merged.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, vec!["星语", "输入法"], "长用户词不应吞成一整块: {texts:?}");
    }

    /// 星语选词后刷新：光标移到 xl 选单字「像」，xl 应收缩成独立单字块，
    /// 后续 xk yu 用规则引擎冻结 pin 后的重解结果刷新（如「星语」），
    /// 不再沿用 Nova 对整句的旧生成「相性 / 与」。
    #[test]
    fn apply_pins_shrinks_picked_syllable_to_single_char_block_and_refreshes_tail() {
        use ime_ai::{NovaAlternative, NovaCandidate};
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = ime_lexicon::CompiledLexicon::load_or_build_default(&root).unwrap();
        let mut user_dict = ime_core::user_dict::UserDict::new();
        user_dict.record_commit("xing'yu", "星语", None);
        user_dict.rebuild_derived_indexes();

        let mk_block = |text: &str, start: usize, end: usize, conf: f64| NovaBlock {
            text: text.to_string(),
            start,
            end,
            confidence: conf,
            alternatives: vec![NovaAlternative {
                text: format!("{text}备"),
                confidence: 0.1,
            }],
            pinned: false,
            focused: false,
            corrected: false,
            uncertain: false,
        };
        let generated = NovaCandidate {
            text: "相性与".to_string(),
            score: -1.0,
            full_score: -3.0,
            syllables: vec!["xiang".into(), "xing".into(), "yu".into()],
            blocks: vec![mk_block("相性", 0, 2, 0.21), mk_block("与", 2, 3, 0.34)],
        };
        let spans = vec![
            SegmentSpan::with_pinyin(0, 2, "相", "xl", "xiang"),
            SegmentSpan::with_pinyin(2, 4, "性", "xk", "xing"),
            SegmentSpan::with_pinyin(4, 6, "与", "yu", "yu"),
        ];
        let mut pinned = std::collections::HashMap::new();
        pinned.insert(0usize, (2usize, "像".to_string()));

        let out = apply_pins_to_nova_candidate(
            &generated,
            &spans,
            &pinned,
            Some("像星语"),
            &lexicon,
            &user_dict,
        );
        assert_eq!(out.text, "像星语");
        assert_eq!(out.blocks.first().unwrap().text, "像", "选中的 xl 应收缩为单字块");
        assert!(out.blocks.first().unwrap().pinned, "选中的块应标 pinned");

        let merged = merge_user_word_blocks(&out.blocks, &user_dict, &spans);
        let texts: Vec<&str> = merged.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, vec!["像", "星语"], "后续 xk yu 应刷新成「星语」: {texts:?}");
    }

    /// 中英混输：词块 `start/end` 必须换算成音节坐标（英文词占一个音节，而不是多个字符），
    /// 否则 Tab / Shift+Tab / 方向键按音节下标匹配块时整体错位，切到 `google` 却显示别的音节候选。
    #[test]
    fn mixed_input_tab_focus_uses_syllable_coordinates() {
        let mut s = new_test_session();
        s.set_shuangpin(ShuangpinScheme::Ziranma);
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, &["ui", "ys", "google", "uu", "ru", "fa"].concat());
        let cand = s.current_candidates.first().cloned().unwrap();
        assert_eq!(cand.text, "使用 Google 输入法");
        assert_eq!(cand.syllable_spans.len(), 6, "英文词 Google 只算一个音节");

        // 1) 词库兜底分词（无 Nova 时）：字符坐标 使用 0..2 / Google 2..8 / 输入法 8..11
        //    必须换算成音节坐标 使用 0..2 / Google 2..3 / 输入法 3..6。
        let vm = s.build_view_model();
        let spans = vm.syllable_spans.clone();
        let ranges: Vec<(&str, usize, usize)> = vm.candidate_blocks[0]
            .iter()
            .map(|b| (b.text.as_str(), b.start, b.end))
            .collect();
        assert_eq!(
            ranges,
            vec![("使用", 0, 2), ("Google", 2, 3), ("输入法", 3, 6)],
            "混输词块应换算成音节坐标"
        );

        // 2) Nova 返回的词块同样是字符坐标（无空格文本 11 字符），换算结果必须一致。
        let mk = |text: &str, start: usize, end: usize| CandidateBlockView {
            text: text.to_string(),
            start,
            end,
            confidence: 1.0,
            alternatives: Vec::new(),
            pinned: false,
            focused: false,
            corrected: false,
            uncertain: false,
        };
        let mut nova_blocks = vec![
            mk("使用", 0, 2),
            mk("Google", 2, 8),
            mk("输入法", 8, 11),
        ];
        remap_blocks_to_syllable_spans(&mut nova_blocks, &cand.syllable_spans);
        let nova_ranges: Vec<(&str, usize, usize)> = nova_blocks
            .iter()
            .map(|b| (b.text.as_str(), b.start, b.end))
            .collect();
        assert_eq!(nova_ranges, ranges, "Nova 字符坐标词块换算结果应与兜底一致");

        // 3) Tab 依次聚焦三个词块，光标落在该块最后一个音节末尾。
        for (i, (expected, last_syl)) in
            [("使用", 1usize), ("Google", 2), ("输入法", 5)].iter().enumerate()
        {
            s.process_key(VirtualKey::Tab);
            let vm = s.build_view_model();
            let focused: Vec<_> = vm.candidate_blocks[0]
                .iter()
                .filter(|b| b.focused)
                .collect();
            assert_eq!(focused.len(), 1, "Tab 第 {} 下应只高亮一个词块", i + 1);
            assert_eq!(focused[0].text, *expected, "Tab 第 {} 下焦点块", i + 1);
            assert_eq!(
                (focused[0].start, focused[0].end),
                (ranges[i].1, ranges[i].2),
                "Tab 第 {} 下焦点块音节区间",
                i + 1
            );
            assert_eq!(
                s.cursor_pos, spans[*last_syl].end,
                "Tab 第 {} 下光标应停在「{}」编码末尾",
                i + 1,
                expected
            );
        }

        // 4) Shift+Tab 按单字粒度逐音节前进：每个音节高亮的词块必须真的覆盖该音节
        //    （Google 占一个音节，不能因为字符长度 6 就把后面几个音节算进 Google 块）。
        let mut s2 = new_test_session();
        s2.set_shuangpin(ShuangpinScheme::Ziranma);
        s2.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s2, &["ui", "ys", "google", "uu", "ru", "fa"].concat());
        let spans2 = s2.build_view_model().syllable_spans.clone();
        let expected_blocks = ["使用", "使用", "Google", "输入法", "输入法", "输入法"];
        for (idx, expected) in expected_blocks.iter().enumerate() {
            s2.process_key(VirtualKey::ShiftTab);
            let vm = s2.build_view_model();
            let focused: Vec<_> = vm.candidate_blocks[0]
                .iter()
                .filter(|b| b.focused)
                .collect();
            assert_eq!(focused.len(), 1, "Shift+Tab 第 {} 下应只高亮一个词块", idx + 1);
            assert_eq!(
                focused[0].text, *expected,
                "Shift+Tab 第 {} 下焦点块（音节 {}）",
                idx + 1,
                idx
            );
            assert!(
                focused[0].start <= idx && idx < focused[0].end,
                "Shift+Tab 第 {} 下焦点块应覆盖音节 {}: {:?}",
                idx + 1,
                idx,
                focused[0]
            );
            assert_eq!(
                s2.cursor_pos, spans2[idx].end,
                "Shift+Tab 第 {} 下光标应停在音节 {} 编码末尾",
                idx + 1,
                idx
            );
        }

        // 5) 方向键（←）逐字母左移焦点：焦点块始终是当前光标左侧音节所在的词块。
        let mut s3 = new_test_session();
        s3.set_shuangpin(ShuangpinScheme::Ziranma);
        s3.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s3, &["ui", "ys", "google", "uu", "ru", "fa"].concat());
        let spans3 = s3.build_view_model().syllable_spans.clone();
        let total_len = s3.input_buffer.len();
        let mut seen_syls = std::collections::HashSet::new();
        for _ in 0..total_len {
            s3.process_key(VirtualKey::Left);
            let vm = s3.build_view_model();
            let Some(active) = s3.sentence_focus_syllable() else {
                continue;
            };
            seen_syls.insert(active);
            let focused = vm.candidate_blocks[0]
                .iter()
                .find(|b| b.focused)
                .unwrap_or_else(|| panic!("← 后应有焦点块（音节 {active}）"));
            assert!(
                focused.start <= active && active < focused.end,
                "← 焦点块应覆盖当前音节 {active}: {:?}",
                focused
            );
            let expected = match active {
                0 | 1 => "使用",
                2 => "Google",
                _ => "输入法",
            };
            assert_eq!(focused.text, expected, "音节 {active} 的焦点块");
        }
        assert_eq!(
            seen_syls.len(),
            spans3.len(),
            "← 逐字母左移应覆盖全部 {} 个音节（含 Google 一个音节）: {seen_syls:?}",
            spans3.len()
        );
    }

    /// 混输句子在焦点音节上选备选：备选按音节坐标定位（不能用候选文本字数校验），
    /// 中文备选替换对应汉字，英文词备选只占一个音节。
    #[test]
    fn mixed_input_pick_alternative_uses_syllable_coordinates() {
        let mut s = new_test_session();
        s.set_shuangpin(ShuangpinScheme::Ziranma);
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, &["ui", "ys", "google", "uu", "ru", "fa"].concat());
        let cand = s.current_candidates.first().cloned().unwrap();
        assert_eq!(cand.text, "使用 Google 输入法");

        // 选「使用」块（音节 0..2）的备选：应成功锁定并刷新整句。
        assert!(
            s.replace_nova_block(0, 0, 2, 0, "适用"),
            "混输句子选多字备选不应被字数校验拒绝"
        );
        let text = s.current_candidates.first().unwrap().text.clone();
        assert!(text.starts_with("适用"), "选完备选后整句应刷新为「适用 …」: {text}");

        // 在 Google 音节上选英文备选：只覆盖 google 这一个音节。
        let mut s2 = new_test_session();
        s2.set_shuangpin(ShuangpinScheme::Ziranma);
        s2.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s2, &["ui", "ys", "google", "uu", "ru", "fa"].concat());
        assert!(
            s2.replace_nova_block(0, 2, 3, 2, "Gmail"),
            "英文词备选只占一个音节，应能替换 google"
        );
        let text2 = s2.current_candidates.first().unwrap().text.clone();
        assert!(text2.contains("Gmail"), "google 应替换为 Gmail: {text2}");
        assert!(text2.starts_with("使用") && text2.ends_with("输入法"), "前后文应保持不变: {text2}");
    }

    /// 固定输出指定 token 序列的假 Nova 打分后端（按已生成字数依次取 `target` 里的 token id），
    /// 用于验证用户词 / 锁定词块与模型整句的交互，不依赖真实 GGUF。
    struct TargetNovaScorer(Vec<i64>);

    struct TargetNovaSession {
        next_node: usize,
        depths: HashMap<usize, usize>,
        target: Vec<i64>,
    }

    impl ime_ai::NovaScoreSession for TargetNovaSession {
        fn append(&mut self, items: &[(usize, i64)]) -> Result<Vec<usize>, ime_ai::ScoreError> {
            let mut out = Vec::with_capacity(items.len());
            for (parent, _token) in items {
                let depth = self.depths.get(parent).copied().unwrap_or(0) + 1;
                let node = self.next_node;
                self.next_node += 1;
                self.depths.insert(node, depth);
                out.push(node);
            }
            Ok(out)
        }
        fn logprob(&mut self, node: usize, targets: &[i64]) -> Result<Vec<f64>, ime_ai::ScoreError> {
            let depth = self.depths.get(&node).copied().unwrap_or(0);
            let preferred = self.target.get(depth).copied().unwrap_or(-1);
            Ok(targets.iter().map(|&t| if t == preferred { 0.0 } else { -10.0 }).collect())
        }
        fn release(&mut self, _node: usize) {}
    }

    impl ime_ai::NovaScorer for TargetNovaScorer {
        fn model_id(&self) -> String { "target-nova".to_string() }
        fn short_tag(&self) -> String { "Nova test".to_string() }
        fn begin(&self, _base_tokens: &[i64]) -> Result<Box<dyn ime_ai::NovaScoreSession>, ime_ai::ScoreError> {
            let mut depths = HashMap::new();
            depths.insert(0, 0);
            Ok(Box::new(TargetNovaSession { next_node: 1, depths, target: self.0.clone() }))
        }
    }

    /// 造一个整句模式会话：写入 `user_words` 作为个人词库，模型固定输出 `target` token 序列。
    fn target_nova_session(
        lexicon: &CompiledLexicon,
        tag: &str,
        pairs: &[(&str, char)],
        target: Vec<i64>,
        user_words: &[(&str, &str)],
    ) -> KeySession {
        target_nova_session_typed(
            lexicon,
            tag,
            ShuangpinScheme::None,
            pairs,
            target,
            user_words,
            "xingyushurufa",
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn target_nova_session_typed(
        lexicon: &CompiledLexicon,
        tag: &str,
        scheme: ShuangpinScheme,
        pairs: &[(&str, char)],
        target: Vec<i64>,
        user_words: &[(&str, &str)],
        typed: &str,
    ) -> KeySession {
        use ime_ai::{NovaConfig, NovaEngine, NovaGenerator};
        use std::time::{Duration, Instant};
        let (model_path, charmap_path) = write_fixed_nova_model(tag, pairs);
        let cfg = NovaConfig {
            enabled: true,
            engine: NovaEngine::Gpt2Charmap,
            model_path: model_path.to_string_lossy().to_string(),
            charmap_path: charmap_path.to_string_lossy().to_string(),
            prompt_prefix: String::new(),
            ..NovaConfig::default()
        };
        let generator = NovaGenerator::new(cfg, lexicon)
            .unwrap()
            .with_scorer(Arc::new(TargetNovaScorer(target)));
        let _ = std::fs::remove_file(&model_path);
        let _ = std::fs::remove_file(&charmap_path);

        let mut s = strict_session(lexicon, scheme);
        for (code, text) in user_words {
            s.core.user_dict.record_commit(code, text, None);
        }
        s.core.user_dict.rebuild_derived_indexes();
        s.candidate_mode = CandidateMode::Sentence;
        s.set_nova_generator(Some(generator));
        type_str(&mut s, typed);
        let deadline = Instant::now() + Duration::from_secs(10);
        while s.nova_result_pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!s.nova_result_pending(), "Nova 后台计算超时");
        s.refresh_candidates_after_ai();
        s
    }

    /// 双拼下纯英文用户词（如 `nova` / `PC`）的编码必须是词本身的小写形式，
    /// 且敲同样按键时能按原始按键召回（不能被解成 `nuo'zha` / `pao` 后查不到）。
    #[test]
    fn shuangpin_english_user_word_uses_word_code_and_recalls() {
        let mut s = session_with(ShuangpinScheme::Ziranma);
        s.core.user_dict.record_commit_ex("nuo'zha", "nova", None, true);
        s.core.user_dict.record_commit_ex("pao", "PC", None, true);
        s.core.user_dict.rebuild_derived_indexes();
        assert!(s.core.user_dict.records.contains_key("nova\tnova"));
        assert!(s.core.user_dict.records.contains_key("pc\tPC"));
        assert!(!s.core.user_dict.records.contains_key("nuozha\tnova"));
        assert!(!s.core.user_dict.records.contains_key("pao\tPC"));

        type_keys(&mut s, "nova");
        let nova = s
            .current_candidates
            .iter()
            .find(|c| c.text == "nova")
            .unwrap_or_else(|| {
                panic!(
                    "双拼敲 nova 应召回英文用户词，实际候选: {:?}",
                    s.current_candidates.iter().take(8).map(|c| c.text.as_str()).collect::<Vec<_>>()
                )
            });
        assert!(nova.tag.starts_with("[记忆"), "应带个人记忆标签: {}", nova.tag);

        s.reset_input_state();
        type_keys(&mut s, "pc");
        assert!(
            s.current_candidates.iter().any(|c| c.text == "PC"),
            "双拼敲 pc 应召回 PC，实际候选: {:?}",
            s.current_candidates.iter().take(8).map(|c| c.text.as_str()).collect::<Vec<_>>()
        );
    }

    /// 回归用户反馈：
    /// 1) 个人词库里已有「星语 / 星语输入法」，模型输出「行与输入法」时不能靠 Nova 提权把用户词顶掉
    ///    （否则同一编码在不同窗口因上文不同给出不同候选）；
    /// 2) 模型输出与用户词一致时，5 字用户词不能吞成一整块，也不能被打上模型「纠错」标记（永远紫块）；
    /// 3) 手动选单字「星」后，锁定块独立成块，编码行仍逐音节，不再整块并成一块。
    #[test]
    fn nova_respects_user_word_and_keeps_blocks_split_after_pick() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent().unwrap().parent().unwrap().to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let pairs = [
            ("xing", '星'), ("xing", '行'), ("yu", '语'), ("yu", '与'),
            ("shu", '输'), ("shu", '书'), ("ru", '入'), ("ru", '如'), ("fa", '法'), ("fa", '发'),
        ];
        let user_words = [("xing'yu'shu'ru'fa", "星语输入法"), ("xing'yu", "星语")];

        // 1) 模型输出「行与输入法」（token 2/4/5/7/9）：用户词仍为首选并保留记忆标签。
        let s = target_nova_session(&lexicon, "uw-rival", &pairs, vec![2, 4, 5, 7, 9], &user_words);
        let top = s.current_candidates.first().expect("应有候选");
        assert_eq!(top.text, "星语输入法", "模型整句不应顶掉用户词: {:?}",
            s.current_candidates.iter().take(4).map(|c| c.text.as_str()).collect::<Vec<_>>());
        assert!(top.tag.starts_with("[记忆"), "用户词应保留个人记忆标签: {}", top.tag);

        // 2) 模型输出与用户词一致（token 1/3/5/7/9）：词块拆成「星语 / 输入法」，且不是紫块。
        let mut s = target_nova_session(&lexicon, "uw-same", &pairs, vec![1, 3, 5, 7, 9], &user_words);
        let vm = s.build_view_model();
        let top = vm.visible_candidates.first().expect("应有候选");
        assert_eq!(top.text, "星语输入法");
        assert!(top.tag.starts_with("[记忆"), "同文本时也应保留记忆标签: {}", top.tag);
        let blocks = vm.candidate_blocks.first().cloned().unwrap_or_default();
        let texts: Vec<&str> = blocks.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, vec!["星语", "输入法"], "5 字用户词不应吞成一整块: {texts:?}");
        assert!(blocks.iter().all(|b| !b.corrected), "用户词块不应标成模型纠错: {blocks:?}");

        // 3) 手动选单字「星」：锁定块独立成块，编码行仍逐音节。
        let pos = s
            .current_candidates
            .iter()
            .position(|c| c.text == "星")
            .expect("候选里应有单字「星」");
        s.select_candidate(pos);
        let vm = s.build_view_model();
        assert_eq!(vm.syllable_spans.len(), 5, "编码行应保持逐音节: {:?}",
            vm.syllable_spans.iter().map(|sp| sp.code_key.clone()).collect::<Vec<_>>());
        let blocks = vm.candidate_blocks.first().cloned().unwrap_or_default();
        let texts: Vec<&str> = blocks.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, vec!["星", "语", "输入法"], "锁定块应独立成块: {texts:?}");
        assert!(blocks[0].pinned, "选中的「星」应标 pinned: {blocks:?}");
        assert!(!blocks[0].focused, "选中的「星」不应同时是焦点块（否则显示成黄色）: {blocks:?}");
        assert!(blocks[1..].iter().all(|b| !b.pinned), "其余块不应被标 pinned: {blocks:?}");
    }

    /// 手动选词后词块应显示绿色（pinned 且不再被 focused 覆盖成黄色），焦点照搬星语
    /// `nova_focus_next` 挪到右边下一块；Nova 异步结果未回来时的兜底词块也要保留 pinned。
    #[test]
    fn picked_block_turns_green_and_focus_advances_to_next_block() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent().unwrap().parent().unwrap().to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let pairs = [
            ("xing", '星'), ("xing", '行'), ("yu", '语'), ("yu", '与'),
            ("shu", '输'), ("shu", '书'), ("ru", '入'), ("ru", '如'), ("fa", '法'), ("fa", '发'),
        ];
        let user_words = [("xing'yu'shu'ru'fa", "星语输入法"), ("xing'yu", "星语")];
        let mut s = target_nova_session(&lexicon, "uw-green", &pairs, vec![1, 3, 5, 7, 9], &user_words);

        // 1) 候选表手动选单字「星」：锁定的块变绿（pinned 且不 focused），焦点挪到下一块「语」。
        let pos = s
            .current_candidates
            .iter()
            .position(|c| c.text == "星")
            .expect("候选里应有单字「星」");
        s.select_candidate(pos);
        let vm = s.build_view_model();
        let blocks = vm.candidate_blocks.first().cloned().unwrap_or_default();
        assert!(blocks[0].pinned, "选中的「星」应标 pinned: {blocks:?}");
        assert!(!blocks[0].focused, "选中的「星」不应同时是焦点块（否则显示成黄色）: {blocks:?}");
        let focused: Vec<&str> = blocks
            .iter()
            .filter(|b| b.focused)
            .map(|b| b.text.as_str())
            .collect();
        assert_eq!(focused, vec!["语"], "焦点应挪到下一块「语」: {blocks:?}");

        // 2) 聚焦在「语」上选整块备选：选完「语」变绿，焦点继续挪到下一块「输入法」。
        assert!(s.replace_nova_block(0, 1, 2, 1, "语"));
        let vm = s.build_view_model();
        let blocks = vm.candidate_blocks.first().cloned().unwrap_or_default();
        let yu = blocks.iter().find(|b| b.text == "语").expect("应有「语」块");
        assert!(yu.pinned && !yu.focused, "选完的「语」应只标 pinned 变绿: {blocks:?}");
        let focused: Vec<&str> = blocks
            .iter()
            .filter(|b| b.focused)
            .map(|b| b.text.as_str())
            .collect();
        assert_eq!(focused, vec!["输入法"], "焦点应继续挪到下一块: {blocks:?}");

        // 3) 没有 Nova 词块（异步未就绪 / 未启用模型）时的兜底词块也要带 pinned，
        //    否则手动选词后先显示蓝色，等异步结果回来才变绿。
        let mut plain = new_test_session();
        plain.candidate_mode = CandidateMode::Sentence;
        type_str(&mut plain, "xingyu");
        plain.pinned_segments.insert(0, (4, "星".to_string()));
        plain.recompute_candidates();
        let vm = plain.build_view_model();
        let blocks = vm.candidate_blocks.first().cloned().unwrap_or_default();
        assert!(
            blocks.iter().any(|b| b.pinned && b.start == 0),
            "兜底词块应带 pinned: {blocks:?}"
        );
        assert!(blocks.iter().all(|b| !b.focused), "句尾无焦点: {blocks:?}");
    }

    /// 回归用户反馈：双拼 `xkyu`（星语）展开备选时，不能把合并前的单字备选
    /// （「性 / 欲 / 与 / 于」）当成整个用户词的备选，应给出词库里等长的同音词（性欲 / 星雨 / 幸运）。
    #[test]
    fn merged_user_word_block_drops_subblock_single_char_alternatives() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent().unwrap().parent().unwrap().to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let pairs = [
            ("xing", '星'), ("xing", '行'), ("yu", '语'), ("yu", '与'),
        ];
        let s = target_nova_session_typed(
            &lexicon,
            "xkyu-alts",
            ShuangpinScheme::Xiaohe,
            &pairs,
            vec![1, 3],
            &[("xing'yu", "星语")],
            "xkyu",
        );
        let vm = s.build_view_model();
        let top = vm.visible_candidates.first().expect("应有候选");
        assert_eq!(top.text, "星语");
        let blocks = vm.candidate_blocks.first().cloned().unwrap_or_default();
        let block = blocks
            .iter()
            .find(|b| b.text == "星语")
            .unwrap_or_else(|| panic!("首选词块应为「星语」: {blocks:?}"));
        let alts: Vec<&str> = block.alternatives.iter().map(|a| a.text.as_str()).collect();
        assert!(
            alts.iter().all(|t| t.chars().count() == 2),
            "合并后的用户词备选不应混入单字备选: {alts:?}"
        );
        assert!(
            alts.contains(&"性欲"),
            "应给出词库等长同音词（如 性欲）: {alts:?}"
        );
    }

    /// 回归 iOS 反馈：iOS 走 ime-ffi，从未把引擎切到整句模式（candidate_mode 保持传统）。
    /// 手动组词「星语」后重打 xkyu，合并出的用户词块不能只剩首选没有备选，
    /// 传统模式下也要像整句模式一样从词库补等长同音词（性欲 / 星雨 / 幸遇）。
    #[test]
    fn traditional_mode_user_word_block_keeps_lexicon_alternatives() {
        use ime_ai::{NovaConfig, NovaEngine, NovaGenerator};
        use std::time::{Duration, Instant};
        let lexicon = test_lexicon();
        let pairs = [
            ("xing", '星'), ("xing", '行'), ("yu", '语'), ("yu", '与'),
        ];
        let (model_path, charmap_path) =
            write_fixed_nova_model("xkyu-alts-traditional", &pairs);
        let cfg = NovaConfig {
            enabled: true,
            engine: NovaEngine::Gpt2Charmap,
            model_path: model_path.to_string_lossy().to_string(),
            charmap_path: charmap_path.to_string_lossy().to_string(),
            prompt_prefix: String::new(),
            ..NovaConfig::default()
        };
        let generator = NovaGenerator::new(cfg, lexicon)
            .unwrap()
            .with_scorer(Arc::new(TargetNovaScorer(vec![1, 3])));
        let mut s = strict_session(lexicon, ShuangpinScheme::Xiaohe);
        s.core.user_dict.record_commit("xing'yu", "星语", None);
        s.core.user_dict.rebuild_derived_indexes();
        assert_eq!(
            s.candidate_mode,
            CandidateMode::Traditional,
            "iOS 默认走传统候选模式，本测试要覆盖的正是这条路径"
        );
        s.set_nova_generator(Some(generator));
        type_str(&mut s, "xkyu");
        let deadline = Instant::now() + Duration::from_secs(10);
        while s.nova_result_pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!s.nova_result_pending(), "Nova 后台计算超时");
        s.refresh_candidates_after_ai();

        let vm = s.build_view_model();
        let texts: Vec<&str> = vm.visible_candidates.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts.first().copied(), Some("星语"), "实际候选={texts:?}");
        assert!(texts.contains(&"性欲"), "其他同音候选不应丢失: {texts:?}");
        let blocks = vm.candidate_blocks.first().cloned().unwrap_or_default();
        let block = blocks
            .iter()
            .find(|b| b.text == "星语")
            .unwrap_or_else(|| panic!("首选词块应为「星语」: {blocks:?}"));
        let alts: Vec<&str> = block.alternatives.iter().map(|a| a.text.as_str()).collect();
        assert!(
            alts.iter().all(|t| t.chars().count() == 2),
            "备选不应混入单字: {alts:?}"
        );
        assert!(
            alts.contains(&"性欲") && alts.contains(&"星雨"),
            "传统模式下用户词块也要有词库等长同音备选: {alts:?}"
        );
        let _ = std::fs::remove_file(&model_path);
        let _ = std::fs::remove_file(&charmap_path);
    }

    /// 焦点备选池上限从 24 提到 48：同音字多的音节（如 shi）应能翻到 48 项 / 8 页，
    /// 让生僻同音单字在整句模式下也有机会翻到，而不是卡在第 4 页。
    #[test]
    fn sentence_focus_alt_pool_holds_48_and_pages_to_8() {
        assert_eq!(NOVA_ALT_POOL_MAX, 48);
        let mut s = new_test_session();
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, "shi");
        s.cursor_pos = 1;
        s.cursor_syllable_mode = true;
        s.recompute_candidates();
        assert_eq!(
            s.nova_focus_alts.len(),
            48,
            "shi 的焦点备选池应填满 48 项: {:?}",
            s.nova_focus_alts.iter().map(|a| a.text.as_str()).collect::<Vec<_>>()
        );
        let vm = s.build_view_model();
        assert_eq!(vm.nova_alt_pages, 8, "48 项 / 每页 6 = 8 页");
        // 备选去重且不含 ASCII 原始按键边
        let texts: Vec<&str> = s.nova_focus_alts.iter().map(|a| a.text.as_str()).collect();
        let unique: std::collections::HashSet<&str> = texts.iter().copied().collect();
        assert_eq!(unique.len(), texts.len(), "备选不应重复");
        assert!(texts.iter().all(|t| !t.is_ascii()));
    }


    /// 回归：中英混输句子手动改字后，pin 触发的 segment_nova_sentence 重切块不能把
    /// 前后汉字和英文吞成一整个大块（「我在用Windows / 版 / 的软件」而非整句一大块）。
    /// 根因是 mixed_nova_input 展开英文时 aligned span 的 pinyin 沿用整词 "windows"，
    /// 需对 ASCII 字面步用单字符作 syl_key，segment_nova_sentence 才能识别 ASCII 原子段。
    #[test]
    fn mixed_input_pin_keeps_neighboring_words_split() {
        use ime_ai::nova::{NovaBlock, NovaCandidate};
        let lexicon = test_lexicon();
        let mut s = new_test_session();
        s.set_shuangpin(ShuangpinScheme::Xiaohe);
        type_str(&mut s, "wozdyswindowsbjderrjm");
        let cand = s.current_candidates[0].clone();
        let generated_text = "我在用Windows办的软件";
        let (_, _, aligned, _) = mixed_nova_input(&cand.syllable_spans).unwrap();
        assert_eq!(aligned.len(), generated_text.chars().count());
        let generated = NovaCandidate {
            text: generated_text.to_string(),
            score: 0.0,
            full_score: 0.0,
            syllables: vec![],
            blocks: vec![NovaBlock {
                text: generated_text.to_string(),
                start: 0,
                end: generated_text.chars().count(),
                confidence: 0.5,
                alternatives: vec![],
                pinned: false,
                focused: false,
                corrected: false,
                uncertain: false,
            }],
        };
        let mut pinned = std::collections::HashMap::new();
        pinned.insert(13, (15, "版".to_string())); // ban 音节 13..15 改「办」→「版」
        let out = apply_pins_to_nova_candidate(
            &generated, &aligned, &pinned, None, lexicon, &s.core.user_dict,
        );
        assert_eq!(out.text, "我在用Windows版的软件");
        let pieces: Vec<&str> = out.blocks.iter().map(|b| b.text.as_str()).collect();
        assert!(pieces.contains(&"Windows"), "英文应独立成块: {pieces:?}");
        assert!(
            !pieces.iter().any(|p| p.contains("Windows") && p.chars().count() > 7),
            "英文不应吞并相邻汉字成大块: {pieces:?}"
        );
        let ban = out.blocks.iter().find(|b| b.text == "版").unwrap();
        assert!(ban.pinned, "改选的「版」应标记 pinned: {pieces:?}");
        assert!(out.blocks.len() >= 4, "前后词应保持细分而非合并成整块: {pieces:?}");
    }

    /// 回归：手动改词后按该块音节区间现算的完整备选池必须刷新，且包含被替换掉的原词。
    /// 以「妈妈」→「麻麻」为例：改完后点「麻麻」块，nova_block_alt_pool(4, 6) 应同时含
    /// 「麻麻」（当前词）与「妈妈」（原词），让用户可以随时换回去。
    #[test]
    fn block_alt_pool_refreshes_after_pick_and_keeps_original_word() {
        let mut s = new_test_session();
        s.set_shuangpin(ShuangpinScheme::Xiaohe);
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, "niuiuvdemama");
        let first = s.current_candidates.first().unwrap();
        assert_eq!(first.text, "你是谁的妈妈");
        let syls = first.syllable_spans.len();
        assert_eq!(syls, 6, "ni ui uv de ma ma 六个音节");
        // 先确认改词前「妈妈」块（音节 4..6）的备选池含「妈妈」同音词
        let before = s.nova_block_alt_pool(4, 6);
        assert!(
            before.iter().any(|a| a.text == "妈妈"),
            "改词前池应含「妈妈」: {:?}",
            before.iter().map(|a| a.text.as_str()).collect::<Vec<_>>()
        );
        // 手动把「妈妈」块改成「麻麻」
        assert!(s.replace_nova_block(0, 4, 6, 4, "麻麻"));
        assert!(
            s.current_candidates.first().unwrap().text.ends_with("麻麻"),
            "改词后尾部应为「麻麻」: {:?}",
            s.current_candidates.first().unwrap().text
        );
        // 改词后再次点开「麻麻」块，现算池应刷新且仍含原词「妈妈」和当前词「麻麻」
        let after = s.nova_block_alt_pool(4, 6);
        let texts: Vec<&str> = after.iter().map(|a| a.text.as_str()).collect();
        assert!(texts.contains(&"麻麻"), "改词后池应含当前词「麻麻」: {texts:?}");
        assert!(texts.contains(&"妈妈"), "改词后池应仍含原词「妈妈」以便换回: {texts:?}");
        assert!(texts.iter().all(|t| !t.is_ascii()), "备选不应含 ASCII 按键边: {texts:?}");
    }

    /// 回归：星语整句下长按某词块删个人记忆，必须按该块的音节区间折算编码后命中并删除，
    /// 且只删该词的记忆、不影响句中其它块。
    #[test]
    fn forget_nova_block_deletes_only_that_blocks_memory() {
        let mut s = new_test_session();
        s.set_shuangpin(ShuangpinScheme::Xiaohe);
        s.candidate_mode = CandidateMode::Sentence;
        type_str(&mut s, "niuiuvdemama");
        // 给尾部 `ma ma`（音节 4..6）记一条个人记忆「麻麻」
        s.core.user_dict.record_commit("mama", "麻麻", None);
        assert!(
            s.can_forget_nova_block(4, 6, "麻麻"),
            "词块「麻麻」来自个人记忆，长按应可删"
        );
        assert!(
            !s.can_forget_nova_block(4, 6, "妈妈"),
            "系统词库词不该判定为可删"
        );
        let (removed, _vm) = s.forget_nova_block(4, 6, "麻麻");
        assert!(removed, "长按词块「麻麻」应删到个人记忆");
        assert!(
            !s.can_forget_nova_block(4, 6, "麻麻"),
            "删完后再次长按不该再弹删除按钮"
        );
        assert!(
            s.core.user_dict.records.is_empty(),
            "只应删掉这一条记忆: {:?}",
            s.core.user_dict.records.keys().collect::<Vec<_>>()
        );
    }

}
