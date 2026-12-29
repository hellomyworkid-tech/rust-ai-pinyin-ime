//! 候选栏共享布局 + 共享绘制（服务浮窗与宿主进程内候选窗共用同一套实现）。
//!
//! 背景：以前服务浮窗（`ime_global_service.rs`）和宿主内候选窗（`inproc_ui.rs`）
//! 各写了一套布局和 GDI 绘制，导致两处样式/尺寸/截断行为不断漂移。这里把：
//!   1. `CandView`：与平台无关的候选栏视图（音节 / 整句 / 候选 / 幽灵续写 / 悬停状态）；
//!   2. `layout_cand`：唯一的布局算法（返回窗口尺寸 + 所有热区 + 行几何）；
//!   3. `paint_cand`：唯一的绘制算法（只读 `CandTheme` token + `CandFonts`）；
//! 抽成一份。两边只负责把各自的数据填成 `CandView`。
//!
//! 所有坐标/尺寸都用**物理像素**。服务进程候选窗是 DPI 未感知的（系统整体拉伸），
//! 传入 `scale = 100` 即可与原逻辑坐标 1:1；宿主内候选窗是 DPI 感知的，按真实
//! DPI 百分比传入 `scale`（如 200% → 200）。

#![cfg(target_os = "windows")]

use crate::cand_theme::CandTheme;
use crate::tsf_com::OverlayAppearance;
use std::ffi::c_void;
use std::mem::zeroed;
use std::ptr::{null, null_mut};

use std::sync::OnceLock;

type Hdc = isize;
type Hfont = isize;

const TRANSPARENT: i32 = 1;

// DrawTextW 格式
pub const T_LINE: u32 = 0x0000_0020 | 0x0000_0004 | 0x0000_8000; // SINGLELINE | VCENTER | END_ELLIPSIS
pub const T_CENTER: u32 = 0x0000_0020 | 0x0000_0004 | 0x0000_0001; // SINGLELINE | VCENTER | CENTER
pub const T_RIGHT: u32 = 0x0000_0002;

const DT_NOPREFIX: u32 = 0x0000_0800;
const DT_SINGLELINE: u32 = 0x0000_0020;
const DT_VCENTER: u32 = 0x0000_0004;
// Win32: DT_CALCRECT = 0x400；0x1000 是 DT_INTERNAL。
// 写错时 DrawTextW 不会计算宽度，measure_text 恒返 0，
// 窗口宽度只剩固定开销，候选文字会被 DT_END_ELLIPSIS 提前截断。
const DT_CALCRECT: u32 = 0x0000_0400;
/// 不带省略号的行绘制：编码音节 / 分隔符 / 整句分段都很短，窗口宽度已按
/// 完整文本计算过，绝不能因为 1~2px 的 GDI 舍入差就被画成 `...`。
pub const T_LINE_FULL: u32 = DT_SINGLELINE | DT_VCENTER;

/// 100% 基准下的布局常量（与旧服务浮窗完全一致）。
pub const C_BASE_W: i32 = 420;
pub const C_GHOST_H: i32 = 44;
const C_ROW1_T: i32 = 6;
const C_ROW1_B: i32 = 32;
const C_ROW2_T: i32 = 33;
const C_ROW2_B: i32 = 55;
const C_DIVIDER_Y: i32 = 58;
const C_ROW3_T: i32 = 62;
const C_ARROW_W: i32 = 24;
const V_FOOTER_H: i32 = 30;
const V_CAND_MIN_W: i32 = 156;
const CAND_MAX_W: i32 = 980;
const CAND_MIN_SCREEN_W: i32 = 160;

#[inline]
pub fn px(v: i32, scale: i32) -> i32 {
    v.saturating_mul(scale.max(1)) / 100
}

/// 把外观参数夹回合法区间（旧配置/跨版本推送可能越界）。
pub fn normalize_app(app: &OverlayAppearance) -> OverlayAppearance {
    let mut a = app.clone();
    a.font_size = a.font_size.clamp(12, 26);
    a.preedit_font_size = a.preedit_font_size.clamp(10, 22);
    a.row_height = a.row_height.clamp(26, 52);
    a.corner_radius = a.corner_radius.clamp(0, 20);
    if a.row_spacing <= 0 {
        a.row_spacing = 4;
    }
    a.row_spacing = a.row_spacing.clamp(0, 16);
    if a.font_family.trim().is_empty() {
        a.font_family = "Microsoft YaHei UI".to_string();
    }
    a
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// 热区类型（与服务浮窗原有的 `CandHitZone` 一一对应）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpotKind {
    PinyinSyllable(usize),
    PinyinEnd,
    PrevSyllable,
    NextSyllable,
    ClearPinyin,
    Sentence,
    Candidate(usize),
    /// 星语式词块热区：(候选下标, 词块下标)。
    NovaBlock(usize, usize),
    /// 快速替换列中的第 N 个备选。
    NovaAlt(usize),
    /// 星语整句面板：字母行第 N 格（点击移动光标）。
    NovaLetter(usize),
    /// 星语整句面板：第 N 个词块 chip（点击设焦点 / 弹备选）。
    NovaChip(usize),
    /// 星语整句面板：焦点块下第 N 个备选格（点击原地替换）。
    NovaChoice(usize),
    PrevPage,
    NextPage,
    AcceptGhost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CandSpot {
    pub kind: SpotKind,
    pub rect: PRect,
}

/// 各行的纵向几何（物理像素）。
#[derive(Clone, Copy, Debug)]
pub struct RowGeom {
    pub r1_t: i32,
    pub r1_b: i32,
    pub r2_t: i32,
    pub r2_b: i32,
    pub div_y: i32,
    pub r3_t: i32,
    pub row_h: i32,
    pub row_pitch: i32,
    pub total_h: i32,
}

/// 行布局：展开预编辑区时三行齐全；收起预编辑区时整句行顶到最上面。
pub fn rows(app: &OverlayAppearance, scale: i32) -> RowGeom {
    let row_h = px(app.row_height, scale);
    let row_spacing = px(app.row_spacing.max(0), scale);
    let row_pitch = row_h + row_spacing;
    if app.show_preedit {
        RowGeom {
            r1_t: px(C_ROW1_T, scale),
            r1_b: px(C_ROW1_B, scale),
            r2_t: px(C_ROW2_T, scale),
            r2_b: px(C_ROW2_B, scale),
            div_y: px(C_DIVIDER_Y, scale),
            r3_t: px(C_ROW3_T, scale),
            row_h,
            row_pitch,
            total_h: px(C_ROW3_T + app.row_height + 8, scale),
        }
    } else {
        RowGeom {
            r1_t: 0,
            r1_b: 0,
            r2_t: px(6, scale),
            r2_b: px(30, scale),
            div_y: px(33, scale),
            r3_t: px(37, scale),
            row_h,
            row_pitch,
            total_h: px(37 + app.row_height + 8, scale),
        }
    }
}

// ---------------------------------------------------------------------------
// 共享视图模型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct CandSyllable {
    pub text: String,
    pub active: bool,
    pub pinned: bool,
    pub hover: bool,
    /// 光标落在本音节内时，光标左侧前缀的**字符数**。
    pub caret_chars: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct CandSentence {
    pub parts: Vec<(String, bool)>,
    pub selected: bool,
    pub hover: bool,
    /// 当前有活跃音节（用于显示 "↑ 整句" 提示）。
    pub active_syllable: bool,
}

/// 星语 `nova_ui_block_color()` 的语义色，不含具体 RGB。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CandBlockColor {
    #[default]
    Blue,
    Purple,
    Orange,
    Green,
    Focus,
}

#[derive(Clone, Debug, Default)]
pub struct CandBlock {
    pub text: String,
    pub color: CandBlockColor,
    pub alt_count: usize,
}

#[derive(Clone, Debug, Default)]
pub struct CandCandidate {
    /// 显示的序号（1 起始）
    pub num: i32,
    pub text: String,
    pub hint: Option<String>,
    pub selected: bool,
    pub hover: bool,
    pub ai: bool,
    /// 非空时按词块分段着色；为空时退回整条纯文本绘制。
    pub blocks: Vec<CandBlock>,
}

#[derive(Clone, Debug, Default)]
pub struct CandAltItem {
    pub text: String,
    pub share: f32,
}

#[derive(Clone, Debug, Default)]
pub struct CandAltView {
    pub title: String,
    pub items: Vec<CandAltItem>,
}

// ---------------------------------------------------------------------------
// 星语整句面板（独立显示模式）
//
// 这是与「普通候选列表」并列的另一套候选栏：星语在有整句词块树时用它替换
// 整条候选栏。视觉严格照搬 nova-ui/src/layout.cc 的 AddLetters + AddTree：
//   1. 顶部深色字母行：原始按键一字一格，被词块覆盖的字母下方画同色线，
//      焦点块黄色、光标一根黄色竖线；
//   2. 中间彩色圆角词块 chip 一行，块下可显示 share 百分比；
//   3. 焦点块下方用竖线分支引出深灰备选格 1/2/3/4，点按即原地替换。
// 普通候选栏代码路径完全不引用这些结构，所以关闭 Nova 时界面与旧版一致。
// ---------------------------------------------------------------------------

/// 字母行中的一格：`text` 是单个原始按键字符（如 `a` / `m`），
/// `color` 是覆盖它的词块语义色（用于下方同色线），`covered=false` 时用暗色。
#[derive(Clone, Debug, Default)]
pub struct NovaLetter {
    pub text: String,
    pub color: CandBlockColor,
    pub covered: bool,
    /// 是一个音节的第一个字母：其左侧留半个字母宽的间隙（星语 layout.cc 的 break_before）。
    #[allow(dead_code)]
    pub syllable_start: bool,
}

/// 一个词块 chip。
#[derive(Clone, Debug, Default)]
pub struct NovaChip {
    pub text: String,
    pub color: CandBlockColor,
    /// 句子份额 0..1；`has_share=false` 时不画百分比。
    pub share: f32,
    pub has_share: bool,
    /// 焦点块：黄底黑字。
    pub focused: bool,
    /// 该块在输入按键串里的起止位置，用于字母行下划线对齐（字节偏移）。
    pub key_start: usize,
    pub key_end: usize,
}

/// 焦点块下方的一个备选格。
#[derive(Clone, Debug, Default)]
pub struct NovaChoice {
    pub text: String,
    pub share: f32,
    pub has_share: bool,
    /// 当前用上下键选中的备选（蓝底）。
    pub current: bool,
    /// 备选起始音节（句内字符下标）：选中后只固定 `from..from+字数` 这一段。
    pub from: usize,
}

/// 词块备选输入：`from` 是备选起始音节（句内字符下标），
/// 光标音节单字备选指向光标音节，组词备选指向块首音节。
#[derive(Clone, Debug, Default)]
pub struct NovaAltInput {
    pub text: String,
    pub share: f32,
    pub from: usize,
}

#[derive(Clone, Debug, Default)]
pub struct NovaPanelView {
    /// 原始按键字母行（逐字符）；为空时不画字母行。
    pub letters: Vec<NovaLetter>,
    /// 字母行光标位置（0..=letters.len()）；画在光标左侧。
    pub cursor: usize,
    pub chips: Vec<NovaChip>,
    /// 焦点词块下标（黄色高亮）；`None` 表示没有焦点（例如光标在句尾）。
    pub focused: Option<usize>,
    /// 显示备选分支的块下标：有焦点时是焦点块；没有焦点时是星语的总览块
    /// （单块短词直选、或最左边拿不准/被改写的块），此时块仍是普通蓝色。
    pub choices_chip: Option<usize>,
    /// 该块的备选格。
    pub choices: Vec<NovaChoice>,
}

/// 与平台无关的词块输入：两个调用端（服务浮窗 / 宿主内候选窗）各自把
/// 自己的词块类型转成它，再交给 `build_nova_panel` 统一构造面板。
#[derive(Clone, Debug, Default)]
pub struct NovaChipInput {
    pub text: String,
    pub share: f32,
    pub has_share: bool,
    /// 星语 flags 语义：优先级 pinned > corrected > uncertain > 普通；focused 单独生效。
    pub pinned: bool,
    pub focused: bool,
    pub corrected: bool,
    pub uncertain: bool,
    /// 该块覆盖的按键字符起止（用于字母行下划线对齐）。
    pub key_start: usize,
    pub key_end: usize,
    pub alts: Vec<NovaAltInput>,
}

/// 语义 flags → 星语颜色（nova-ui/src/model.cc 的 `nova_ui_block_color`）。
pub fn nova_block_color(pinned: bool, corrected: bool, uncertain: bool) -> CandBlockColor {
    if pinned {
        CandBlockColor::Green
    } else if corrected {
        CandBlockColor::Purple
    } else if uncertain {
        CandBlockColor::Orange
    } else {
        CandBlockColor::Blue
    }
}

/// 把词块的「生成汉字字符区间」映射到「原始按键字符区间」。
/// 一字对一音节：汉字下标 [word_start, word_end) 对应音节[i]；第 i 个音节在
/// 按键串里占 `syllable_key_lens[i]` 个字符，累加即得按键字符起止。
pub fn map_word_range_to_keys(
    syllable_key_lens: &[usize],
    word_start: usize,
    word_end: usize,
) -> (usize, usize) {
    let start_chars: usize = syllable_key_lens
        .iter()
        .take(word_start.min(syllable_key_lens.len()))
        .sum();
    let end_chars: usize = syllable_key_lens
        .iter()
        .take(word_end.min(syllable_key_lens.len()))
        .sum();
    (start_chars, end_chars.max(start_chars))
}

/// 把中性的词块输入 + 字母行构造成整句面板视图。
/// `letters` 为逐字符的原始按键；每块的 `key_start/key_end` 是按键串里的字符下标，
/// 落在该区间内的字母标为该块颜色（下划线）；未覆盖的字母用暗色。
pub fn build_nova_panel(
    letters_raw: &str,
    cursor: usize,
    inputs: &[NovaChipInput],
    syllable_key_lens: &[usize],
) -> NovaPanelView {
    let letter_chars: Vec<char> = letters_raw.chars().collect();
    // 每个音节首字母：累加各音节按键数得到它在字母串里的下标。
    let mut syllable_starts = vec![false; letter_chars.len()];
    let mut acc = 0usize;
    for &len in syllable_key_lens {
        if acc < syllable_starts.len() {
            syllable_starts[acc] = true;
        }
        acc += len;
    }
    let mut letters: Vec<NovaLetter> = letter_chars
        .iter()
        .enumerate()
        .map(|(i, c)| NovaLetter {
            text: c.to_string(),
            color: CandBlockColor::Blue,
            covered: false,
            syllable_start: syllable_starts.get(i).copied().unwrap_or(i == 0),
        })
        .collect();
    let mut chips = Vec::with_capacity(inputs.len());
    let mut focused = None;
    for (idx, b) in inputs.iter().enumerate() {
        let color = nova_block_color(b.pinned, b.corrected, b.uncertain);
        // 标记被该块覆盖的字母（字符下标区间）。
        let s = b.key_start.min(letters.len());
        let e = b.key_end.min(letters.len()).max(s);
        for letter in letters.iter_mut().take(e).skip(s) {
            letter.covered = true;
            letter.color = color;
        }
        if b.focused {
            focused = Some(idx);
        }
        chips.push(NovaChip {
            text: b.text.clone(),
            color,
            share: b.share,
            has_share: b.has_share,
            focused: b.focused,
            key_start: b.key_start,
            key_end: b.key_end,
        });
    }
    // 星语总览块（pick_overview）：没有焦点时也要有块挂出备选列。
    // 单块短词：非固定块直接常显同音备选；多块：最左边拿不准/被改写的块。
    let choices_chip = focused.or_else(|| {
        if chips.len() == 1 {
            let b = &inputs[0];
            (!b.pinned && !b.alts.is_empty()).then_some(0)
        } else {
            inputs.iter().enumerate().find_map(|(i, b)| {
                (!b.pinned && (b.uncertain || b.corrected) && !b.alts.is_empty()).then_some(i)
            })
        }
    });
    let choices = choices_chip
        .and_then(|f| inputs.get(f))
        .map(|b| {
            b.alts
                .iter()
                .map(|a| NovaChoice {
                    text: a.text.clone(),
                    share: a.share,
                    has_share: b.has_share,
                    // 默认不铺蓝；只有上下键换词时才高亮（星语 block.current）。
                    current: false,
                    from: a.from,
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    NovaPanelView {
        letters,
        cursor,
        chips,
        focused,
        choices_chip,
        choices,
    }
}

#[derive(Clone, Debug, Default)]
pub struct CandView {
    pub appearance: OverlayAppearance,
    pub syllables: Vec<CandSyllable>,
    pub sentence: Option<CandSentence>,
    pub candidates: Vec<CandCandidate>,
    /// 幽灵续写文本（AI 续写提示）；存在时窗口只画一行采纳提示。
    pub ghost: Option<String>,
    pub ghost_hover: bool,
    /// 星语式快速替换列；存在时窗口只画这张备选列表。
    pub alt: Option<CandAltView>,
    /// 星语整句面板；存在时窗口只画「字母行 + 词块树 + 备选分支」，
    /// 完全跳过普通候选列表。这是与星语候选栏一致的独立显示模式。
    pub nova_panel: Option<NovaPanelView>,
    /// 整句面板是否向上生长（光标在屏幕下方/下面放不下时，星语面板翻到光标上方：
    /// 自上而下为备选列 → 词块 → 字母行，字母行贴着光标）。
    pub upward: bool,
    pub tool_hover: Option<SpotKind>,
    pub prev_enabled: bool,
    pub next_enabled: bool,
    pub prev_hover: bool,
    pub next_hover: bool,
}

#[derive(Clone, Debug)]
pub struct CandLayout {
    pub w: i32,
    pub h: i32,
    pub geom: RowGeom,
    pub spots: Vec<CandSpot>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontKind {
    Pinyin,
    Small,
    SmallB,
    Num,
    Cand,
    Icon,
    Arrow,
    /// 整句面板正文（星语 `NOVA_FONT_BODY`）
    NovaBody,
    /// 整句面板字母行（星语 `NOVA_FONT_LETTER`）
    NovaLetter,
    /// 整句面板备选编号（星语 `NOVA_FONT_LABEL`）
    NovaLabel,
    /// 整句面板词频 share（星语 `NOVA_FONT_SHARE`）
    NovaShare,
}

/// 星语整句面板字母行 / 备选编号使用的等宽字体（对应主题 `font/mono` 留空时的系统等宽字体）。
pub const NOVA_MONO_FAMILY: &str = "Consolas";

/// 整句面板的正文逻辑字号：把本输入法的 `font_size`（px，默认 17）换算成
/// 星语主题默认的 15pt（96 DPI 下 20 逻辑 px）。整句面板的字号、行高、词块高都从它派生；
/// 传统候选栏仍用 `font_size` 原值，互不影响。
pub fn nova_body_logical(font_size: i32) -> i32 {
    let fs = if font_size > 0 { font_size } else { 17 };
    ((fs * 20 + 8) / 17).max(12)
}

/// 星语 `nova_ui_font_size`：正文、字母、编号、share 四档字号（逻辑 px）。
/// 默认主题下的字号（等价于星语 `font/size = 15` 点）。
pub fn nova_font_sizes(font_size: i32) -> (i32, i32, i32, i32) {
    nova_font_sizes_for(font_size, &CandTheme::default())
}

/// 星语主题 `font/size`（点）：>0 时按点换算成逻辑 px（96 DPI 下 1 点 = 4/3 px），
/// 否则跟随本输入法的候选词字号（`font_size`）。
pub fn nova_body_logical_for(font_size: i32, theme: &CandTheme) -> i32 {
    if theme.nova_font_size.is_finite() && theme.nova_font_size > 0.0 {
        ((theme.nova_font_size * 4.0 / 3.0).round() as i32).clamp(10, 80)
    } else {
        nova_body_logical(font_size)
    }
}

/// 按主题字号计算四档字号（照搬星语 `nova_ui_font_size`：letter 0.9 / label 0.68 / share 0.62）。
pub fn nova_font_sizes_for(font_size: i32, theme: &CandTheme) -> (i32, i32, i32, i32) {
    let body = nova_body_logical_for(font_size, theme);
    let letter = ((body as f32 * 0.9).round() as i32).max(1);
    let label = ((body as f32 * 0.68).round() as i32).max(1);
    let share = ((body as f32 * 0.62).round() as i32).max(1);
    (body, letter, label, share)
}

/// 星语整句面板的几何常量（物理 px）。
///
/// 照搬 nova-ui/src/layout.cc 的常量与主题形状字段：
/// - 主题里的 `shape/edge`、`chip_padding`、`column_gap`、`chip_radius` 以「点」计，
///   与星语字号同一坐标系，这里按 1 点 = 4/3 逻辑 px 换算（不随字号缩放，和星语一致）；
/// - 行高/词块高 = `ceil(正文 px * shape/row_height|chip_height)`；
/// - 其余内部常量（share 行 13、分支缩进 16、总线间距 5、spine 偏移 10、圆角 4 等）同样是点。
#[derive(Clone, Copy, Debug)]
struct NovaMetrics {
    edge: i32,
    chip_pad: i32,
    col_gap: i32,
    chip_h: i32,
    row_h: i32,
    share_h: i32,
    alt_indent: i32,
    alt_pad: i32,
    label_gap: i32,
    bus_gap: i32,
    #[allow(dead_code)]
    link_h: i32,
    spine_offset: i32,
    branch_indent: i32,
    branch_radius: i32,
    alt_spacing: i32,
    row_gap: i32,
    letters_gap: i32,
    ul_gap: i32,
    ul_h: i32,
    cursor_inset: i32,
    /// 词块 / 字母行底板的圆角半径（物理 px，供 fill_round 的直径语义乘 2）。
    chip_radius: i32,
    /// 备选格圆角半径（星语 AddAlternatives 固定 5 点）。
    alt_radius: i32,
}

impl NovaMetrics {
    #[allow(dead_code)]
    fn new(font_size: i32, s: i32) -> Self {
        Self::new_for(font_size, s, &CandTheme::default())
    }

    fn new_for(font_size: i32, s: i32, theme: &CandTheme) -> Self {
        let mut t = theme.clone();
        t.sanitize_nova_style();
        let body_l = nova_body_logical_for(font_size, &t);
        let pt = |v: f32| px((v * 4.0 / 3.0).round() as i32, s);
        Self {
            edge: pt(t.nova_edge),
            chip_pad: pt(t.nova_chip_padding),
            col_gap: pt(t.nova_column_gap),
            chip_h: px((body_l as f32 * t.nova_chip_height).ceil() as i32, s),
            row_h: px((body_l as f32 * t.nova_row_height).ceil() as i32, s),
            share_h: pt(13.0),
            alt_indent: pt(16.0),
            alt_pad: pt(6.0),
            label_gap: pt(4.0),
            bus_gap: pt(5.0),
            link_h: pt(3.0),
            spine_offset: pt(10.0),
            branch_indent: pt(6.0),
            branch_radius: pt(4.0),
            alt_spacing: pt(3.0),
            row_gap: pt(8.0),
            letters_gap: pt(6.0),
            ul_gap: pt(5.0),
            ul_h: pt(2.0),
            cursor_inset: pt(3.0),
            chip_radius: pt(t.nova_chip_radius),
            alt_radius: pt(5.0),
        }
    }
}

/// 候选栏字体组合。服务用自己已有的字体句柄填充；宿主内候选窗用 `build` 创建。
#[derive(Clone, Copy, Debug, Default)]
pub struct CandFonts {
    pub pinyin: Hfont,
    pub small: Hfont,
    pub small_b: Hfont,
    pub num: Hfont,
    pub cand: Hfont,
    pub icon: Hfont,
    pub arrow: Hfont,
    pub nova_body: Hfont,
    pub nova_letter: Hfont,
    pub nova_label: Hfont,
    pub nova_share: Hfont,
    /// share 文字画到透明分层位图时用的灰度抗锯齿字体（不产生 ClearType 次像素彩边）。
    pub nova_share_mask: Hfont,
}

impl CandFonts {
    pub fn font(&self, kind: FontKind) -> Hfont {
        match kind {
            FontKind::Pinyin => self.pinyin,
            FontKind::Small => self.small,
            FontKind::SmallB => self.small_b,
            FontKind::Num => self.num,
            FontKind::Cand => self.cand,
            FontKind::Icon => self.icon,
            FontKind::Arrow => self.arrow,
            FontKind::NovaBody => self.nova_body,
            FontKind::NovaLetter => self.nova_letter,
            FontKind::NovaLabel => self.nova_label,
            FontKind::NovaShare => self.nova_share,
        }
    }

    /// 按外观设置 + DPI 比例创建整套物理像素字体（空串族名回落微软雅黑 UI）。
    /// 星语主题 `font/mono`：字母行与备选编号用系统等宽字体，保证每格等宽、音节间
    /// 只留半个字宽（比例字体的 `i`/`m` 宽窄不一，会让编码间距忽宽忽窄、与词块对不上）。
    pub unsafe fn build(app: &OverlayAppearance, scale: i32) -> Self {
        let a = normalize_app(app);
        let (nb, nl, nlab, nsh) = nova_font_sizes_for(a.font_size, &app.theme);
        Self {
            pinyin: make_font(&a.font_family, false, px(a.preedit_font_size, scale)),
            small: make_font(&a.font_family, false, px(12, scale)),
            small_b: make_font(&a.font_family, true, px(12, scale)),
            num: make_font(&a.font_family, false, px(13, scale)),
            cand: make_font(&a.font_family, false, px(a.font_size, scale)),
            icon: make_font("Segoe MDL2 Assets", false, px(12, scale)),
            arrow: make_font("Segoe UI Symbol", false, px(10, scale)),
            nova_body: make_font(&a.font_family, false, px(nb, scale)),
            nova_letter: make_font(NOVA_MONO_FAMILY, false, px(nl, scale)),
            nova_label: make_font(NOVA_MONO_FAMILY, false, px(nlab, scale)),
            // 星语 `NOVA_FONT_SHARE` 是等宽数字（主题 `font/mono`，缺省系统等宽数字）。
            nova_share: make_font(NOVA_MONO_FAMILY, false, px(nsh, scale)),
            nova_share_mask: make_font_quality(NOVA_MONO_FAMILY, false, px(nsh, scale), 4),
        }
    }

    pub unsafe fn delete(&self) {
        for h in [
            self.pinyin,
            self.small,
            self.small_b,
            self.num,
            self.cand,
            self.icon,
            self.arrow,
            self.nova_body,
            self.nova_letter,
            self.nova_label,
            self.nova_share,
            self.nova_share_mask,
        ] {
            if h != 0 {
                DeleteObject(h);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 布局
// ---------------------------------------------------------------------------

/// 星语整句面板的独立布局，照搬 nova-ui/src/layout.cc 的 `AddLetters` +
/// `AddTree`(`AddTier`/`AddChip`/`AddAlternatives`)：
/// - `upward=false`（面板在光标下方）：字母行 → 词块 chip 行 → 分支备选格；
/// - `upward=true`（面板在光标上方，字母行贴着光标）：分支备选格 → 词块 chip 行 → 字母行。
///   tier 内部上下翻转：chip 在 tier 底部、share 在 chip 上方、备选 1 在最上面。
/// 返回同型 `CandLayout`，调用方无需感知两套布局差异。
fn layout_nova_panel<F: Fn(FontKind, &str) -> i32>(
    panel: &NovaPanelView,
    s: i32,
    max_w_raw: i32,
    font_size: i32,
    upward: bool,
    theme: &CandTheme,
    measure: &F,
) -> CandLayout {
    // 与 layout.cc MakeStyle / 常量表一致：字号与形状取自主题（星语 theme.cc 字段）。
    let m = NovaMetrics::new_for(font_size, s, theme);
    let edge = m.edge;
    let chip_pad = m.chip_pad;
    let col_gap = m.col_gap;
    let chip_h = m.chip_h;
    let share_h = m.share_h;
    let row_h = m.row_h;
    let alt_indent = m.alt_indent;
    let alt_pad = m.alt_pad;
    let bus_gap = m.bus_gap;
    let max_w = max_w_raw.max(px(160, s)).min(px(980, s));

    let mk = |l: i32, t: i32, r: i32, b: i32, kind: SpotKind| CandSpot {
        kind,
        rect: PRect::new(l, t, r, b),
    };
    let mut spots: Vec<CandSpot> = Vec::new();

    // 词块 chip 下方的 share 仍占一行（show_share/share_row 保持）。
    // 展开备选格的 share 改为画在文字同一行的右侧，不再单独占一行，
    // 因此备选行高只需 row_h + 一点间距，整列缩短近一半。
    let show_share = panel.chips.iter().any(|c| c.has_share);
    let share_row = if show_share { share_h } else { 0 };
    let alt_row_h = row_h + m.alt_spacing;

    let mut y = edge;
    let mut content_right = 0;

    // ---- 字母行几何（AddLetters）：等宽网格 + 音节间半字宽空隙 ----
    // 先只算相对位置，等确定字母行在树上方（downward）还是下方（upward）后再落到 spots。
    let mut letter_items: Vec<(usize, i32, i32, usize)> = Vec::new();
    let mut letter_rows: usize = 0;
    if !panel.letters.is_empty() {
        let cell_w = measure(FontKind::NovaLetter, "m").max(px(8, s));
        let gap = (cell_w + 1) / 2; // ceil(width/2)
        let limit = (max_w - edge * 2 - chip_pad * 2).max(cell_w * 4);
        let mut x = edge + chip_pad;
        let mut row = 0usize;
        let mut max_row_right = x;
        for (idx, letter) in panel.letters.iter().enumerate() {
            let need = cell_w + if idx > 0 && letter.syllable_start { gap } else { 0 };
            if idx > 0 && x + need > edge + chip_pad + limit {
                row += 1;
                x = edge + chip_pad;
            } else if idx > 0 && letter.syllable_start {
                x += gap;
            }
            letter_items.push((idx, x, x + cell_w, row));
            x += cell_w;
            max_row_right = max_row_right.max(x);
        }
        letter_rows = row + 1;
        content_right = content_right.max(max_row_right + chip_pad);
    }
    let letter_total_h = letter_rows as i32 * row_h;
    let place_letters = |base_y: i32, spots: &mut Vec<CandSpot>| {
        for &(idx, l, r, row) in &letter_items {
            let top = base_y + row as i32 * row_h;
            spots.push(mk(l, top, r, top + row_h, SpotKind::NovaLetter(idx)));
        }
    };

    // ---- 词块 chip 行（AddTree + AddTier + AddChip） ----
    let chip_limit = max_w - edge * 2;
    let mut rows: Vec<Vec<(usize, i32, i32)>> = Vec::new();
    let mut cur: Vec<(usize, i32, i32)> = Vec::new();
    let mut cx = edge;
    for (idx, chip) in panel.chips.iter().enumerate() {
        let cw = measure(FontKind::NovaBody, &chip.text) + chip_pad * 2;
        if !cur.is_empty() && (cx - edge) + cw > chip_limit {
            rows.push(std::mem::take(&mut cur));
            cx = edge;
        }
        cur.push((idx, cx, cx + cw));
        cx += cw + col_gap;
    }
    if !cur.is_empty() {
        rows.push(cur);
    }

    let choices_chip = panel.choices_chip.filter(|i| *i < panel.chips.len());
    // 百分比文本宽度：share 画在备选格同一行右侧，需要给最宽的「100%」留位。
    let share_text_w = measure(FontKind::NovaShare, "100%");
    let choice_w = {
        // layout.cc MakeAlt：width = kAltPadding*2 + ceil(label_width) + kLabelGap + ceil(text_width)
        // 右侧 share 额外占 label_gap + share_text_w（仅该格带 share 时）。
        let mut w = 0;
        for (ci, ch) in panel.choices.iter().enumerate() {
            let label = format!("{}", ci + 1);
            let share_w = if ch.has_share { m.label_gap + share_text_w } else { 0 };
            let cell = alt_pad * 2
                + measure(FontKind::NovaLabel, &label)
                + m.label_gap
                + measure(FontKind::NovaBody, &ch.text)
                + share_w;
            w = w.max(cell);
        }
        w
    };

    if upward {
        // ---- 向上生长：先 AddTree 再 AddLetters；tier 内部上下翻转 ----
        for (ri, row) in rows.iter().enumerate() {
            let shows_choices = choices_chip
                .is_some_and(|ci| row.iter().any(|(idx, _, _)| *idx == ci));
            let depth = if shows_choices { panel.choices.len() } else { 0 };
            let alts_height = if depth > 0 {
                bus_gap + depth as i32 * alt_row_h
            } else {
                0
            };
            let tier_top = y;
            let tier_h = chip_h + share_row + alts_height;
            // tier.Y(0) = tier_top + tier_h：chip 占 tier 最底部，share 在其上方。
            let chip_top = tier_top + tier_h - chip_h;
            for &(idx, l, r) in row {
                spots.push(mk(l, chip_top, r, chip_top + chip_h, SpotKind::NovaChip(idx)));
                content_right = content_right.max(r);
            }
            if shows_choices && depth > 0 {
                let anchor_left = choices_chip
                    .and_then(|ci| row.iter().find(|(idx, _, _)| *idx == ci).map(|(_, l, _)| *l))
                    .unwrap_or(edge);
                let cell_x = (anchor_left + alt_indent).min((max_w - edge - choice_w).max(edge));
                let first_row = chip_h + share_row + bus_gap;
                for ci in 0..depth {
                    // layout.cc slot(row) = upward ? depth - 1 - row : row：1 在最上面。
                    let distance = first_row + (depth - 1 - ci) as i32 * alt_row_h;
                    let ct = tier_top + tier_h - distance - row_h;
                    let rc = PRect::new(cell_x, ct, (cell_x + choice_w).min(max_w - edge), ct + row_h);
                    spots.push(mk(rc.left, rc.top, rc.right, rc.bottom, SpotKind::NovaChoice(ci)));
                    content_right = content_right.max(rc.right);
                }
            }
            y = tier_top + tier_h;
            if ri + 1 < rows.len() {
                y += m.row_gap; // layout.cc: 多 tier 之间 bottom_ += 8
            }
        }
        if !letter_items.is_empty() {
            y += m.letters_gap; // layout.cc: AddLetters 前 upward_ 时 bottom_ += 6
            place_letters(y, &mut spots);
            y += letter_total_h;
        }
    } else {
        // ---- 向下生长：先 AddLetters 再 AddTree ----
        if !letter_items.is_empty() {
            place_letters(y, &mut spots);
            y += letter_total_h;
            y += m.letters_gap; // layout.cc: AddLetters 后 !upward_ 时 bottom_ += 6
        }
        for (ri, row) in rows.iter().enumerate() {
            let shows_choices = choices_chip
                .is_some_and(|ci| row.iter().any(|(idx, _, _)| *idx == ci));
            let depth = if shows_choices { panel.choices.len() } else { 0 };
            let alts_height = if depth > 0 {
                bus_gap + depth as i32 * alt_row_h
            } else {
                0
            };
            let tier_top = y;
            let tier_h = chip_h + share_row + alts_height;
            for &(idx, l, r) in row {
                spots.push(mk(l, tier_top, r, tier_top + chip_h, SpotKind::NovaChip(idx)));
                content_right = content_right.max(r);
            }
            if shows_choices && depth > 0 {
                let anchor_left = choices_chip
                    .and_then(|ci| row.iter().find(|(idx, _, _)| *idx == ci).map(|(_, l, _)| *l))
                    .unwrap_or(edge);
                let cell_x = (anchor_left + alt_indent).min((max_w - edge - choice_w).max(edge));
                let first_row = chip_h + share_row + bus_gap;
                for ci in 0..depth {
                    let ct = tier_top + first_row + ci as i32 * alt_row_h;
                    let rc = PRect::new(cell_x, ct, (cell_x + choice_w).min(max_w - edge), ct + row_h);
                    spots.push(mk(rc.left, rc.top, rc.right, rc.bottom, SpotKind::NovaChoice(ci)));
                    content_right = content_right.max(rc.right);
                }
            }
            y = tier_top + tier_h;
            if ri + 1 < rows.len() {
                y += m.row_gap;
            }
        }
    }

    let w = (content_right + edge).max(px(96, s)).min(max_w);
    CandLayout {
        w,
        h: y + edge,
        geom: rows_normal(&m),
        spots,
    }
}

/// 整句面板用的最小行几何（绘制端读它做间距基准）。
fn rows_normal(m: &NovaMetrics) -> RowGeom {
    RowGeom {
        r1_t: m.edge,
        r1_b: m.edge + m.row_h,
        r2_t: m.edge + m.row_h + m.letters_gap,
        r2_b: m.edge + m.row_h * 2 + m.letters_gap,
        div_y: 0,
        r3_t: 0,
        row_h: m.row_h,
        row_pitch: m.row_h,
        total_h: 0,
    }
}

/// 唯一的候选栏布局算法：给定视图、DPI 比例、屏幕可用宽度和文本测量函数，
/// 返回窗口尺寸、行几何和全部热区（物理像素）。
pub fn layout_cand<F: Fn(FontKind, &str) -> i32>(
    view: &CandView,
    scale: i32,
    max_w_raw: i32,
    measure: &F,
) -> CandLayout {
    let s = scale.max(1);
    let app = normalize_app(&view.appearance);
    let vertical = app.vertical;
    let geo = rows(&app, s);
    let max_w = max_w_raw
        .max(px(CAND_MIN_SCREEN_W, s))
        .min(px(CAND_MAX_W, s))
        .max(px(C_BASE_W, s).min(max_w_raw.max(px(CAND_MIN_SCREEN_W, s))));

    let mk = |l: i32, t: i32, r: i32, b: i32, kind: SpotKind| CandSpot {
        kind,
        rect: PRect::new(l, t, r, b),
    };

    // 星语整句面板：独立于普通候选列表的显示模式，命中即整窗改画词块树。
    if let Some(panel) = &view.nova_panel {
        return layout_nova_panel(
            panel,
            s,
            max_w,
            view.appearance.font_size,
            view.upward,
            &app.theme,
            measure,
        );
    }

    if let Some(g) = &view.ghost {
        let tw = measure(FontKind::Cand, &ghost_label(g)).min(max_w - px(140, s));
        let hint_w = measure(FontKind::Small, "Tab 采纳");
        let w = (px(16, s) + tw + px(24, s) + hint_w + px(16, s))
            .clamp(px(260, s).min(max_w), max_w);
        let spots = vec![mk(
            px(4, s),
            px(4, s),
            w - px(4, s),
            px(C_GHOST_H, s) - px(4, s),
            SpotKind::AcceptGhost,
        )];
        return CandLayout {
            w,
            h: px(C_GHOST_H, s),
            geom: geo,
            spots,
        };
    }

    // 星语快速替换列：点词块后临时占用候选窗，数字键或再次点击即替换。
    if let Some(alt) = &view.alt {
        let row_h = px(24, s);
        let title_w = measure(FontKind::SmallB, &alt.title);
        let mut item_w = 0;
        for (idx, item) in alt.items.iter().enumerate() {
            item_w = item_w.max(measure(FontKind::Cand, &alt_line(idx, item)));
        }
        let w = (title_w.max(item_w) + px(36, s))
            .clamp(px(220, s).min(max_w), max_w);
        let h = px(12, s) + row_h * (alt.items.len().max(1) as i32 + 1);
        let mut spots = vec![mk(
            px(4, s),
            px(4, s),
            w - px(4, s),
            h - px(4, s),
            SpotKind::NovaAlt(usize::MAX),
        )];
        for (idx, item) in alt.items.iter().enumerate() {
            let top = px(12, s) + row_h * (idx as i32 + 1);
            let lw = measure(FontKind::Cand, &alt_line(idx, item)).min(w - px(24, s));
            spots.push(mk(
                px(10, s),
                top,
                px(10, s) + lw + px(8, s),
                top + row_h,
                SpotKind::NovaAlt(idx),
            ));
        }
        return CandLayout { w, h, geom: geo, spots };
    }

    let sep_w = measure(FontKind::Pinyin, "'");

    // 第 1 行：拼音音节（紧凑排布，音节之间用 `'` 分隔，尽量一行显示完整编码）
    let mut syl_rects: Vec<(usize, i32, i32)> = Vec::new();
    let mut x = px(8, s);
    for (idx, syl) in view.syllables.iter().enumerate() {
        if !app.show_preedit {
            break;
        }
        let text_w = measure(FontKind::Pinyin, &syl.text);
        let sw = text_w + px(2, s);
        if x + sw > max_w - px(10, s) {
            break;
        }
        syl_rects.push((idx, x, x + sw));
        x += sw + sep_w + px(2, s);
    }
    let mut syl_end = syl_rects.last().map(|r| r.2).unwrap_or(px(8, s));

    // 第 2 行：整句预览
    let mut sx = px(8, s) + px(12, s);
    let mut row2_need = 0;
    if let Some(sent) = &view.sentence {
        let label_w = measure(FontKind::SmallB, "整句");
        sx += label_w + px(10, s);
        for (part, pinned) in &sent.parts {
            if part.is_empty() {
                continue;
            }
            sx += measure(FontKind::Num, part) + if *pinned { px(10, s) } else { 0 };
        }
        let hint_w = if sent.selected {
            measure(FontKind::Small, "空格上屏") + px(18, s)
        } else if sent.active_syllable {
            measure(FontKind::Small, "↑ 整句") + px(18, s)
        } else {
            0
        };
        row2_need = sx + hint_w + px(8, s) + px(8, s);
    }

    let push_common = |spots: &mut Vec<CandSpot>,
                       syl_rects: &[(usize, i32, i32)],
                       syl_end: i32,
                       w: i32| {
        for &(idx, l, r) in syl_rects {
            spots.push(mk(l, geo.r1_t, r, geo.r1_b, SpotKind::PinyinSyllable(idx)));
        }
        let end_r = (syl_end + px(40, s)).min(w - px(8, s));
        if end_r > syl_end {
            spots.push(mk(
                syl_end,
                geo.r1_t,
                end_r,
                geo.r1_b,
                SpotKind::PinyinEnd,
            ));
        }
        if view.sentence.is_some() {
            spots.push(mk(
                px(8, s),
                geo.r2_t,
                w - px(8, s),
                geo.r2_b,
                SpotKind::Sentence,
            ));
        }
    };

    if vertical {
        let mut cand_need = 0;
        for cand in &view.candidates {
            let hint_extra = cand
                .hint
                .as_deref()
                .map(|h| px(5, s) + measure(FontKind::Small, h))
                .unwrap_or(0);
            // 这里必须与 paint_cand 的竖排候选几何严格对齐，否则窗口比绘制所需窄，
            // DT_END_ELLIPSIS 会把完整候选画成「真机体验需要...」。
            //
            // paint_cand 中竖排候选的实际横向开销：
            //   rc.left = 8s, rc.right = w - 8s
            //   序号文本  = 16s + num_w + 2s
            //   候选文本左 = rc.left + 16s + num_w + 12s = 36s + num_w
            //   候选文本右 = rc.right - 10s = w - 18s
            //   注音起点   = 候选文本左 + cw_txt + 5s，终点同为 w - 18s
            // 因此 w >= 54s + num_w + cw_txt + (5s + hint_w)，再加 8s 余量。
            // 旧公式只算 12s + 34s + 12s = 58s，漏掉 num_w，是候选被省略号截断的根因。
            let num_w = measure(FontKind::Num, &format!("{}", cand.num));
            cand_need = cand_need.max(
                px(62, s)
                    + num_w
                    + measure(FontKind::Cand, &cand.text)
                    + hint_extra,
            );
        }
        let mut pinyin_need = px(10, s);
        let mut acc = px(8, s);
        for syl in &view.syllables {
            let sw = measure(FontKind::Pinyin, &syl.text) + px(2, s);
            acc += sw + sep_w + px(2, s);
            pinyin_need = pinyin_need.max(acc + px(10, s));
        }
        let v_max = max_w;
        let v_min = px(V_CAND_MIN_W, s).min(v_max);
        let w = cand_need.max(pinyin_need).clamp(v_min, v_max.max(v_min));
        let rows_n = view.candidates.len().max(1) as i32;
        let h = geo.r3_t + rows_n * geo.row_pitch + px(V_FOOTER_H, s) + px(8, s);

        // 按收窄后的实际宽度重排音节
        syl_rects.clear();
        let mut x2 = px(8, s);
        for (idx, syl) in view.syllables.iter().enumerate() {
            if !app.show_preedit {
                break;
            }
            let sw = measure(FontKind::Pinyin, &syl.text) + px(2, s);
            if x2 + sw > w - px(10, s) {
                break;
            }
            syl_rects.push((idx, x2, x2 + sw));
            x2 += sw + sep_w + px(2, s);
        }
        syl_end = syl_rects.last().map(|r| r.2).unwrap_or(px(8, s));

        // 词块热区必须先于整行候选热区入列：命中检测取第一个匹配项。
        let mut block_spots: Vec<(usize, usize, i32, i32)> = Vec::new();
        for (idx, cand) in view.candidates.iter().enumerate() {
            let num_w = measure(FontKind::Num, &format!("{}", cand.num));
            let mut bx = px(36, s) + num_w;
            let limit = w - px(18, s);
            for (bi, block) in cand.blocks.iter().enumerate() {
                let bw = measure(FontKind::Cand, &block.text);
                if bx >= limit {
                    break;
                }
                block_spots.push((idx, bi, bx, (bx + bw).min(limit)));
                bx += bw;
            }
        }

        let mut spots = Vec::new();
        push_common(&mut spots, &syl_rects, syl_end, w);
        for (idx, bi, l, r) in block_spots {
            let top = geo.r3_t + idx as i32 * geo.row_pitch;
            spots.push(mk(
                l,
                top + px(2, s),
                r,
                top + geo.row_h - px(6, s),
                SpotKind::NovaBlock(idx, bi),
            ));
        }
        for idx in 0..view.candidates.len() {
            let top = geo.r3_t + idx as i32 * geo.row_pitch;
            spots.push(mk(
                px(8, s),
                top,
                w - px(8, s),
                top + geo.row_h - px(4, s),
                SpotKind::Candidate(idx),
            ));
        }
        let footer_y = geo.r3_t + rows_n * geo.row_pitch + px(2, s);
        let ax = w - px(8, s) - 2 * px(C_ARROW_W, s);
        spots.push(mk(
            ax,
            footer_y,
            ax + px(C_ARROW_W, s),
            footer_y + px(V_FOOTER_H, s) - px(8, s),
            SpotKind::PrevPage,
        ));
        spots.push(mk(
            ax + px(C_ARROW_W, s),
            footer_y,
            ax + 2 * px(C_ARROW_W, s),
            footer_y + px(V_FOOTER_H, s) - px(8, s),
            SpotKind::NextPage,
        ));
        return CandLayout { w, h, geom: geo, spots };
    }

    // 横排候选
    let arrows_w = 2 * px(C_ARROW_W, s) + px(6, s);
    let mut items: Vec<(usize, i32, i32)> = Vec::new();
    let mut block_spots: Vec<(usize, usize, i32, i32)> = Vec::new();
    let mut cx = px(8, s);
    for (idx, cand) in view.candidates.iter().enumerate() {
        let num_w = measure(FontKind::Num, &format!("{}", cand.num));
        let fixed = px(14, s) + num_w + px(6, s) + px(12, s);
        let remain = max_w - px(8, s) - arrows_w - px(4, s) - cx - fixed;
        if remain < px(36, s) {
            break;
        }
        let hint_extra = cand
            .hint
            .as_deref()
            .map(|h| px(5, s) + measure(FontKind::Small, h))
            .unwrap_or(0);
        let tw = (measure(FontKind::Cand, &cand.text) + hint_extra).min(remain);
        let iw = fixed + tw;
        let text_l = cx + px(14, s) + num_w + px(6, s);
        let mut bx = text_l;
        let limit = cx + iw - hint_extra;
        for (bi, block) in cand.blocks.iter().enumerate() {
            let bw = measure(FontKind::Cand, &block.text);
            if bx >= limit {
                break;
            }
            block_spots.push((idx, bi, bx, (bx + bw).min(limit)));
            bx += bw;
        }
        items.push((idx, cx, cx + iw));
        cx += iw + px(2, s);
    }
    let row3_need = cx + px(4, s) + arrows_w + px(8, s);
    let row1_need = if app.show_preedit {
        syl_end + px(10, s)
    } else {
        0
    };
    let w = px(C_BASE_W, s)
        .max(row1_need)
        .max(row2_need)
        .max(row3_need)
        .min(max_w);

    let mut spots = Vec::new();
    push_common(&mut spots, &syl_rects, syl_end, w);
    for (idx, bi, l, r) in block_spots {
        spots.push(mk(
            l,
            geo.r3_t + px(2, s),
            r,
            geo.r3_t + geo.row_h - px(2, s),
            SpotKind::NovaBlock(idx, bi),
        ));
    }
    for (idx, l, r) in items {
        spots.push(mk(l, geo.r3_t, r, geo.r3_t + geo.row_h, SpotKind::Candidate(idx)));
    }
    let ax = w - px(8, s) - 2 * px(C_ARROW_W, s);
    spots.push(mk(
        ax,
        geo.r3_t + px(4, s),
        ax + px(C_ARROW_W, s),
        geo.r3_t + geo.row_h - px(4, s),
        SpotKind::PrevPage,
    ));
    spots.push(mk(
        ax + px(C_ARROW_W, s),
        geo.r3_t + px(4, s),
        ax + 2 * px(C_ARROW_W, s),
        geo.r3_t + geo.row_h - px(4, s),
        SpotKind::NextPage,
    ));
    CandLayout {
        w,
        h: geo.total_h,
        geom: geo,
        spots,
    }
}

/// AI 续写提示的完整展示文本。
pub fn ghost_label(ghost: &str) -> String {
    format!("✨ AI 续写：{}", ghost)
}

// ---------------------------------------------------------------------------
// GDI / GDI+ 绘制
// ---------------------------------------------------------------------------

#[repr(C)]
struct LogFontW {
    height: i32,
    width: i32,
    escapement: i32,
    orientation: i32,
    weight: i32,
    italic: u8,
    underline: u8,
    strike_out: u8,
    charset: u8,
    out_precision: u8,
    clip_precision: u8,
    quality: u8,
    pitch_and_family: u8,
    face_name: [u16; 32],
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateFontIndirectW(lplf: *const LogFontW) -> Hfont;
    fn DeleteObject(obj: isize) -> i32;
    fn CreateCompatibleDC(hdc: isize) -> Hdc;
    fn DeleteDC(hdc: Hdc) -> i32;
    fn SelectObject(hdc: Hdc, obj: isize) -> isize;
    fn CreateSolidBrush(color: u32) -> isize;
    fn CreatePen(style: i32, width: i32, color: u32) -> isize;
    fn SetTextColor(hdc: Hdc, color: u32) -> u32;
    fn SetBkMode(hdc: Hdc, mode: i32) -> i32;
    fn FillRect(hdc: Hdc, rect: *const PRect, brush: isize) -> i32;
    fn DrawTextW(
        hdc: Hdc,
        text: *const u16,
        len: i32,
        rect: *mut PRect,
        flags: u32,
    ) -> i32;
    fn GetTextExtentPoint32W(hdc: Hdc, text: *const u16, len: i32, size: *mut Size) -> i32;
    fn RoundRect(hdc: Hdc, l: i32, t: i32, r: i32, b: i32, w: i32, h: i32) -> i32;
    fn Ellipse(hdc: Hdc, l: i32, t: i32, r: i32, b: i32) -> i32;
    fn CreateDIBSection(
        hdc: Hdc,
        bmi: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: isize,
        offset: u32,
    ) -> isize;
    fn GdiFlush() -> i32;
    fn SetViewportOrgEx(hdc: Hdc, x: i32, y: i32, old: *mut PointI) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn UpdateLayeredWindow(
        hwnd: isize,
        hdc_dst: Hdc,
        ppt_dst: *const PointI,
        psize: *const SizeI,
        hdc_src: Hdc,
        ppt_src: *const PointI,
        cr_key: u32,
        pblend: *const BlendFunction,
        dw_flags: u32,
    ) -> i32;
    // 用 32 位版本：x86 的 user32 不导出 *LongPtrW（它只是头文件宏）。
    fn GetWindowLongW(hwnd: isize, index: i32) -> i32;
    fn SetWindowLongW(hwnd: isize, index: i32, value: i32) -> i32;
    fn SetWindowPos(
        hwnd: isize,
        after: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PointI {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SizeI {
    cx: i32,
    cy: i32,
}

#[repr(C)]
struct BlendFunction {
    blend_op: u8,
    blend_flags: u8,
    source_constant_alpha: u8,
    alpha_format: u8,
}

#[repr(C)]
struct BitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    bmi_header: BitmapInfoHeader,
    bmi_colors: [u32; 1],
}

const GWL_EXSTYLE: i32 = -20;
const WS_EX_LAYERED: i32 = 0x0008_0000;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_FRAMECHANGED: u32 = 0x0020;
const ULW_ALPHA: u32 = 0x02;

/// 给窗口加/去 `WS_EX_LAYERED`。整句面板用逐像素 alpha 分层窗口（透明底），
/// 普通候选栏仍是原来的 GDI 窗口，切回时要去掉这个样式。
pub unsafe fn set_window_layered(hwnd: isize, on: bool) {
    if hwnd == 0 {
        return;
    }
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
    let want = if on {
        ex | WS_EX_LAYERED
    } else {
        ex & !WS_EX_LAYERED
    };
    if want != ex {
        SetWindowLongW(hwnd, GWL_EXSTYLE, want);
        SetWindowPos(
            hwnd,
            0,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// 把整句面板以逐像素 alpha 的分层窗口呈到屏幕：透明底，只有字母行、词块 chip、
/// 备选格这些元素可见（对齐星语 `card_ = false`：整句面板没有整窗卡片底）。
///
/// GDI/GDI+ 画到 32 位 DIB 时不会写 alpha，这里约定「纯黑 = 透明」：
/// 先把 DIB 清黑，画完再把非黑像素标成不透明（`nova_focus_text` 已避开纯黑）。
/// 返回 false 表示创建 DIB/提交失败，调用方应退回普通绘制。
pub unsafe fn present_cand_layered(
    hwnd: isize,
    screen_pos: (i32, i32),
    view: &CandView,
    layout: &CandLayout,
    fonts: &CandFonts,
    theme: &CandTheme,
    scale: i32,
    opacity_percent: i32,
) -> bool {
    if hwnd == 0 {
        return false;
    }
    let w = layout.w.max(1);
    let h = layout.h.max(1);
    let bmi = BitmapInfo {
        bmi_header: BitmapInfoHeader {
            bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
            bi_width: w,
            bi_height: -h, // 负数 = top-down
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: 0, // BI_RGB
            bi_size_image: 0,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        },
        bmi_colors: [0],
    };
    let mut bits: *mut c_void = null_mut();
    let hbm = CreateDIBSection(0, &bmi, 0, &mut bits, 0, 0);
    if hbm == 0 || bits.is_null() {
        return false;
    }
    let mem_dc = CreateCompatibleDC(0);
    if mem_dc == 0 {
        DeleteObject(hbm);
        return false;
    }
    let old_bm = SelectObject(mem_dc, hbm);
    std::ptr::write_bytes(bits as *mut u8, 0, (w as usize) * (h as usize) * 4);
    // 让 paint_cand 里的文字 / 分支线可以直接把 premultiplied alpha 写进这块 DIB。
    LAYERED_BITS.with(|c| c.set(Some((bits as *mut u32, w, h))));
    paint_cand(mem_dc, view, layout, fonts, theme, scale, false);
    LAYERED_BITS.with(|c| c.set(None));
    GdiFlush();
    // 没有 alpha 的像素：纯黑 → alpha=0（透明），其余 → alpha=255（不透明，颜色保持）；
    // 已经由蒙版合成写入 alpha 的像素（share 文字 / 分支线）保持 premultiplied alpha 不动。
    let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (w as usize) * (h as usize));
    for px in pixels.iter_mut() {
        if (*px >> 24) == 0 {
            let rgb = *px & 0x00FF_FFFF;
            *px = if rgb == 0 { 0 } else { 0xFF00_0000 | rgb };
        }
    }
    let pt_dst = PointI {
        x: screen_pos.0,
        y: screen_pos.1,
    };
    let size = SizeI { cx: w, cy: h };
    let pt_src = PointI { x: 0, y: 0 };
    let alpha = ((opacity_percent.clamp(0, 100) * 255) / 100) as u8;
    let blend = BlendFunction {
        blend_op: 0,   // AC_SRC_OVER
        blend_flags: 0,
        source_constant_alpha: alpha,
        alpha_format: 1, // AC_SRC_ALPHA
    };
    let ok = UpdateLayeredWindow(
        hwnd, 0, &pt_dst, &size, mem_dc, &pt_src, 0, &blend, ULW_ALPHA,
    ) != 0;
    SelectObject(mem_dc, old_bm);
    DeleteObject(hbm);
    DeleteDC(mem_dc);
    ok
}

const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWA_BORDER_COLOR: u32 = 34;
const DWMWCP_DONOTROUND: u32 = 1;
const DWMWCP_ROUND: u32 = 2;
const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;

/// 去掉/恢复窗口的 DWM 圆角与 1px 描边。
///
/// 整句面板是逐像素 alpha 的透明浮层，但 DWM 仍会给顶层窗口画圆角描边
/// （`enable_win11_round_corners` 设的浅灰边框），在透明面板外看起来就是
/// 一圈多余的外边框。切到整句面板时设为「不圆角 + 无边框」，切回传统候选栏
/// 再恢复（`restore_border` 传原来的边框色，传 0xFFFF_FFFF 表示系统默认）。
pub unsafe fn set_window_plain_frame(hwnd: isize, plain: bool, restore_border: u32) {
    if hwnd == 0 {
        return;
    }
    type DwmSetAttrFn = unsafe extern "system" fn(isize, u32, *const c_void, u32) -> i32;
    static DWM_SET_ATTR: OnceLock<Option<DwmSetAttrFn>> = OnceLock::new();
    let func = *DWM_SET_ATTR.get_or_init(|| {
        let dll = wide_nul("dwmapi.dll");
        let h = LoadLibraryW(dll.as_ptr());
        if h == 0 {
            return None;
        }
        gp_sym::<DwmSetAttrFn>(h, "DwmSetWindowAttribute")
    });
    let Some(func) = func else {
        return;
    };
    let corner: u32 = if plain {
        DWMWCP_DONOTROUND
    } else if restore_border == 0xFFFF_FFFF {
        0 // DWMWCP_DEFAULT：恢复系统默认（宿主内候选窗原本没设过圆角）
    } else {
        DWMWCP_ROUND
    };
    let border: u32 = if plain { DWMWA_COLOR_NONE } else { restore_border };
    let _ = func(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &corner as *const u32 as *const c_void,
        std::mem::size_of::<u32>() as u32,
    );
    let _ = func(
        hwnd,
        DWMWA_BORDER_COLOR,
        &border as *const u32 as *const c_void,
        std::mem::size_of::<u32>() as u32,
    );
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Size {
    cx: i32,
    cy: i32,
}

#[inline]
fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn make_font(family: &str, bold: bool, height_px: i32) -> Hfont {
    make_font_quality(family, bold, height_px, 5)
}

/// `quality`: 5 = CLEARTYPE_QUALITY，4 = ANTIALIASED_QUALITY（灰度抗锯齿）。
unsafe fn make_font_quality(family: &str, bold: bool, height_px: i32, quality: u8) -> Hfont {
    let mut lf: LogFontW = zeroed();
    lf.height = -height_px.max(1);
    lf.weight = if bold { 700 } else { 400 };
    lf.charset = 1; // DEFAULT_CHARSET
    lf.quality = quality;
    let face = wide_nul(family);
    for (dst, src) in lf.face_name.iter_mut().zip(face.iter()) {
        *dst = *src;
    }
    CreateFontIndirectW(&lf)
}

/// 用已选字体的 HDC 量文本宽度；失败时返回 0。
///
/// 必须用 `DrawTextW(DT_CALCRECT)` 而不是 `GetTextExtentPoint32W`：布局阶段据此
/// 决定窗口宽度，绘制阶段用同一个 `DrawTextW` 画字。两套 GDI 度量在 ClearType /
/// 高 DPI 下相差几像素时，`DT_END_ELLIPSIS` 就会把本该放得下的候选画成 `...`。
pub unsafe fn measure_text(hdc: Hdc, font: Hfont, text: &str) -> i32 {
    if text.is_empty() || hdc == 0 || font == 0 {
        return 0;
    }
    let w: Vec<u16> = text.encode_utf16().collect();
    SelectObject(hdc, font);
    let mut rc = PRect::new(0, 0, 0, 0);
    if DrawTextW(
        hdc,
        w.as_ptr(),
        w.len() as i32,
        &mut rc,
        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
    ) != 0
    {
        return (rc.right - rc.left).max(0);
    }
    let mut sz: Size = zeroed();
    if GetTextExtentPoint32W(hdc, w.as_ptr(), w.len() as i32, &mut sz) != 0 {
        sz.cx
    } else {
        0
    }
}

/// 用一组字体创建临时测量 DC 并返回所有字体宽度测量闭包所需数据。
pub struct MeasureDc {
    pub dc: Hdc,
    old: isize,
}

impl MeasureDc {
    pub unsafe fn new(fonts: &CandFonts) -> Self {
        let dc = CreateCompatibleDC(0);
        let old = if dc != 0 {
            SelectObject(dc, fonts.pinyin)
        } else {
            0
        };
        Self { dc, old }
    }
    pub unsafe fn width(&self, fonts: &CandFonts, kind: FontKind, text: &str) -> i32 {
        measure_text(self.dc, fonts.font(kind), text)
    }
}

impl Drop for MeasureDc {
    fn drop(&mut self) {
        unsafe {
            if self.dc != 0 {
                SelectObject(self.dc, self.old);
                DeleteDC(self.dc);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// GDI+ 抗锯齿圆角/圆点（加载失败自动退回 GDI）
// ---------------------------------------------------------------------------

const GP_SMOOTHING_ANTIALIAS: i32 = 4;
const GP_PIXEL_OFFSET_HALF: i32 = 4;
const GP_UNIT_PIXEL: i32 = 2;
const GP_FILL_ALTERNATE: i32 = 0;

#[repr(C)]
struct GdiplusStartupInput {
    gdiplus_version: u32,
    debug_event_callback: *const c_void,
    debug_event_callback_user_data: *const c_void,
    suppress_background_thread: i32,
    suppress_external_codecs: i32,
}

struct GdiPlus {
    startup: unsafe extern "system" fn(*mut usize, *const GdiplusStartupInput, *mut c_void) -> i32,
    create_from_hdc: unsafe extern "system" fn(isize, *mut *mut c_void) -> i32,
    delete_graphics: unsafe extern "system" fn(*mut c_void) -> i32,
    set_smoothing_mode: unsafe extern "system" fn(*mut c_void, i32) -> i32,
    set_pixel_offset_mode: unsafe extern "system" fn(*mut c_void, i32) -> i32,
    create_path: unsafe extern "system" fn(i32, *mut *mut c_void) -> i32,
    start_figure: unsafe extern "system" fn(*mut c_void) -> i32,
    add_path_arc: unsafe extern "system" fn(*mut c_void, f32, f32, f32, f32, f32, f32) -> i32,
    add_path_line: unsafe extern "system" fn(*mut c_void, f32, f32, f32, f32) -> i32,
    add_path_bezier:
        unsafe extern "system" fn(*mut c_void, f32, f32, f32, f32, f32, f32, f32, f32) -> i32,
    close_path_figure: unsafe extern "system" fn(*mut c_void) -> i32,
    delete_path: unsafe extern "system" fn(*mut c_void) -> i32,
    create_solid_fill: unsafe extern "system" fn(u32, *mut *mut c_void) -> i32,
    delete_brush: unsafe extern "system" fn(*mut c_void) -> i32,
    fill_path: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> i32,
    create_pen: unsafe extern "system" fn(u32, f32, i32, *mut *mut c_void) -> i32,
    set_pen_line_join: unsafe extern "system" fn(*mut c_void, i32) -> i32,
    delete_pen: unsafe extern "system" fn(*mut c_void) -> i32,
    draw_path: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> i32,
    fill_ellipse: unsafe extern "system" fn(*mut c_void, *mut c_void, f32, f32, f32, f32) -> i32,
}

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> isize;
    fn GetProcAddress(module: isize, name: *const u8) -> *const c_void;
}

const fn gp_argb(c: u32) -> u32 {
    0xFF00_0000 | ((c & 0x0000_00FF) << 16) | (c & 0x0000_FF00) | ((c >> 16) & 0x0000_00FF)
}

unsafe fn gp_sym<T: Copy>(h: isize, name: &str) -> Option<T> {
    let mut bytes = name.as_bytes().to_vec();
    bytes.push(0);
    let p = GetProcAddress(h, bytes.as_ptr());
    if p.is_null() {
        None
    } else {
        Some(std::mem::transmute_copy(&p))
    }
}

fn gdiplus() -> Option<&'static GdiPlus> {
    static API: OnceLock<Option<GdiPlus>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let dll = wide_nul("gdiplus.dll");
        let h = LoadLibraryW(dll.as_ptr());
        if h == 0 {
            return None;
        }
        let api = GdiPlus {
            startup: gp_sym(h, "GdiplusStartup")?,
            create_from_hdc: gp_sym(h, "GdipCreateFromHDC")?,
            delete_graphics: gp_sym(h, "GdipDeleteGraphics")?,
            set_smoothing_mode: gp_sym(h, "GdipSetSmoothingMode")?,
            set_pixel_offset_mode: gp_sym(h, "GdipSetPixelOffsetMode")?,
            create_path: gp_sym(h, "GdipCreatePath")?,
            start_figure: gp_sym(h, "GdipStartFigure")?,
            add_path_arc: gp_sym(h, "GdipAddPathArc")?,
            add_path_line: gp_sym(h, "GdipAddPathLine")?,
            add_path_bezier: gp_sym(h, "GdipAddPathBezier")?,
            close_path_figure: gp_sym(h, "GdipClosePathFigure")?,
            delete_path: gp_sym(h, "GdipDeletePath")?,
            create_solid_fill: gp_sym(h, "GdipCreateSolidFill")?,
            delete_brush: gp_sym(h, "GdipDeleteBrush")?,
            fill_path: gp_sym(h, "GdipFillPath")?,
            create_pen: gp_sym(h, "GdipCreatePen1")?,
            set_pen_line_join: gp_sym(h, "GdipSetPenLineJoin")?,
            delete_pen: gp_sym(h, "GdipDeletePen")?,
            draw_path: gp_sym(h, "GdipDrawPath")?,
            fill_ellipse: gp_sym(h, "GdipFillEllipse")?,
        };
        let input = GdiplusStartupInput {
            gdiplus_version: 1,
            debug_event_callback: null(),
            debug_event_callback_user_data: null(),
            suppress_background_thread: 0,
            suppress_external_codecs: 0,
        };
        let mut token: usize = 0;
        if (api.startup)(&mut token, &input, null::<c_void>() as *mut c_void) != 0 {
            return None;
        }
        Some(api)
    })
    .as_ref()
}

unsafe fn gp_graphics(api: &GdiPlus, hdc: Hdc) -> Option<*mut c_void> {
    let mut g: *mut c_void = null::<c_void>() as *mut c_void;
    if (api.create_from_hdc)(hdc, &mut g) != 0 || g.is_null() {
        return None;
    }
    (api.set_smoothing_mode)(g, GP_SMOOTHING_ANTIALIAS);
    (api.set_pixel_offset_mode)(g, GP_PIXEL_OFFSET_HALF);
    Some(g)
}

unsafe fn gp_round_rect_path(
    api: &GdiPlus,
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    radius: f32,
) -> *mut c_void {
    let mut path: *mut c_void = null::<c_void>() as *mut c_void;
    if (api.create_path)(GP_FILL_ALTERNATE, &mut path) != 0 || path.is_null() {
        return null::<c_void>() as *mut c_void;
    }
    let w = r - l;
    let h = b - t;
    let mut rad = radius / 2.0;
    if rad > w / 2.0 {
        rad = w / 2.0;
    }
    if rad > h / 2.0 {
        rad = h / 2.0;
    }
    if rad <= 0.5 {
        (api.add_path_line)(path, l, t, r, t);
        (api.add_path_line)(path, r, t, r, b);
        (api.add_path_line)(path, r, b, l, b);
        (api.add_path_line)(path, l, b, l, t);
        (api.close_path_figure)(path);
        return path;
    }
    let d = rad * 2.0;
    (api.add_path_line)(path, l + rad, t, r - rad, t);
    (api.add_path_arc)(path, r - d, t, d, d, -90.0, 90.0);
    (api.add_path_line)(path, r, t + rad, r, b - rad);
    (api.add_path_arc)(path, r - d, b - d, d, d, 0.0, 90.0);
    (api.add_path_line)(path, r - rad, b, l + rad, b);
    (api.add_path_arc)(path, l, b - d, d, d, 90.0, 90.0);
    (api.add_path_line)(path, l, b - rad, l, t + rad);
    (api.add_path_arc)(path, l, t, d, d, 180.0, 90.0);
    (api.close_path_figure)(path);
    path
}

/// 抗锯齿圆角矩形（填充 + 可选 1px 描边）。`radius` 沿用 GDI RoundRect 的直径语义。
pub unsafe fn fill_round(
    hdc: Hdc,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    radius: i32,
    fill: u32,
    border: u32,
) {
    if r <= l || b <= t {
        return;
    }
    if let Some(api) = gdiplus() {
        if let Some(g) = gp_graphics(api, hdc) {
            let path =
                gp_round_rect_path(api, l as f32, t as f32, r as f32, b as f32, radius as f32);
            if !path.is_null() {
                let mut br: *mut c_void = null::<c_void>() as *mut c_void;
                if (api.create_solid_fill)(gp_argb(fill), &mut br) == 0 && !br.is_null() {
                    (api.fill_path)(g, br, path);
                    (api.delete_brush)(br);
                }
                if border != fill {
                    let mut pen: *mut c_void = null::<c_void>() as *mut c_void;
                    if (api.create_pen)(gp_argb(border), 1.0, GP_UNIT_PIXEL, &mut pen) == 0
                        && !pen.is_null()
                    {
                        (api.draw_path)(g, pen, path);
                        (api.delete_pen)(pen);
                    }
                }
                (api.delete_path)(path);
            }
            (api.delete_graphics)(g);
            return;
        }
    }
    let br = CreateSolidBrush(fill);
    let pen = CreatePen(0, 1, border);
    let ob = SelectObject(hdc, br);
    let op = SelectObject(hdc, pen);
    RoundRect(hdc, l, t, r, b, radius, radius);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    DeleteObject(br);
    DeleteObject(pen);
}

unsafe fn fill_ellipse(hdc: Hdc, l: i32, t: i32, r: i32, b: i32, fill: u32) {
    if let Some(api) = gdiplus() {
        if let Some(g) = gp_graphics(api, hdc) {
            let mut br: *mut c_void = null::<c_void>() as *mut c_void;
            if (api.create_solid_fill)(gp_argb(fill), &mut br) == 0 && !br.is_null() {
                (api.fill_ellipse)(
                    g,
                    br,
                    l as f32,
                    t as f32,
                    (r - l) as f32,
                    (b - t) as f32,
                );
                (api.delete_brush)(br);
            }
            (api.delete_graphics)(g);
            return;
        }
    }
    let br = CreateSolidBrush(fill);
    let pen = CreatePen(0, 1, fill);
    let ob = SelectObject(hdc, br);
    let op = SelectObject(hdc, pen);
    Ellipse(hdc, l, t, r, b);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    DeleteObject(br);
    DeleteObject(pen);
}

unsafe fn fill_rect(hdc: Hdc, l: i32, t: i32, r: i32, b: i32, color: u32) {
    if r <= l || b <= t {
        return;
    }
    let br = CreateSolidBrush(color);
    FillRect(hdc, &PRect::new(l, t, r, b), br);
    DeleteObject(br);
}

unsafe fn draw_text(
    hdc: Hdc,
    font: Hfont,
    color: u32,
    r: PRect,
    text: &str,
    flags: u32,
) {
    if text.is_empty() || r.right <= r.left || r.bottom <= r.top {
        return;
    }
    let old = SelectObject(hdc, font);
    SetTextColor(hdc, color);
    let w: Vec<u16> = text.encode_utf16().collect();
    let mut rc = r;
    DrawTextW(
        hdc,
        w.as_ptr(),
        w.len() as i32,
        &mut rc,
        flags | DT_NOPREFIX,
    );
    SelectObject(hdc, old);
}

// ---------------------------------------------------------------------------
// 透明分层位图上的 alpha 合成（整句面板的 share 文字与分支线）
// ---------------------------------------------------------------------------
//
// present_cand_layered 用「纯黑 = 透明」的约定：GDI/GDI+ 直接画到 32 位 DIB 不写 alpha。
// ClearType 文字与抗锯齿描边在黑底上会把边缘压暗成不透明的深色像素，贴到浅色桌面上
// 就是一圈脏边 / 发虚。这里把这类元素先画成灰度覆盖蒙版（黑底白字/白线），再按目标
// 颜色做 premultiplied-alpha 合成写进 DIB，由 present_cand_layered 保留 alpha 通道。

thread_local! {
    /// 当前正在绘制的分层 DIB：`(bits, width, height)`。仅在同一线程的 present_cand_layered 内非空。
    static LAYERED_BITS: std::cell::Cell<Option<(*mut u32, i32, i32)>> =
        const { std::cell::Cell::new(None) };
}

/// 把一张 `mw×mh` 的灰度覆盖蒙版（每像素低字节 = 覆盖率 0..255）按 `color` 合成到
/// 分层 DIB 的 `(bx, by)`。目标已有不透明像素时让位（星语里分支线先画、词块/备选格后盖）。
unsafe fn composite_layered_mask(
    bx: i32,
    by: i32,
    mask: &[u32],
    mw: i32,
    mh: i32,
    color: u32,
    over_fill: bool,
) {
    if mw <= 0 || mh <= 0 || mask.len() < (mw as usize) * (mh as usize) {
        return;
    }
    let Some((bits, tw, th)) = LAYERED_BITS.with(|c| c.get()) else {
        return;
    };
    if bits.is_null() || tw <= 0 || th <= 0 {
        return;
    }
    // GDI 可能还攒着上一批绘制命令，先落盘再直接改 DIB 内存。
    GdiFlush();
    let dst = std::slice::from_raw_parts_mut(bits, (tw as usize) * (th as usize));
    let cr = color & 0xFF;
    let cg = (color >> 8) & 0xFF;
    let cb = (color >> 16) & 0xFF;
    for my in 0..mh {
        let ty = by + my;
        if ty < 0 || ty >= th {
            continue;
        }
        for mx in 0..mw {
            let tx = bx + mx;
            if tx < 0 || tx >= tw {
                continue;
            }
            let cov = mask[(my * mw + mx) as usize] & 0xFF;
            if cov == 0 {
                continue;
            }
            let pr = cr * cov / 255;
            let pg = cg * cov / 255;
            let pb = cb * cov / 255;
            let px = &mut dst[(ty * tw + tx) as usize];
            let da = *px >> 24;
            let drgb = *px & 0x00FF_FFFF;
            if da == 0 && drgb != 0 {
                if !over_fill {
                    // 已画好的不透明元素（词块 / 备选格等）：不让线条盖到上面。
                    continue;
                }
                // 备选格里的 share：GDI 已把底层画成深灰但 alpha 仍为 0，
                // present_cand_layered 稍后会统一把这个像素标成不透明。
                // 这里直接把文字混进底层 RGB，alpha 保持 0 交给后续处理。
                let br = drgb & 0xFF;
                let bg = (drgb >> 8) & 0xFF;
                let bb = (drgb >> 16) & 0xFF;
                let cov_i = cov as i32;
                let nr = br as i32 + (cr as i32 - br as i32) * cov_i / 255;
                let ng = bg as i32 + (cg as i32 - bg as i32) * cov_i / 255;
                let nb = bb as i32 + (cb as i32 - bb as i32) * cov_i / 255;
                *px = (nr as u32 & 0xFF) | ((ng as u32 & 0xFF) << 8) | ((nb as u32 & 0xFF) << 16);
                continue;
            }
            if da == 0 {
                *px = (cov << 24) | (pr << 16) | (pg << 8) | pb;
            } else {
                let inv = 255 - cov;
                let dr = (drgb >> 16) & 0xFF;
                let dg = (drgb >> 8) & 0xFF;
                let db = drgb & 0xFF;
                let na = (cov + da * inv / 255).min(255);
                let nr = (pr + dr * inv / 255).min(255);
                let ng = (pg + dg * inv / 255).min(255);
                let nb = (pb + db * inv / 255).min(255);
                *px = (na << 24) | (nr << 16) | (ng << 8) | nb;
            }
        }
    }
}

/// 临时 32 位 DIB（清黑），用来把文字 / 描边画成灰度覆盖蒙版。
struct MaskDib {
    dc: Hdc,
    bm: isize,
    old: isize,
    bits: *mut c_void,
    w: i32,
    h: i32,
}

unsafe fn mask_dib_new(w: i32, h: i32) -> Option<MaskDib> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let bmi = BitmapInfo {
        bmi_header: BitmapInfoHeader {
            bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
            bi_width: w,
            bi_height: -h,
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: 0,
            bi_size_image: 0,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        },
        bmi_colors: [0],
    };
    let mut bits: *mut c_void = null_mut();
    let bm = CreateDIBSection(0, &bmi, 0, &mut bits, 0, 0);
    if bm == 0 || bits.is_null() {
        return None;
    }
    let dc = CreateCompatibleDC(0);
    if dc == 0 {
        DeleteObject(bm);
        return None;
    }
    let old = SelectObject(dc, bm);
    std::ptr::write_bytes(bits as *mut u8, 0, (w as usize) * (h as usize) * 4);
    Some(MaskDib {
        dc,
        bm,
        old,
        bits,
        w,
        h,
    })
}

impl MaskDib {
    unsafe fn pixels(&self) -> &[u32] {
        std::slice::from_raw_parts(self.bits as *const u32, (self.w as usize) * (self.h as usize))
    }
    unsafe fn finish(self) {
        SelectObject(self.dc, self.old);
        DeleteDC(self.dc);
        DeleteObject(self.bm);
    }
}

/// 画在透明分层底上的文字：分层模式用灰度蒙版 + alpha 合成（无 ClearType 彩边/黑边）；
/// 普通不透明窗口直接用 ClearType 字体画。
unsafe fn draw_text_overlay(
    hdc: Hdc,
    font: Hfont,
    mask_font: Hfont,
    color: u32,
    r: PRect,
    text: &str,
    flags: u32,
    over_fill: bool,
) {
    if text.is_empty() || r.right <= r.left || r.bottom <= r.top {
        return;
    }
    if LAYERED_BITS.with(|c| c.get()).is_none() {
        draw_text(hdc, font, color, r, text, flags);
        return;
    }
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    let Some(mask) = mask_dib_new(w, h) else {
        draw_text(hdc, font, color, r, text, flags);
        return;
    };
    let old = SelectObject(mask.dc, mask_font);
    SetBkMode(mask.dc, TRANSPARENT);
    SetTextColor(mask.dc, 0x00FF_FFFF);
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut rc = PRect::new(0, 0, w, h);
    DrawTextW(
        mask.dc,
        wide.as_ptr(),
        wide.len() as i32,
        &mut rc,
        flags | DT_NOPREFIX,
    );
    GdiFlush();
    let pixels = mask.pixels();
    composite_layered_mask(r.left, r.top, pixels, w, h, color, over_fill);
    SelectObject(mask.dc, old);
    mask.finish();
}

/// 分支路径的一段（照搬星语 `layout.cc` 的 Move / Line / Curve）。
#[derive(Clone, Copy, Debug)]
enum BranchOp {
    Move(f32, f32),
    Line(f32, f32),
    /// 终点 + 两个控制点（星语 `Curve(x, y, c1x, c1y, c2x, c2y)`）
    Curve(f32, f32, f32, f32, f32, f32),
}

/// 按星语 `AddAlternatives` / `AddBranch` 生成分支路径：
/// 主干 `Move(chip.left+branch_indent, chip 边) → Line(→bus) → Line(→spine, bus)`，
/// 每行 `Move(spine, bus) → Line(→ y∓radius) → Curve(→ spine+radius, y) → Line(→ cell_x, y)`。
/// 返回 `(子路径列表, 包围盒)`；包围盒为 `(min_x, min_y, max_x, max_y)`，已按描边宽度留余量。
fn nova_branch_paths(
    spine_x: i32,
    bus_y: i32,
    trunk: Option<(i32, i32)>,
    choice_rects: &[(usize, PRect)],
    radius: i32,
    margin: i32,
) -> (Vec<Vec<BranchOp>>, (i32, i32, i32, i32)) {
    let mut paths: Vec<Vec<BranchOp>> = Vec::new();
    let mut min_x = spine_x;
    let mut max_x = spine_x;
    let mut min_y = bus_y;
    let mut max_y = bus_y;
    let note = |x: f32, y: f32, min_x: &mut i32, max_x: &mut i32, min_y: &mut i32, max_y: &mut i32| {
        let xi = x.round() as i32;
        let yi = y.round() as i32;
        *min_x = (*min_x).min(xi);
        *max_x = (*max_x).max(xi);
        *min_y = (*min_y).min(yi);
        *max_y = (*max_y).max(yi);
    };
    if let Some((tx, ty)) = trunk {
        let mut sub = vec![
            BranchOp::Move(tx as f32, ty as f32),
            BranchOp::Line(tx as f32, bus_y as f32),
            BranchOp::Line(spine_x as f32, bus_y as f32),
        ];
        // 去掉重复的零长度段（chip 边正好落在总线上时）
        sub.dedup_by(|a, b| match (a, b) {
            (BranchOp::Line(x1, y1), BranchOp::Line(x2, y2)) => x1 == x2 && y1 == y2,
            _ => false,
        });
        note(tx as f32, ty as f32, &mut min_x, &mut max_x, &mut min_y, &mut max_y);
        note(spine_x as f32, bus_y as f32, &mut min_x, &mut max_x, &mut min_y, &mut max_y);
        paths.push(sub);
    }
    for (_, rc) in choice_rects {
        let y = (rc.top + rc.bottom) as f32 / 2.0;
        let end_x = rc.left as f32;
        let r = radius.min(rc.left - spine_x).max(0) as f32;
        let spine = spine_x as f32;
        let bus = bus_y as f32;
        let corner_start_y = if y > bus { y - r } else { y + r };
        let sub = vec![
            BranchOp::Move(spine, bus),
            BranchOp::Line(spine, corner_start_y),
            BranchOp::Curve(spine + r, y, spine, y, spine, y),
            BranchOp::Line(end_x, y),
        ];
        note(spine, bus, &mut min_x, &mut max_x, &mut min_y, &mut max_y);
        note(spine, corner_start_y, &mut min_x, &mut max_x, &mut min_y, &mut max_y);
        note(spine + r, y, &mut min_x, &mut max_x, &mut min_y, &mut max_y);
        note(end_x, y, &mut min_x, &mut max_x, &mut min_y, &mut max_y);
        paths.push(sub);
    }
    let bbox = (
        min_x - margin,
        min_y - margin,
        max_x + margin,
        max_y + margin,
    );
    (paths, bbox)
}

/// 星语分支线宽：`NSBezierPath.lineWidth = 1`（点）→ 96 DPI 下 4/3 逻辑 px，再乘 DPI 比例。
fn branch_pen_width(s: i32) -> f32 {
    (4.0 / 3.0) * (s.max(1) as f32) / 100.0
}

/// 把分支路径画成 GDI+ 路径并描边；`ox/oy` 为坐标平移（蒙版局部坐标用）。
unsafe fn gp_stroke_branch_paths(
    api: &GdiPlus,
    hdc: Hdc,
    paths: &[Vec<BranchOp>],
    ox: f32,
    oy: f32,
    argb: u32,
    width: f32,
) -> bool {
    let Some(g) = gp_graphics(api, hdc) else {
        return false;
    };
    let mut path: *mut c_void = null::<c_void>() as *mut c_void;
    if (api.create_path)(GP_FILL_ALTERNATE, &mut path) != 0 || path.is_null() {
        (api.delete_graphics)(g);
        return false;
    }
    for sub in paths {
        if sub.len() < 2 {
            continue;
        }
        let BranchOp::Move(sx, sy) = sub[0] else { continue };
        (api.start_figure)(path);
        let mut prev = (sx, sy);
        for op in &sub[1..] {
            match *op {
                BranchOp::Move(x, y) => {
                    prev = (x, y);
                }
                BranchOp::Line(x, y) => {
                    (api.add_path_line)(
                        path,
                        prev.0 - ox,
                        prev.1 - oy,
                        x - ox,
                        y - oy,
                    );
                    prev = (x, y);
                }
                BranchOp::Curve(x, y, c1x, c1y, c2x, c2y) => {
                    (api.add_path_bezier)(
                        path,
                        prev.0 - ox,
                        prev.1 - oy,
                        c1x - ox,
                        c1y - oy,
                        c2x - ox,
                        c2y - oy,
                        x - ox,
                        y - oy,
                    );
                    prev = (x, y);
                }
            }
        }
    }
    let mut pen: *mut c_void = null::<c_void>() as *mut c_void;
    if (api.create_pen)(argb, width.max(1.0), GP_UNIT_PIXEL, &mut pen) == 0 && !pen.is_null() {
        // 星语 NSBezierPath 默认 miter 拐角
        (api.set_pen_line_join)(pen, 0);
        (api.draw_path)(g, pen, path);
        (api.delete_pen)(pen);
    }
    (api.delete_path)(path);
    (api.delete_graphics)(g);
    true
}

/// 画整句面板的树叉分支（星语 `path_` 描边，细线 1 点 + 圆角拐弯）。
unsafe fn paint_nova_branches(
    hdc: Hdc,
    theme: &CandTheme,
    s: i32,
    spine_x: i32,
    bus_y: i32,
    trunk: Option<(i32, i32)>,
    choice_rects: &[(usize, PRect)],
    radius: i32,
) {
    let width = branch_pen_width(s);
    let (paths, bbox) = nova_branch_paths(
        spine_x,
        bus_y,
        trunk,
        choice_rects,
        radius,
        (width.ceil() as i32) + 2,
    );
    if paths.is_empty() {
        return;
    }
    let layered = LAYERED_BITS.with(|c| c.get()).is_some();
    if layered {
        let (bx, by, ex, ey) = bbox;
        let (mw, mh) = ((ex - bx).max(1), (ey - by).max(1));
        if let Some(mask) = mask_dib_new(mw, mh) {
            let mut drew = false;
            if let Some(api) = gdiplus() {
                drew = gp_stroke_branch_paths(
                    api,
                    mask.dc,
                    &paths,
                    bx as f32,
                    by as f32,
                    0xFFFF_FFFF,
                    width,
                );
            }
            if drew {
                GdiFlush();
                let pixels = mask.pixels();
                composite_layered_mask(bx, by, pixels, mw, mh, theme.nova_branch, false);
            } else {
                // 没有 GDI+：退回实心细线
                paint_nova_branches_fallback(
                    hdc,
                    theme.nova_branch,
                    spine_x,
                    bus_y,
                    trunk,
                    choice_rects,
                    (width.round() as i32).max(1),
                );
            }
            mask.finish();
            return;
        }
    } else if let Some(api) = gdiplus() {
        if gp_stroke_branch_paths(
            api,
            hdc,
            &paths,
            0.0,
            0.0,
            gp_argb(theme.nova_branch),
            width,
        ) {
            return;
        }
    }
    paint_nova_branches_fallback(
        hdc,
        theme.nova_branch,
        spine_x,
        bus_y,
        trunk,
        choice_rects,
        (width.round() as i32).max(1),
    );
}

/// 没有 GDI+ 时的实心细线兜底（直线连接，无圆角拐弯）。
unsafe fn paint_nova_branches_fallback(
    hdc: Hdc,
    color: u32,
    spine_x: i32,
    bus_y: i32,
    trunk: Option<(i32, i32)>,
    choice_rects: &[(usize, PRect)],
    thick: i32,
) {
    let thick = thick.max(1);
    if let Some((tx, ty)) = trunk {
        let (top, bottom) = if ty <= bus_y { (ty, bus_y + thick) } else { (bus_y, ty) };
        fill_rect(hdc, tx, top, tx + thick, bottom, color);
        let (l, r) = (tx.min(spine_x), tx.max(spine_x) + thick);
        fill_rect(hdc, l, bus_y, r, bus_y + thick, color);
    }
    let mut lo = i32::MAX;
    let mut hi = i32::MIN;
    for (_, rc) in choice_rects {
        let mid = (rc.top + rc.bottom) / 2;
        lo = lo.min(mid);
        hi = hi.max(mid);
        fill_rect(hdc, spine_x, mid, rc.left, mid + thick, color);
    }
    if lo <= hi {
        let (top, bottom) = (lo.min(bus_y), hi.max(bus_y) + thick);
        fill_rect(hdc, spine_x, top, spine_x + thick, bottom, color);
    }
}

fn alt_line(index: usize, item: &CandAltItem) -> String {
    format!("{}. {}  {:.0}%", index + 1, item.text, item.share * 100.0)
}

fn block_color(theme: &CandTheme, color: CandBlockColor) -> u32 {
    match color {
        CandBlockColor::Blue => theme.nova_blue,
        CandBlockColor::Purple => theme.nova_purple,
        CandBlockColor::Orange => theme.nova_orange,
        CandBlockColor::Green => theme.nova_green,
        CandBlockColor::Focus => theme.nova_focus,
    }
}

/// 画一条候选的文字：有词块时逐块用星语语义色，没有时退回原来的整条文本。
/// 返回文字实际结束的 x，供后面的注音/AI 圆点定位。
unsafe fn draw_candidate_text(
    hdc: Hdc,
    fonts: &CandFonts,
    theme: &CandTheme,
    cand: &CandCandidate,
    left: i32,
    top: i32,
    bottom: i32,
    right: i32,
    fallback_color: u32,
) -> i32 {
    if cand.blocks.is_empty() {
        draw_text(
            hdc,
            fonts.cand,
            fallback_color,
            PRect::new(left, top, right, bottom),
            &cand.text,
            T_LINE_FULL,
        );
        return left + measure_text(hdc, fonts.cand, &cand.text);
    }
    let mut x = left;
    for block in &cand.blocks {
        if block.text.is_empty() || x >= right {
            continue;
        }
        let w = measure_text(hdc, fonts.cand, &block.text);
        let r = (x + w).min(right);
        draw_text(
            hdc,
            fonts.cand,
            block_color(theme, block.color),
            PRect::new(x, top, r, bottom),
            &block.text,
            T_LINE_FULL,
        );
        x = r;
    }
    x
}

/// 星语 layout.cc `AddLetters` 的词块下划线：**每个词块单独一条**，从块首字母左缘画到
/// 块末字母右缘（盖住块内音节间隙），不跨到相邻词块；焦点块用焦点色。
/// 字母折行时按行切成多段。返回 `(矩形, 是否焦点块, 块语义色)`。
fn nova_underline_segments(
    panel: &NovaPanelView,
    letter_rects: &[(usize, PRect)],
    m: &NovaMetrics,
    s: i32,
) -> Vec<(PRect, bool, CandBlockColor)> {
    let mut out = Vec::new();
    for chip in &panel.chips {
        if chip.key_end <= chip.key_start {
            continue;
        }
        // 同一块可能折成多行：按行（top 相同）合并该块字母的左右边界。
        let mut rows: Vec<(i32, PRect)> = Vec::new();
        for &(idx, rc) in letter_rects {
            if idx < chip.key_start || idx >= chip.key_end {
                continue;
            }
            if let Some(last) = rows.last_mut() {
                if last.0 == rc.top {
                    last.1.left = last.1.left.min(rc.left);
                    last.1.right = last.1.right.max(rc.right);
                    last.1.bottom = last.1.bottom.max(rc.bottom);
                    continue;
                }
            }
            rows.push((rc.top, rc));
        }
        for (_, bbox) in rows {
            let left = bbox.left + px(1, s);
            let right = bbox.right - px(1, s);
            if right <= left {
                continue;
            }
            let top = bbox.bottom - m.ul_gap;
            out.push((
                PRect::new(left, top, right, top + m.ul_h),
                chip.focused,
                chip.color,
            ));
        }
    }
    out
}

/// 画星语整句面板：字母行 + 词块 chip 行 + 焦点块备选分支。
/// 几何全部来自 layout 生成的 spots，保证与命中检测严格一致。
/// 严格照 nova-ui/src/layout.cc 的输出列表：
/// 深色字母行（同色下划线 + 黄光标）→ 彩色词块 chip（下方 share%）→
/// 总览/焦点块的分支备选格（深灰 + 编号 + 文字）。
/// 所有几何来自 layout 生成的 spots，与命中检测严格一致。
unsafe fn paint_nova_panel(
    hdc: Hdc,
    panel: &NovaPanelView,
    layout: &CandLayout,
    fonts: &CandFonts,
    theme: &CandTheme,
    s: i32,
    font_size: i32,
    upward: bool,
    chrome: bool,
) {
    let m = NovaMetrics::new_for(font_size, s, theme);
    let chip_pad = m.chip_pad;
    let share_h = m.share_h;
    let bus_gap = m.bus_gap;
    let spine_offset = m.spine_offset;
    let branch_indent = m.branch_indent;
    // 与 layout_nova_panel 保持一致：只有词块 chip 的 share 独占一行；
    // 展开备选格的 share 画在同一行右侧，不再计入 share_row。
    let show_share = panel.chips.iter().any(|c| c.has_share);
    let share_row = if show_share { m.share_h } else { 0 };
    // 整句面板没有整窗卡片底（星语 layout.cc: card_ = block_count == 0 && !letters_only）：
    // 只有字母行、词块、备选格各自着色，其余区域透明。
    let _ = chrome;
    SetBkMode(hdc, TRANSPARENT);

    // 按变体类型取矩形（忽略 payload），payload 即词块/字母/备选下标。
    let rects_of = |kind: SpotKind| -> Vec<(usize, PRect)> {
        let disc = std::mem::discriminant(&kind);
        layout
            .spots
            .iter()
            .filter_map(|sp| {
                if std::mem::discriminant(&sp.kind) != disc {
                    return None;
                }
                let idx = match sp.kind {
                    SpotKind::NovaLetter(i) | SpotKind::NovaChip(i) | SpotKind::NovaChoice(i) => i,
                    _ => 0,
                };
                Some((idx, sp.rect))
            })
            .collect()
    };

    let letter_rects = rects_of(SpotKind::NovaLetter(0));
    let chip_rects = rects_of(SpotKind::NovaChip(0));
    let choice_rects = rects_of(SpotKind::NovaChoice(0));

    // ---- 1. 深色字母行（AddLetters） ----
    if !letter_rects.is_empty() {
        let left = letter_rects.iter().map(|(_, r)| r.left).min().unwrap_or(0) - chip_pad;
        let right = letter_rects.iter().map(|(_, r)| r.right).max().unwrap_or(0) + chip_pad;
        let top = letter_rects.iter().map(|(_, r)| r.top).min().unwrap_or(0);
        let bottom = letter_rects.iter().map(|(_, r)| r.bottom).max().unwrap_or(0);
        fill_round(
            hdc,
            left,
            top,
            right,
            bottom,
            // fill_round 的 radius 是 GDI RoundRect 的直径语义，圆角半径 = radius / 2。
            m.chip_radius * 2,
            theme.nova_letter_bg,
            theme.nova_letter_bg,
        );
        for (idx, rc) in &letter_rects {
            let Some(letter) = panel.letters.get(*idx) else { continue };
            let color = if letter.covered {
                theme.nova_letter_text
            } else {
                theme.nova_letter_dim
            };
            draw_text(
                hdc,
                fonts.nova_letter,
                color,
                PRect::new(rc.left, rc.top, rc.right, rc.bottom),
                &letter.text,
                T_CENTER,
            );
        }
        // 词块下划线：照星语 AddLetters 每个词块单独一段（块内音节间隙被盖住，
        // 相邻词块之间留空），焦点块为焦点色；不再把同色相邻块合并成一长条。
        for (rc, focused, color) in nova_underline_segments(panel, &letter_rects, &m, s) {
            let line = if focused {
                theme.nova_focus
            } else {
                block_color(theme, color)
            };
            fill_rect(hdc, rc.left, rc.top, rc.right, rc.bottom, line);
        }
        // 黄色光标竖线：落在光标字母左缘；在音节边界时画在空隙正中。
        let cur = panel.cursor.min(panel.letters.len());
        let (cursor_x, cursor_rc) = if cur < panel.letters.len() {
            let rc = letter_rects
                .iter()
                .find(|(i, _)| *i == cur)
                .map(|(_, r)| *r)
                .unwrap_or_else(|| letter_rects[0].1);
            let x = if cur > 0
                && panel
                    .letters
                    .get(cur)
                    .map(|l| l.syllable_start)
                    .unwrap_or(false)
            {
                letter_rects
                    .iter()
                    .find(|(i, _)| *i == cur - 1)
                    .filter(|(_, prev)| prev.top == rc.top)
                    .map(|(_, prev)| (prev.right + rc.left) / 2)
                    .unwrap_or(rc.left)
            } else {
                rc.left
            };
            (x, rc)
        } else {
            let rc = letter_rects
                .last()
                .map(|(_, r)| *r)
                .unwrap_or_else(|| letter_rects[0].1);
            (rc.right, rc)
        };
        fill_rect(
            hdc,
            cursor_x - px(1, s),
            cursor_rc.top + m.cursor_inset,
            cursor_x + px(1, s),
            cursor_rc.bottom - m.cursor_inset,
            theme.nova_focus,
        );
    }

    // ---- 2. 词块 chip（AddChip）：圆角语义色 + 白字 + 下方 share ----
    for (idx, rc) in &chip_rects {
        let Some(chip) = panel.chips.get(*idx) else { continue };
        let (bg, fg) = if chip.focused {
            (theme.nova_focus, theme.nova_focus_text)
        } else {
            (block_color(theme, chip.color), theme.nova_chip_text)
        };
        fill_round(hdc, rc.left, rc.top, rc.right, rc.bottom, m.chip_radius * 2, bg, bg);
        draw_text(
            hdc,
            fonts.nova_body,
            fg,
            PRect::new(rc.left + px(2, s), rc.top, rc.right - px(2, s), rc.bottom),
            &chip.text,
            T_CENTER,
        );
        if chip.has_share {
            let share = format!("{:.0}%", chip.share * 100.0);
            // 向下生长时 share 在 chip 下方；向上生长（tier 翻转）时在 chip 上方。
            let share_rc = if upward {
                PRect::new(rc.left, rc.top - share_h, rc.right, rc.top)
            } else {
                PRect::new(rc.left, rc.bottom, rc.right, rc.bottom + share_h)
            };
            draw_text_overlay(
                hdc,
                fonts.nova_share,
                fonts.nova_share_mask,
                theme.nova_share,
                share_rc,
                &share,
                T_CENTER,
                false,
            );
        }
    }

    // ---- 3. 总览/焦点块的分支备选格（AddAlternatives） ----
    if !choice_rects.is_empty() {
        let first = choice_rects[0].1;
        let last = choice_rects[choice_rects.len() - 1].1;
        let spine_x = first.left - spine_offset;
        let chip_rc = panel.choices_chip.and_then(|ci| {
            chip_rects
                .iter()
                .find(|(i, _)| *i == ci)
                .map(|(_, r)| *r)
        });
        // 总线位置照星语 `tier.Y(ChipHeight + ShareHeight + kBusGap - kBusGap/2)`：
        // 向下在 share 行下方；向上在 share 行上方（备选列最下面一行的下侧）。
        let bus_y = match chip_rc {
            Some(c) if upward => c.top - share_row - bus_gap / 2,
            Some(c) => c.bottom + share_row + bus_gap / 2,
            None if upward => last.bottom + bus_gap / 2,
            None => first.top - bus_gap / 2,
        };
        // 主干：从 chip 贴着的那条边（向下 = 底边，向上 = 顶边）走到总线，再横到 spine。
        let trunk = chip_rc.map(|c| {
            let start_x = c.left + branch_indent;
            (start_x, if upward { c.top } else { c.bottom })
        });
        paint_nova_branches(
            hdc,
            theme,
            s,
            spine_x,
            bus_y,
            trunk,
            &choice_rects,
            m.branch_radius,
        );
        for (ci, rc) in &choice_rects {
            let Some(ch) = panel.choices.get(*ci) else { continue };
            let bg = if ch.current {
                theme.nova_blue
            } else {
                theme.nova_alt_fill
            };
            let fg = if ch.current {
                theme.nova_chip_text
            } else {
                theme.nova_letter_text
            };
            fill_round(hdc, rc.left, rc.top, rc.right, rc.bottom, m.alt_radius * 2, bg, bg);
            let label = format!("{}", ci + 1);
            let lw = measure_text(hdc, fonts.nova_label, &label);
            let num_color = if ch.current {
                theme.nova_chip_text
            } else {
                theme.nova_letter_dim
            };
            let text_left = rc.left + m.alt_pad + lw + m.label_gap;
            // share 画在备选文字同一行的右侧：先量出百分比宽度，正文区域相应收窄，
            // 避免长候选文字和百分比重叠；整列不再为每项多留一行 share_h。
            let share_text = if ch.has_share {
                Some(format!("{:.0}%", ch.share * 100.0))
            } else {
                None
            };
            let share_w = share_text
                .as_deref()
                .map(|t| measure_text(hdc, fonts.nova_share, t))
                .unwrap_or(0);
            let share_reserve = if share_w > 0 { m.label_gap + share_w } else { 0 };
            let body_right = (rc.right - m.alt_pad - share_reserve).max(text_left);
            draw_text(
                hdc,
                fonts.nova_label,
                num_color,
                PRect::new(
                    rc.left + m.alt_pad,
                    rc.top,
                    rc.left + m.alt_pad + lw,
                    rc.bottom,
                ),
                &label,
                T_LINE,
            );
            draw_text(
                hdc,
                fonts.nova_body,
                fg,
                PRect::new(text_left, rc.top, body_right, rc.bottom),
                &ch.text,
                T_LINE,
            );
            if let Some(share) = share_text {
                if share_w > 0 {
                    let share_rc = PRect::new(
                        (rc.right - m.alt_pad - share_w).max(text_left),
                        rc.top,
                        rc.right - m.alt_pad,
                        rc.bottom,
                    );
                    draw_text_overlay(
                        hdc,
                        fonts.nova_share,
                        fonts.nova_share_mask,
                        theme.nova_share,
                        share_rc,
                        &share,
                        T_LINE_FULL,
                        true,
                    );
                }
            }
        }
    }
}

pub unsafe fn paint_cand(
    hdc: Hdc,
    view: &CandView,
    layout: &CandLayout,
    fonts: &CandFonts,
    theme: &CandTheme,
    scale: i32,
    chrome: bool,
) {
    let s = scale.max(1);
    let app = normalize_app(&view.appearance);
    let w = layout.w;
    let h = layout.h;
    let geo = layout.geom;
    let radius_panel = px(app.corner_radius.max(4), s);

    // 面板底：chrome=true 自绘圆角底 + 描边；chrome=false 由调用方先铺底并画外框
    // （服务浮窗的 DWM 圆角 / fallback 边框画在共享绘制之外，这里不能再盖一次底）。
    // 星语整句面板是透明浮层，不画整窗底/描边，交给逐像素 alpha 分层窗呈现。
    if chrome && view.nova_panel.is_none() {
        fill_round(hdc, 0, 0, w, h, radius_panel, theme.bg, theme.border);
    }
    SetBkMode(hdc, TRANSPARENT);

    let find = |kind: SpotKind| -> Option<PRect> {
        layout
            .spots
            .iter()
            .find(|sp| sp.kind == kind)
            .map(|sp| sp.rect)
    };

    // 星语整句面板：独立的第三种显示模式，命中最优先。
    if let Some(panel) = &view.nova_panel {
        paint_nova_panel(
            hdc,
            panel,
            layout,
            fonts,
            theme,
            s,
            app.font_size,
            view.upward,
            chrome,
        );
        return;
    }

    // 幽灵续写
    if let Some(ghost) = &view.ghost {
        if let Some(rc) = find(SpotKind::AcceptGhost) {
            if view.ghost_hover {
                fill_round(
                    hdc,
                    rc.left,
                    rc.top,
                    rc.right,
                    rc.bottom,
                    px(8, s),
                    theme.hover,
                    theme.hover,
                );
            }
            draw_text(
                hdc,
                fonts.small,
                theme.muted,
                PRect::new(rc.left, rc.top, rc.right - px(12, s), rc.bottom),
                "Tab 采纳",
                T_LINE | T_RIGHT,
            );
            draw_text(
                hdc,
                fonts.cand,
                theme.text,
                PRect::new(rc.left + px(12, s), rc.top, rc.right - px(80, s), rc.bottom),
                &ghost_label(ghost),
                T_LINE,
            );
        }
        return;
    }

    // 星语式快速替换列
    if let Some(alt) = &view.alt {
        let row_h = px(24, s);
        draw_text(
            hdc,
            fonts.small_b,
            theme.accent,
            PRect::new(px(10, s), px(4, s), w - px(8, s), px(12, s) + row_h),
            &alt.title,
            T_LINE,
        );
        for (idx, item) in alt.items.iter().enumerate() {
            let top = px(12, s) + row_h * (idx as i32 + 1);
            draw_text(
                hdc,
                fonts.cand,
                theme.text,
                PRect::new(px(10, s), top, w - px(8, s), top + row_h),
                &alt_line(idx, item),
                T_LINE_FULL,
            );
        }
        return;
    }

    // 第 1 行：拼音音节
    if app.show_preedit {
        for sp in &layout.spots {
            if let SpotKind::PinyinSyllable(idx) = sp.kind {
                let Some(syl) = view.syllables.get(idx) else {
                    continue;
                };
                let rc = sp.rect;
                let (t, b) = (rc.top + px(2, s), rc.bottom - px(2, s));
                if syl.active {
                    fill_round(
                        hdc,
                        rc.left,
                        t,
                        rc.right,
                        b,
                        px(6, s),
                        theme.accent_bg,
                        theme.accent_bg,
                    );
                } else if syl.pinned {
                    fill_round(
                        hdc,
                        rc.left,
                        t,
                        rc.right,
                        b,
                        px(6, s),
                        theme.pinned_bg,
                        theme.pinned_bg,
                    );
                } else if syl.hover {
                    fill_round(
                        hdc,
                        rc.left,
                        t,
                        rc.right,
                        b,
                        px(6, s),
                        theme.hover,
                        theme.hover,
                    );
                }
                let col = if syl.active {
                    theme.accent
                } else if syl.pinned {
                    theme.pinned
                } else {
                    theme.text
                };
                let tx = rc.left + px(1, s);
                // 编码必须逐键完整显示：短编码一旦被 GDI 舍入误判为放不下，
                // T_LINE 的 DT_END_ELLIPSIS 就会把 `xu` 画成 `x...`。
                draw_text(
                    hdc,
                    fonts.pinyin,
                    col,
                    PRect::new(tx, rc.top, rc.right + px(2, s), rc.bottom),
                    &syl.text,
                    T_LINE_FULL,
                );
                if let Some(chars) = syl.caret_chars {
                    let prefix: String = syl.text.chars().take(chars).collect();
                    let pw = measure_text(hdc, fonts.pinyin, &prefix);
                    let cx = (tx + pw).min(rc.right - px(2, s));
                    let cw = px(2, s).max(1);
                    fill_rect(hdc, cx, t + px(2, s), cx + cw, b - px(2, s), theme.accent);
                }
                // 音节之间用 `'` 分隔，比原来的固定留白窄很多，一行能显示更多编码
                let has_next = layout
                    .spots
                    .iter()
                    .any(|s| matches!(s.kind, SpotKind::PinyinSyllable(i) if i == idx + 1));
                if has_next {
                    let sep_w = measure_text(hdc, fonts.pinyin, "'");
                    let sep_x = rc.right + px(1, s);
                    draw_text(
                        hdc,
                        fonts.pinyin,
                        theme.muted,
                        PRect::new(sep_x, rc.top, sep_x + sep_w + px(4, s), rc.bottom),
                        "'",
                        T_LINE_FULL,
                    );
                }
            }
        }
    }

    // 第 2 行：整句预览
    if let Some(sent) = &view.sentence {
        if let Some(rc) = find(SpotKind::Sentence) {
            if sent.selected {
                fill_round(
                    hdc,
                    rc.left,
                    rc.top + px(1, s),
                    rc.right,
                    rc.bottom - px(1, s),
                    px(6, s),
                    theme.selected,
                    theme.selected,
                );
                let mid = (rc.top + rc.bottom) / 2;
                fill_round(
                    hdc,
                    rc.left + px(3, s),
                    mid - px(7, s),
                    rc.left + px(6, s),
                    mid + px(7, s),
                    px(3, s),
                    theme.accent,
                    theme.accent,
                );
            } else if sent.hover {
                fill_round(
                    hdc,
                    rc.left,
                    rc.top + px(1, s),
                    rc.right,
                    rc.bottom - px(1, s),
                    px(6, s),
                    theme.hover,
                    theme.hover,
                );
            }
            let label_w = measure_text(hdc, fonts.small_b, "整句");
            let label_left = rc.left + px(12, s);
            draw_text(
                hdc,
                fonts.small_b,
                theme.accent,
                PRect::new(label_left, rc.top, label_left + label_w + px(2, s), rc.bottom),
                "整句",
                T_LINE,
            );
            let hint_text = if sent.selected {
                Some(("空格上屏", theme.accent))
            } else if sent.active_syllable {
                Some(("↑ 整句", theme.muted))
            } else {
                None
            };
            let right_reserved = if let Some((ht, _)) = hint_text {
                measure_text(hdc, fonts.small, ht) + px(14, s)
            } else {
                px(4, s)
            };
            let mut cur_x = label_left + label_w + px(10, s);
            let max_x = rc.right - right_reserved;
            let unpinned_fg = if sent.selected { theme.text } else { theme.text_dim };
            for (part, pinned) in &sent.parts {
                if part.is_empty() || cur_x >= max_x {
                    continue;
                }
                let pw = measure_text(hdc, fonts.num, part);
                if *pinned {
                    let r = (cur_x + pw + px(10, s)).min(max_x);
                    fill_round(
                        hdc,
                        cur_x,
                        rc.top + px(3, s),
                        r,
                        rc.bottom - px(3, s),
                        px(6, s),
                        theme.pinned_bg,
                        theme.pinned_bg,
                    );
                    draw_text(
                        hdc,
                        fonts.num,
                        theme.pinned,
                        PRect::new(cur_x + px(5, s), rc.top, r, rc.bottom),
                        part,
                        T_LINE,
                    );
                    cur_x = r + px(2, s);
                } else {
                    let r = (cur_x + pw + px(2, s)).min(max_x);
                    draw_text(
                        hdc,
                        fonts.num,
                        unpinned_fg,
                        PRect::new(cur_x, rc.top, r, rc.bottom),
                        part,
                        T_LINE,
                    );
                    cur_x += pw;
                }
            }
            if let Some((ht, hcolor)) = hint_text {
                let hw = measure_text(hdc, fonts.small, ht);
                draw_text(
                    hdc,
                    fonts.small,
                    hcolor,
                    PRect::new(rc.right - hw - px(8, s), rc.top, rc.right - px(6, s), rc.bottom),
                    ht,
                    T_LINE,
                );
            }
        }
    }

    // 分隔线
    fill_rect(
        hdc,
        px(8, s),
        geo.div_y,
        w - px(8, s),
        geo.div_y + px(1, s).max(1),
        theme.divider,
    );

    // 第 3 行：候选
    let vertical = app.vertical;
    for sp in &layout.spots {
        let SpotKind::Candidate(idx) = sp.kind else {
            continue;
        };
        let Some(cand) = view.candidates.get(idx) else {
            continue;
        };
        let rc = sp.rect;
        let num = format!("{}", cand.num);
        if vertical {
            if cand.selected {
                fill_round(
                    hdc,
                    rc.left + px(3, s),
                    rc.top + px(1, s),
                    rc.right - px(3, s),
                    rc.bottom,
                    px(8, s),
                    theme.vert_sel_bg,
                    theme.vert_sel_bg,
                );
            } else if cand.hover {
                fill_round(
                    hdc,
                    rc.left + px(3, s),
                    rc.top + px(1, s),
                    rc.right - px(3, s),
                    rc.bottom,
                    px(8, s),
                    theme.hover,
                    theme.hover,
                );
            }
            let num_col = if cand.selected { theme.bg } else { theme.text_dim };
            let text_col = if cand.selected { theme.bg } else { theme.text };
            let num_w = measure_text(hdc, fonts.num, &num);
            draw_text(
                hdc,
                fonts.num,
                num_col,
                PRect::new(
                    rc.left + px(16, s),
                    rc.top,
                    rc.left + px(16, s) + num_w + px(2, s),
                    rc.bottom,
                ),
                &num,
                T_LINE,
            );
            let text_l = rc.left + px(16, s) + num_w + px(12, s);
            let hint_col = if cand.selected { theme.bg } else { theme.muted };
            let text_end = draw_candidate_text(
                hdc,
                fonts,
                theme,
                cand,
                text_l,
                rc.top,
                rc.bottom,
                rc.right - px(10, s),
                text_col,
            );
            if let Some(hint) = &cand.hint {
                let hint_l = text_end + px(5, s);
                if hint_l < rc.right - px(12, s) {
                    draw_text(
                        hdc,
                        fonts.small,
                        hint_col,
                        PRect::new(hint_l, rc.top + px(1, s), rc.right - px(10, s), rc.bottom),
                        hint,
                        T_LINE,
                    );
                }
            }
            if cand.ai {
                fill_ellipse(
                    hdc,
                    rc.right - px(12, s),
                    rc.top + px(10, s),
                    rc.right - px(7, s),
                    rc.top + px(15, s),
                    theme.ai_dot,
                );
            }
        } else {
            let (t, b) = (rc.top + px(3, s), rc.bottom - px(3, s));
            if cand.selected {
                fill_round(
                    hdc,
                    rc.left,
                    t,
                    rc.right,
                    b,
                    px(6, s),
                    theme.selected,
                    theme.selected,
                );
                let mid = (t + b) / 2;
                fill_round(
                    hdc,
                    rc.left + px(3, s),
                    mid - px(8, s),
                    rc.left + px(6, s),
                    mid + px(8, s),
                    px(3, s),
                    theme.accent,
                    theme.accent,
                );
            } else if cand.hover {
                fill_round(
                    hdc,
                    rc.left,
                    t,
                    rc.right,
                    b,
                    px(6, s),
                    theme.hover,
                    theme.hover,
                );
            }
            let num_w = measure_text(hdc, fonts.num, &num);
            draw_text(
                hdc,
                fonts.num,
                theme.text_dim,
                PRect::new(
                    rc.left + px(14, s),
                    rc.top,
                    rc.left + px(14, s) + num_w + px(2, s),
                    rc.bottom,
                ),
                &num,
                T_LINE,
            );
            let text_l = rc.left + px(14, s) + num_w + px(6, s);
            let text_end = draw_candidate_text(
                hdc,
                fonts,
                theme,
                cand,
                text_l,
                rc.top,
                rc.bottom,
                rc.right - px(10, s),
                theme.text,
            );
            if let Some(hint) = &cand.hint {
                let hint_l = text_end + px(5, s);
                if hint_l < rc.right - px(12, s) {
                    draw_text(
                        hdc,
                        fonts.small,
                        theme.muted,
                        PRect::new(hint_l, rc.top + px(1, s), rc.right - px(10, s), rc.bottom),
                        hint,
                        T_LINE,
                    );
                }
            }
            if cand.ai {
                fill_ellipse(
                    hdc,
                    rc.right - px(9, s),
                    t + px(5, s),
                    rc.right - px(4, s),
                    t + px(10, s),
                    theme.ai_dot,
                );
            }
        }
    }

    // 翻页箭头
    for (kind, glyph, enabled, hover) in [
        (SpotKind::PrevPage, "◀", view.prev_enabled, view.prev_hover),
        (SpotKind::NextPage, "▶", view.next_enabled, view.next_hover),
    ] {
        if let Some(rc) = find(kind) {
            if enabled && hover {
                fill_round(
                    hdc,
                    rc.left + px(1, s),
                    rc.top,
                    rc.right - px(1, s),
                    rc.bottom,
                    px(6, s),
                    theme.hover,
                    theme.hover,
                );
            }
            draw_text(
                hdc,
                fonts.arrow,
                if enabled { theme.text_dim } else { theme.disabled },
                rc,
                glyph,
                T_CENTER,
            );
        }
    }
}

// 避免未使用告警：供外部按需引用
#[allow(dead_code)]
fn _unused_flags() -> u32 {
    DT_SINGLELINE | DT_VCENTER
}

/// 整句面板主题预览（设置页 / 样式编辑器用）：用真正的整句面板绘制代码画一份
/// 与星语主题编辑器相同的示例内容（五种词块语义色 + 字母行 + 焦点块备选）。
/// `(x, y)` 是物理像素起点，`scale` 是 DPI 百分比（100 = 96 DPI），`max_w` 是物理像素宽度上限。
/// 返回实际绘制的 `(宽, 高)`（物理像素）。
pub unsafe fn paint_nova_theme_preview(
    hdc: Hdc,
    x: i32,
    y: i32,
    theme: &CandTheme,
    scale: i32,
    font_size: i32,
    max_w: i32,
) -> (i32, i32) {
    let s = scale.max(1);
    #[allow(clippy::too_many_arguments)]
    fn chip(
        text: &str,
        share: f32,
        pinned: bool,
        corrected: bool,
        uncertain: bool,
        focused: bool,
        key_start: usize,
        key_end: usize,
        alts: &[(&str, f32)],
    ) -> NovaChipInput {
        NovaChipInput {
            text: text.to_string(),
            share,
            has_share: true,
            pinned,
            corrected,
            uncertain,
            focused,
            key_start,
            key_end,
            alts: alts
                .iter()
                .map(|(t, sh)| NovaAltInput {
                    text: (*t).to_string(),
                    share: *sh,
                    from: 0,
                })
                .collect(),
        }
    }
    // 自然码：wo mf | mk tm | qu | gs yr | sj bu（与星语 NovaThemeSample.tree 同款内容）
    let mut inputs = vec![
        chip("我们", 0.46, false, false, false, false, 0, 4, &[]),
        chip("明天", 0.27, false, true, false, false, 4, 8, &[]),
        chip("去", 0.11, false, false, true, false, 8, 10, &[]),
        chip("公园", 0.09, true, false, false, false, 10, 14, &[]),
        chip(
            "散步",
            0.71,
            false,
            false,
            false,
            true,
            14,
            18,
            &[("散布", 0.20), ("三步", 0.10)],
        ),
    ];
    // 「显示概率」关闭时词块与备选格都不画百分比（预览与真实面板保持一致）。
    if !theme.show_share {
        for chip in &mut inputs {
            chip.has_share = false;
        }
    }
    let letters = "womfmktmqugsyrsjbu";
    let panel = build_nova_panel(letters, letters.len(), &inputs, &[2; 9]);
    let mut appearance = OverlayAppearance {
        font_size: if font_size > 0 { font_size } else { 17 },
        theme: theme.clone(),
        ..Default::default()
    };
    appearance.theme.sanitize_nova_style();
    let view = CandView {
        appearance: appearance.clone(),
        nova_panel: Some(panel),
        ..Default::default()
    };
    let fonts = CandFonts::build(&appearance, s);
    let dc = MeasureDc::new(&fonts);
    let layout = layout_cand(&view, s, max_w.max(px(120, s)), &|kind, text| {
        dc.width(&fonts, kind, text)
    });
    let mut old = PointI::default();
    SetViewportOrgEx(hdc, x, y, &mut old);
    paint_cand(hdc, &view, &layout, &fonts, &appearance.theme, s, false);
    SetViewportOrgEx(hdc, old.x, old.y, null::<PointI>() as *mut PointI);
    drop(dc);
    fonts.delete();
    (layout.w, layout.h)
}

/// 上层把 `FontKind` 转成字体区间测量闭包时用的小工具。
pub struct LayoutMeasurer {
    pub dc: MeasureDc,
    pub fonts: CandFonts,
}

impl LayoutMeasurer {
    pub unsafe fn new(fonts: &CandFonts) -> Self {
        Self {
            dc: MeasureDc::new(fonts),
            fonts: *fonts,
        }
    }
    pub fn measure(&self, kind: FontKind, text: &str) -> i32 {
        unsafe { self.dc.width(&self.fonts, kind, text) }
    }
    pub fn layout(&self, view: &CandView, scale: i32, max_w: i32) -> CandLayout {
        layout_cand(view, scale, max_w, &|k, t| self.measure(k, t))
    }
    pub fn paint(
        &self,
        hdc: Hdc,
        view: &CandView,
        layout: &CandLayout,
        theme: &CandTheme,
        scale: i32,
        chrome: bool,
    ) {
        unsafe {
            paint_cand(hdc, view, layout, &self.fonts, theme, scale, chrome);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tsf_com::OverlayAppearance;

    fn view_with(candidates: usize) -> CandView {
        CandView {
            appearance: OverlayAppearance::default(),
            candidates: (0..candidates)
                .map(|i| CandCandidate {
                    num: i as i32 + 1,
                    text: "测试".into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn est(kind: FontKind, s: &str) -> i32 {
        let unit = match kind {
            FontKind::Pinyin => 9,
            FontKind::Small => 6,
            FontKind::SmallB => 6,
            FontKind::Num => 7,
            FontKind::Cand => 17,
            FontKind::Icon => 7,
            FontKind::Arrow => 6,
            FontKind::NovaBody => 20,
            FontKind::NovaLetter => 18,
            FontKind::NovaLabel => 14,
            FontKind::NovaShare => 12,
        };
        s.chars().count() as i32 * unit
    }

    #[test]
    fn horizontal_width_grows_with_candidates_and_scales() {
        let v2 = view_with(2);
        let v8 = view_with(8);
        let l2 = layout_cand(&v2, 100, 1000, &est);
        let l8 = layout_cand(&v8, 100, 1000, &est);
        assert!(l8.w > l2.w, "{} vs {}", l8.w, l2.w);
        let l2_200 = layout_cand(&v2, 200, 2000, &est);
        assert_eq!(l2_200.w, l2.w * 2);
        assert_eq!(l2_200.h, l2.h * 2);
    }

    #[test]
    fn vertical_is_taller_and_wider_candidates_use_max_not_sum() {
        let h = layout_cand(&view_with(5), 100, 1000, &est);
        let mut vv = view_with(5);
        vv.appearance.vertical = true;
        let v = layout_cand(&vv, 100, 1000, &est);
        assert!(v.h > h.h);
        let spots_v: Vec<_> = v
            .spots
            .iter()
            .filter(|s| matches!(s.kind, SpotKind::Candidate(_)))
            .collect();
        assert_eq!(spots_v.len(), 5);
        // 竖排每条候选同一左边界
        assert!(spots_v.iter().all(|s| s.rect.left == spots_v[0].rect.left));
    }

    #[test]
    fn preedit_hidden_shifts_rows_up() {
        let mut v = view_with(3);
        v.syllables = vec![CandSyllable {
            text: "ce".into(),
            ..Default::default()
        }];
        let on = layout_cand(&v, 100, 1000, &est);
        v.appearance.show_preedit = false;
        let off = layout_cand(&v, 100, 1000, &est);
        assert!(off.h < on.h);
        assert!(off.geom.r3_t < on.geom.r3_t);
        assert!(!off
            .spots
            .iter()
            .any(|s| matches!(s.kind, SpotKind::PinyinSyllable(_))));
    }

    #[test]
    fn many_syllables_widen_window_and_clamp_to_screen() {
        let mut v = view_with(3);
        v.syllables = (0..15)
            .map(|_| CandSyllable {
                text: "ce".into(),
                ..Default::default()
            })
            .collect();
        let l = layout_cand(&v, 100, 2000, &est);
        // margin 8*2 + 15*(2*9+10) + caret/预留 → 至少容纳全部音节
        let syl_spots: Vec<_> = l
            .spots
            .iter()
            .filter(|s| matches!(s.kind, SpotKind::PinyinSyllable(_)))
            .collect();
        assert_eq!(syl_spots.len(), 15);
        let clamped = layout_cand(&v, 100, 320, &est);
        assert_eq!(clamped.w, 320);
        // 超宽时截断到边界内，不会出现半截超出窗口的热区
        assert!(clamped.spots.iter().all(|s| s.rect.right <= 320));
    }

    #[test]
    fn vertical_long_sentence_adapts_width_beyond_old_cap() {
        let mut v = view_with(1);
        v.appearance.vertical = true;
        v.candidates[0].text = "将柠檬洗净切片干净的容器中方一层白糖再把柠檬".into();
        let l = layout_cand(&v, 100, 1000, &est);
        // 22 字 × 17px + 固定列宽 ≈ 432，不能被旧上限 420 截断
        assert!(l.w > 420, "w={}", l.w);
        let c = l
            .spots
            .iter()
            .find(|s| matches!(s.kind, SpotKind::Candidate(0)))
            .unwrap();
        assert!(c.rect.width() >= 22 * 17, "cand w={}", c.rect.width());
    }

    #[test]
    fn syllable_row_is_compact_and_has_no_tool_buttons() {
        let mut v = view_with(3);
        v.syllables = (0..17)
            .map(|_| CandSyllable {
                text: "ce".into(),
                ..Default::default()
            })
            .collect();
        let l = layout_cand(&v, 100, 1000, &est);
        assert!(l.spots.iter().all(|s| !matches!(
            s.kind,
            SpotKind::PrevSyllable | SpotKind::NextSyllable | SpotKind::ClearPinyin
        )));
        let syl: Vec<_> = l
            .spots
            .iter()
            .filter(|s| matches!(s.kind, SpotKind::PinyinSyllable(_)))
            .collect();
        assert_eq!(syl.len(), 17);
        // 紧凑排布：17 个两字母音节加上分隔符在 100% 缩放下应全部落在 600px 内
        assert!(syl.last().unwrap().rect.right <= 600, "right={}", syl.last().unwrap().rect.right);
    }

    #[test]
    fn vertical_width_covers_num_column_and_hint_without_ellipsis() {
        // 复现用户截图：竖排长候选曾在末尾被 DT_END_ELLIPSIS 截成 "真机体验需要..."
        let mut v = view_with(2);
        v.appearance.vertical = true;
        v.candidates[0].text = "真机体验需要时间才能确认是否合适".into();
        v.candidates[1].text = "真机体验需要时".into();
        v.candidates[0].hint = Some("拼音提示".into());
        let l = layout_cand(&v, 100, 1200, &est);
        let c0 = l
            .spots
            .iter()
            .find(|s| matches!(s.kind, SpotKind::Candidate(0)))
            .unwrap();
        // 与 paint_cand 的竖排几何一致：
        // 文本左 = 8 + 16 + num_w + 12，文本右 = w - 8 - 10
        let num_w = est(FontKind::Num, "1");
        let text_w = est(FontKind::Cand, &v.candidates[0].text);
        let hint_w = est(FontKind::Small, v.candidates[0].hint.as_deref().unwrap());
        let text_l = 8 + 16 + num_w + 12;
        let hint_l = text_l + text_w + 5;
        assert!(
            hint_l + hint_w <= l.w - 8 - 10,
            "窗口 {} 太窄，hint 右端 {} > {}",
            l.w,
            hint_l + hint_w,
            l.w - 18
        );
        assert!(c0.rect.width() > est(FontKind::Cand, "真机体验需要时"));
    }

    #[test]
    fn real_gdi_measure_returns_text_width_not_zero() {
        // DT_CALCRECT 必须是 0x400；写成 0x1000（DT_INTERNAL）时 DrawTextW 不量宽，
        // 所有 measure 返回 0，窗口宽度只剩固定开销，长候选会被提前画成 "..."。
        let fonts = unsafe { CandFonts::build(&OverlayAppearance::default(), 100) };
        let dc = unsafe { MeasureDc::new(&fonts) };
        let w = unsafe { dc.width(&fonts, FontKind::Cand, "候选窗还是会省略显示") };
        assert!(w > 100, "中文候选实测宽度异常：{w}");
        let p = unsafe { dc.width(&fonts, FontKind::Pinyin, "hz") };
        assert!(p > 8, "编码实测宽度异常：{p}");
    }

    #[test]
    fn theme_json_partial_override() {
        let t = CandTheme::from_json(r##"{"selected":"#112233"}"##).unwrap();
        assert_eq!(t.selected, (0x11) | (0x22 << 8) | (0x33 << 16));
        assert_eq!(t.bg, CandTheme::default().bg);
    }

    #[test]
    fn nova_word_range_maps_to_shuangpin_keys() {
        // 小鹤双拼：每音节 2 键；3 个音节 → 6 个按键字符。
        // 词块 [0,1) 覆盖第 1 个汉字 → 按键 [0,2)；[1,3) 覆盖后两字 → 按键 [2,6)。
        let lens = [2usize, 2, 2];
        assert_eq!(map_word_range_to_keys(&lens, 0, 1), (0, 2));
        assert_eq!(map_word_range_to_keys(&lens, 1, 3), (2, 6));
        // 越界钳制
        assert_eq!(map_word_range_to_keys(&lens, 2, 99), (4, 6));
    }

    #[test]
    fn nova_panel_applies_star_language_colors_and_focus() {
        let inputs = vec![
            NovaChipInput {
                text: "阿敏".into(),
                share: 0.42,
                has_share: true,
                pinned: false,
                focused: false,
                corrected: false,
                uncertain: false,
                key_start: 0,
                key_end: 4,
                alts: vec![],
            },
            NovaChipInput {
                text: "回".into(),
                share: 0.05,
                has_share: true,
                pinned: false,
                focused: false,
                corrected: true,
                uncertain: false,
                key_start: 4,
                key_end: 6,
                alts: vec![
                    NovaAltInput { text: "会".into(), share: 0.31, from: 0 },
                    NovaAltInput { text: "惠".into(), share: 0.12, from: 0 },
                ],
            },
        ];
        // 双拼按键串：阿=a* 敏=m* 回=h*
        let panel = build_nova_panel("aammhh", 4, &inputs, &[4, 2]);
        assert_eq!(panel.chips.len(), 2);
        assert_eq!(panel.chips[0].color, CandBlockColor::Blue);
        assert_eq!(panel.chips[1].color, CandBlockColor::Purple, "corrected → 紫");
        assert_eq!(panel.focused, None, "没有块标 focused 时无焦点");
        assert_eq!(panel.letters.len(), 6);
        assert!(panel.letters[0].covered && panel.letters[0].color == CandBlockColor::Blue);
        assert!(panel.letters[5].covered && panel.letters[5].color == CandBlockColor::Purple);
        assert_eq!(panel.cursor, 4);

        // 用户点选第二块 → 焦点 + 备选列出现。
        let mut focused_inputs = inputs.clone();
        focused_inputs[1].focused = true;
        let panel2 = build_nova_panel("aammhh", 6, &focused_inputs, &[4, 2]);
        assert_eq!(panel2.focused, Some(1));
        assert_eq!(panel2.chips[1].color, CandBlockColor::Purple, "focused 不改语义色，绘制端用黄底");
        assert_eq!(panel2.choices.len(), 2);
        assert_eq!(panel2.choices[0].text, "会");
        // 星语默认不给备选铺蓝，只有上下键换词时才高亮 current。
        assert!(!panel2.choices[0].current);
        assert_eq!(panel2.cursor, 6);
        // 没有焦点时，最左边的拿不准/被改写块作为总览块挂出备选（chip 仍是紫色）。
        assert_eq!(panel.choices_chip, Some(1));
        assert_eq!(panel.choices.len(), 2);
    }

    #[test]
    fn nova_panel_layout_letters_above_chips() {
        // 星语截图顺序：深色字母行在上，词块 chip 在下，备选分支在 chip 下方。
        let inputs = vec![NovaChipInput {
            text: "以".into(),
            share: 1.0,
            has_share: true,
            pinned: false,
            focused: false,
            corrected: false,
            uncertain: false,
            key_start: 0,
            key_end: 2,
            alts: vec![
                NovaAltInput { text: "一".into(), share: 0.5, from: 0 },
                NovaAltInput { text: "已".into(), share: 0.2, from: 0 },
            ],
        }];
        let panel = build_nova_panel("yi", 2, &inputs, &[2]);
        // 单块短词：无焦点但总览备选常显。
        assert_eq!(panel.focused, None);
        assert_eq!(panel.choices_chip, Some(0));
        let layout = layout_cand(
            &CandView {
                nova_panel: Some(panel),
                ..Default::default()
            },
            100,
            1200,
            &|_, text| (text.chars().count() * 14) as i32,
        );
        let letter = layout
            .spots
            .iter()
            .find(|sp| matches!(sp.kind, SpotKind::NovaLetter(_)))
            .expect("字母热区");
        let chip = layout
            .spots
            .iter()
            .find(|sp| matches!(sp.kind, SpotKind::NovaChip(_)))
            .expect("词块热区");
        let choice = layout
            .spots
            .iter()
            .find(|sp| matches!(sp.kind, SpotKind::NovaChoice(_)))
            .expect("备选热区");
        assert!(letter.rect.bottom <= chip.rect.top, "字母行应在词块上方");
        assert!(chip.rect.bottom <= choice.rect.top, "备选格应在词块下方");
    }

    #[test]
    fn nova_panel_layout_upward_puts_letters_at_bottom() {
        // 屏幕底部输入：星语面板翻到光标上方，自上而下为备选列(1 在最上) → 词块 → 字母行。
        let inputs = vec![NovaChipInput {
            text: "上".into(),
            share: 0.4,
            has_share: true,
            focused: false,
            pinned: false,
            corrected: false,
            uncertain: false,
            key_start: 0,
            key_end: 2,
            alts: vec![
                NovaAltInput { text: "商".into(), share: 0.3, from: 0 },
                NovaAltInput { text: "伤".into(), share: 0.2, from: 0 },
                NovaAltInput { text: "尚".into(), share: 0.1, from: 0 },
            ],
        }];
        let panel = build_nova_panel("uh", 2, &inputs, &[2]);
        assert_eq!(panel.choices.len(), 3);
        let layout = layout_cand(
            &CandView {
                nova_panel: Some(panel),
                upward: true,
                ..Default::default()
            },
            100,
            1200,
            &|_, text| (text.chars().count() * 14) as i32,
        );
        let letter = layout
            .spots
            .iter()
            .find(|sp| matches!(sp.kind, SpotKind::NovaLetter(_)))
            .expect("字母热区");
        let chip = layout
            .spots
            .iter()
            .find(|sp| matches!(sp.kind, SpotKind::NovaChip(_)))
            .expect("词块热区");
        let choices: Vec<_> = layout
            .spots
            .iter()
            .filter_map(|sp| match sp.kind {
                SpotKind::NovaChoice(i) => Some((i, sp.rect)),
                _ => None,
            })
            .collect();
        assert_eq!(choices.len(), 3);
        assert!(choices[0].1.top < choices[1].1.top, "1 应在 2 上方");
        assert!(choices[1].1.top < choices[2].1.top, "2 应在 3 上方");
        assert!(choices[2].1.bottom <= chip.rect.top, "备选列应在词块上方");
        assert!(chip.rect.bottom <= letter.rect.top, "词块应在字母行上方");
    }

    #[test]
    fn nova_panel_font_sizes_follow_star_theme_ratios() {
        // 星语默认 font.size 15pt → 96 DPI 下 20px；字母/编号/share 按 0.9/0.68/0.62 缩放。
        assert_eq!(nova_font_sizes(17), (20, 18, 14, 12));
        // 星语自身用例：body=15 → label 10、share 9、letter 14。
        assert_eq!(nova_font_sizes(13), (15, 14, 10, 9));
        // 用户调大字号时线性跟随。
        assert!(nova_font_sizes(24).0 > nova_font_sizes(17).0);
    }

    #[test]
    fn nova_panel_metrics_scale_with_star_body_size() {
        let inputs = vec![NovaChipInput {
            text: "服务".into(),
            share: 1.0,
            has_share: true,
            focused: false,
            pinned: false,
            corrected: false,
            uncertain: false,
            key_start: 0,
            key_end: 4,
            alts: vec![],
        }];
        let panel = build_nova_panel("fu'wu", 4, &inputs, &[2, 2]);
        let layout = layout_cand(
            &CandView {
                nova_panel: Some(panel),
                ..Default::default()
            },
            100,
            1200,
            &est,
        );
        let chip = layout
            .spots
            .iter()
            .find(|sp| matches!(sp.kind, SpotKind::NovaChip(_)))
            .expect("词块热区");
        // 正文 20px：chip_height = ceil(20*1.6) = 32，比旧写死的 26 更接近星语视觉。
        assert_eq!(chip.rect.height(), 32, "词块高度应按正文 20px 计算");
        let letter = layout
            .spots
            .iter()
            .find(|sp| matches!(sp.kind, SpotKind::NovaLetter(_)))
            .expect("字母热区");
        // row_height = ceil(20*1.5) = 30。
        assert_eq!(letter.rect.height(), 30, "字母行行高应按正文 20px 计算");
    }

    #[test]
    fn nova_panel_color_priority() {
        // pinned > corrected > uncertain > blue（照搬 nova_ui_block_color）
        assert_eq!(nova_block_color(true, true, true), CandBlockColor::Green);
        assert_eq!(nova_block_color(false, true, true), CandBlockColor::Purple);
        assert_eq!(nova_block_color(false, false, true), CandBlockColor::Orange);
        assert_eq!(nova_block_color(false, false, false), CandBlockColor::Blue);
    }

    #[test]
    fn nova_underline_is_per_chip_and_focus_colored() {
        let inputs = vec![
            NovaChipInput {
                text: "候选".into(),
                focused: false,
                key_start: 0,
                key_end: 4,
                ..Default::default()
            },
            NovaChipInput {
                text: "编码".into(),
                focused: true,
                corrected: true,
                key_start: 4,
                key_end: 8,
                ..Default::default()
            },
        ];
        let panel = build_nova_panel("hzxrbmma", 8, &inputs, &[2, 2, 2, 2]);
        let m = NovaMetrics::new(17, 100);
        // 8 个等宽字母格，每格 20px；音节之间留 10px 间隙（模拟单行）。
        let mut x = 0;
        let mut rects = Vec::new();
        for (i, l) in panel.letters.iter().enumerate() {
            if i > 0 && l.syllable_start {
                x += 10;
            }
            rects.push((i, PRect::new(x, 0, x + 20, 30)));
            x += 20;
        }
        let segs = nova_underline_segments(&panel, &rects, &m, 100);
        assert_eq!(segs.len(), 2, "两个词块各自一段下划线，不能合并成一长条");
        assert!(!segs[0].1, "普通块下划线用块色");
        assert_eq!(segs[0].2, CandBlockColor::Blue);
        assert_eq!(segs[0].0.left, rects[0].1.left + 1);
        assert_eq!(segs[0].0.right, rects[3].1.right - 1, "块内音节间隙被盖住");
        assert!(segs[1].1, "焦点块下划线用焦点色");
        assert_eq!(segs[1].0.left, rects[4].1.left + 1, "相邻块从自己首字母起画");
        assert_eq!(segs[1].0.right, rects[7].1.right - 1);
        assert!(
            segs[0].0.right < segs[1].0.left,
            "相邻词块之间留空，不能连成一条线"
        );
        assert_eq!(segs[0].0.top, 30 - m.ul_gap);
        assert_eq!(segs[0].0.height(), m.ul_h);
    }

    #[test]
    fn nova_underline_splits_when_letters_wrap_rows() {
        let inputs = vec![NovaChipInput {
            text: "候选".into(),
            focused: false,
            key_start: 0,
            key_end: 4,
            ..Default::default()
        }];
        let panel = build_nova_panel("hzxr", 4, &inputs, &[2, 2]);
        let m = NovaMetrics::new(17, 100);
        // 前两个字母在第 0 行，后两个折到第 1 行。
        let rects = vec![
            (0, PRect::new(0, 0, 20, 30)),
            (1, PRect::new(30, 0, 50, 30)),
            (2, PRect::new(0, 30, 20, 60)),
            (3, PRect::new(30, 30, 50, 60)),
        ];
        let segs = nova_underline_segments(&panel, &rects, &m, 100);
        assert_eq!(segs.len(), 2, "折行后每行各一段");
        assert_eq!(segs[0].0.top, 30 - m.ul_gap);
        assert_eq!(segs[1].0.top, 60 - m.ul_gap);
    }

    #[test]
    fn nova_panel_theme_font_size_and_shapes_follow_star_theme() {
        // 默认主题（font/size=15 点，shape 默认）与旧行为一致。
        let t = CandTheme::default();
        assert_eq!(nova_font_sizes_for(17, &t), (20, 18, 14, 12));
        // 主题 font/size=20 点 → 正文 26.67→27px；letter/label/share 按 0.9/0.68/0.62 缩放。
        let mut t2 = t.clone();
        t2.nova_font_size = 20.0;
        assert_eq!(nova_font_sizes_for(17, &t2), (27, 24, 18, 17));
        // 形状字段来自星语主题：点 → 4/3 逻辑 px；行高/词块高按字号倍数。
        t2.nova_edge = 20.0;
        t2.nova_chip_padding = 12.0;
        t2.nova_column_gap = 4.0;
        t2.nova_chip_radius = 10.0;
        t2.nova_row_height = 1.5;
        t2.nova_chip_height = 1.6;
        let m = NovaMetrics::new_for(17, 100, &t2);
        assert_eq!(m.edge, 27);
        assert_eq!(m.chip_pad, 16);
        assert_eq!(m.col_gap, 5);
        assert_eq!(m.chip_radius, 13);
        assert_eq!(m.chip_h, 44, "ceil(27 * 1.6)");
        assert_eq!(m.row_h, 41, "ceil(27 * 1.5)");
    }

    #[test]
    fn nova_branch_paths_upward_reach_every_row_from_bus() {
        // 星语 AddBranch：每一行都从总线 (spine, bus) 起笔，向上画到该行中线再拐进备选格；
        // 旧实现向上时只从最后一行中线画到总线，上半截 spine 整段缺失。
        let m = NovaMetrics::new(17, 100);
        let choices = vec![
            (0usize, PRect::new(80, 100, 180, 130)),
            (1, PRect::new(80, 143, 180, 173)),
            (2, PRect::new(80, 186, 180, 216)),
        ];
        let spine_x = 80 - m.spine_offset;
        let bus_y = 216 + m.bus_gap / 2; // 向上：总线在最后一行下方
        let (paths, _bbox) = nova_branch_paths(
            spine_x,
            bus_y,
            Some((24, 240)), // chip 顶边在下方
            &choices,
            m.branch_radius,
            2,
        );
        assert_eq!(paths.len(), 1 + choices.len(), "主干 + 每行一条分支");
        // 主干从 chip 顶边到总线再横到 spine
        assert!(matches!(paths[0][0], BranchOp::Move(x, y) if x == 24.0 && y == 240.0));
        assert!(matches!(paths[0].last(), Some(BranchOp::Line(x, y)) if *x == spine_x as f32 && *y == bus_y as f32));
        for (i, (_, rc)) in choices.iter().enumerate() {
            let sub = &paths[i + 1];
            assert!(
                matches!(sub[0], BranchOp::Move(x, y) if x == spine_x as f32 && y == bus_y as f32),
                "第 {} 行分支必须从总线起笔",
                i + 1
            );
            let mid = (rc.top + rc.bottom) as f32 / 2.0;
            // 向上：先竖直走到 mid + radius，再圆角拐弯到 (spine+radius, mid)，最后横到备选格左缘
            let BranchOp::Line(_, corner_y) = sub[1] else {
                panic!("第二段应为竖线");
            };
            assert_eq!(corner_y, mid + m.branch_radius as f32);
            assert!(matches!(sub[2], BranchOp::Curve(..)));
            assert!(
                matches!(sub[3], BranchOp::Line(x, y) if x == rc.left as f32 && y == mid),
                "水平段应落在备选格左缘中线"
            );
        }
    }

    #[test]
    fn layered_mask_composites_premultiplied_alpha() {
        // 透明分层底（黑）上合成 50% 覆盖率的分支线颜色：RGB 预乘、alpha 保留覆盖率。
        let (w, h) = (4i32, 2i32);
        let mut buf = vec![0u32; (w * h) as usize];
        let mask = vec![0u32, 128, 255, 0, 0, 0, 0, 0];
        unsafe {
            LAYERED_BITS.with(|c| c.set(Some((buf.as_mut_ptr(), w, h))));
            composite_layered_mask(0, 0, &mask, 4, 2, 0x0080_8080, false);
            LAYERED_BITS.with(|c| c.set(None));
        }
        // 第 1 像素 50% 覆盖：alpha=128，RGB ≈ 128*128/255 = 64
        assert_eq!(buf[1] >> 24, 128);
        assert_eq!((buf[1] >> 16) & 0xFF, 64);
        assert_eq!((buf[1] >> 8) & 0xFF, 64);
        assert_eq!(buf[1] & 0xFF, 64);
        // 第 2 像素全不透明：alpha=255，颜色 = #808080
        assert_eq!(buf[2], 0xFF80_8080);
        // 其余保持透明黑
        assert_eq!(buf[0], 0);
    }

    #[test]
    fn layered_mask_share_can_blend_over_gdi_filled_cell() {
        // GDI 画出的深灰备选格在收尾前 alpha=0、RGB 非 0；share 需要以 over_fill 混合进去。
        let (w, h) = (2i32, 1i32);
        let mask = vec![0u32, 255];
        let mut buf = vec![0u32, 0x0029_2929];
        unsafe {
            LAYERED_BITS.with(|c| c.set(Some((buf.as_mut_ptr(), w, h))));
            composite_layered_mask(0, 0, &mask, w, h, 0x0080_8080, true);
            LAYERED_BITS.with(|c| c.set(None));
        }
        assert_eq!(buf[0], 0, "透明底不应被文字外的像素影响");
        assert_eq!(
            buf[1], 0x0080_8080,
            "share 应混进备选格底层 RGB，alpha 留给收尾统一设置"
        );

        // 分支线仍用 false：遇到已画好的格底要让位，不覆盖。
        let mut buf = vec![0u32, 0x0029_2929];
        unsafe {
            LAYERED_BITS.with(|c| c.set(Some((buf.as_mut_ptr(), w, h))));
            composite_layered_mask(0, 0, &mask, w, h, 0x0080_8080, false);
            LAYERED_BITS.with(|c| c.set(None));
        }
        assert_eq!(buf[1], 0x0029_2929);
    }
}
