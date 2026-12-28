//! `tsf_com`: Windows TSF (Text Services Framework) 原生 COM 文本服务实现
//!
//! 架构（对齐 Rime 小狼毫 Weasel / 搜狗输入法客户端-服务端架构）：
//! 1. **进程内轻量 COM 客户端 (`ime_tsf_win.dll`)**：
//!    - 实现 `IClassFactory`、`ITfTextInputProcessorEx`、`ITfKeyEventSink`、`ITfEditSession` 原生 COM 接口虚表；
//!    - 实现 `DllRegisterServer` / `DllUnregisterServer`：写入 `HKLM\SOFTWARE\Classes\CLSID` 注册表项，
//!      并调用系统 `ITfInputProcessorProfiles`、`ITfInputProcessorProfileMgr` 与 `ITfCategoryMgr`
//!      将「Rust AI 拼音输入法」正式注册到 Windows 语言栏（`Win + Space` 可见、可选，兼容桌面与 UWP/Immersive 应用）。
//! 2. **原生光标定位 (`ITfContextView::GetTextExt`) 与原生文本上屏 (`ITfInsertAtSelection`)**：
//!    - 每次按键通过只读/读写 `ITfEditSession` 调用 `ITfContextView::GetTextExt` 获取目标应用真实的输入插入符屏幕像素坐标；
//!    - 通过本地回环 IPC (`127.0.0.1:18435`) 请求中央引擎服务 (`RustAI拼音输入法.exe`) 执行 57 万词库 + AI 重排并渲染候选窗；
//!    - 选词完成时通过 `ITfInsertAtSelection::InsertTextAtSelection` 将文本直接写入目标应用文档，告别 `SendInput` 模拟按键！

use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU8, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub const TSF_IPC_PORT: u16 = 18435;
/// 进程间窗口消息：由宿主进程内的 `ime_tsf_win.dll` 直接投递给状态栏窗口 (`RustAiGlobalImeStatusPillV1`)，
/// `w_param`: `1` = 激活 (`ActivateEx` / `OnSetFocus`), `0` = 停用 (`Deactivate`)；`l_param`: 宿主进程 `PID`
pub const WM_APP_TSF_TIP_STATE: u32 = 0x8000 + 0x7B;
/// 进程间窗口消息：当宿主进程内处于**可用文本输入上下文**（如游戏内已打开聊天框、未设置 `KEYBOARD_DISABLED`）
/// 且收到 `Shift` 按下时投递给中央服务，用于区分「全屏游戏内正常操作按 Shift」与「聊天输入框内单击 Shift 切换中英」
pub const WM_APP_TSF_SHIFT_ARMED: u32 = 0x8000 + 0x7C;
/// AppContainer 宿主内的 TSF DLL 把进程内量到的光标锚点报给桌面服务。
pub const WM_APP_TSF_OVERLAY_ANCHOR: u32 = 0x8000 + 0x80;
/// 宿主进程内 TSF 焦点丢失时通知中央服务：取消当前组合、收起候选窗。
/// 与 Tip State 不同，这条消息只清输入状态，不改变「本输入法在该进程是否激活」。
pub const WM_APP_TSF_CANCEL_COMPOSITION: u32 = 0x8000 + 0x81;

/// TSF 客户端与中央守护服务之间的 IPC 请求包
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TsfIpcRequest {
    /// `"test_key_down"` | `"key_down"` | `"key_up"` | `"activate"` | `"deactivate"`
    pub op: String,
    pub vk: u32,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub caret_x: i32,
    pub caret_y: i32,
    pub exe_name: String,
    /// 发起请求的宿主进程 ID（用于判断前台应用当前是否正在使用本输入法；旧版 DLL 不带此字段时为 0）
    #[serde(default)]
    pub pid: u32,
    /// 光标前的宿主文本（AI 整句打字的上文）。DLL 在宿主进程内读取并随 key_down 上报，
    /// 服务据此调用 `set_context_before_cursor`，让 PC 端模型能用宿主上文而非仅自身上屏历史。
    /// 旧版 DLL / 非 key_down 请求不带此字段，serde default 保持兼容。
    #[serde(default)]
    pub text_before: String,
    /// 宿主当前选中的文本（成对符号包裹选区用）。DLL 在只读 edit session 内读取，
    /// 旧版 DLL 不带此字段时为空串，退化为「无选区」。
    #[serde(default)]
    pub selected_text: String,
    /// 光标右侧的文本（跨过自动补出的右半时校验宿主未删改）。同上，缺省空串表示不提供。
    #[serde(default)]
    pub text_after: String,
}

/// 星语式候选词块（跨进程 IPC 用轻量子集）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TsfNovaAlternative {
    pub text: String,
    pub confidence: f32,
    /// 备选起始音节（句内字符下标）；旧版服务不带此字段时为 None（与词块同起点）。
    #[serde(default)]
    pub from: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TsfNovaBlock {
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub confidence: f32,
    #[serde(default)]
    pub alternatives: Vec<TsfNovaAlternative>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub corrected: bool,
    #[serde(default)]
    pub uncertain: bool,
}

/// 供宿主进程内 TSF 候选窗绘制的轻量候选数据。
///
/// 星语（Weasel/Nova）在 Immersive 宿主里用 in-process 面板解决 Z 序问题；
/// 本仓库照抄这条路线，服务把「正在拼写 + 候选列表」随响应回传给 DLL，
/// 由 DLL 在自己的进程里画候选窗，而不是让跨进程的 topmost 浮窗去压 Immersive 层。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TsfCandidateOverlay {
    pub visible: bool,
    pub preedit: String,
    pub candidates: Vec<String>,
    pub selected: usize,
    pub sentence: String,
    /// 候选窗在上下空间不足时可能只显示当前页的一段；记录段首下标以保持序号正确。
    #[serde(default)]
    pub candidate_start: usize,
    /// 进程内候选窗的外观（字号/行高/圆角）。老版本服务不推送这些字段，
    /// serde default 回落到星语蓝色主题默认值，保持向后兼容。
    #[serde(default)]
    pub appearance: OverlayAppearance,
    /// 预编辑区逐音节的显示文本，每项为 (显示文本, 是否活跃音节)。
    /// 与服务浮窗第一行的拼音音节一一对应：活跃音节画浅蓝底蓝字。
    #[serde(default)]
    pub preedit_spans: Vec<(String, bool)>,
    /// 每个音节内光标左侧的字符数（无光标为 None），与 `preedit_spans` 同下标。
    /// 进程内候选窗必须拿到它才能在左右方向键改拼音时画出插入光标；
    /// 老版本服务不推这个字段，serde default 回落为无光标。
    #[serde(default)]
    pub preedit_caret_chars: Vec<Option<usize>>,
    /// 每个音节是否已被手动锁定，与 `preedit_spans` 同下标。
    #[serde(default)]
    pub preedit_pinned: Vec<bool>,
    /// 整句预览分段：(片段文本, 是否为已手动锁定的词)。服务浮窗第 2 行用绿色标出锁定片段。
    #[serde(default)]
    pub sentence_parts: Vec<(String, bool)>,
    /// 「整句」预览行当前是否被选中（按 ↑ 选中），选中时整行高亮。
    #[serde(default)]
    pub sentence_selected: bool,
    /// 每条候选的注音提示（没有则为 None），与 `candidates` 同下标。
    #[serde(default)]
    pub candidate_hints: Vec<Option<String>>,
    /// 每条候选是否带 AI 标记（与 `candidates` 同下标）。
    #[serde(default)]
    pub candidate_ai: Vec<bool>,
    /// 每条候选的星语式词块（与 `candidates` 同下标）。老版本服务不推该字段。
    #[serde(default)]
    pub candidate_blocks: Vec<Vec<TsfNovaBlock>>,
    /// 当前页是否还有上一页 / 下一页（决定翻页箭头是否禁用）。
    #[serde(default)]
    pub has_prev_page: bool,
    #[serde(default)]
    pub has_next_page: bool,
    /// 当前有活跃音节（整句行显示 "↑ 整句" 提示）。
    #[serde(default)]
    pub sentence_active_syllable: bool,
    /// 星语整句面板：原始按键字母行（逐字符）。非空时宿主内候选窗改画整句面板。
    #[serde(default)]
    pub nova_letters: String,
    /// 星语整句面板：字母行光标字符位置。
    #[serde(default)]
    pub nova_cursor: usize,
    /// 星语整句面板：词块对应的按键字符区间，与 `candidate_blocks[selected]` 对齐。
    #[serde(default)]
    pub nova_key_ranges: Vec<(usize, usize)>,
    /// 星语整句面板：每个音节的按键字符数（用于字母行按音节分组留空隙）。
    #[serde(default)]
    pub nova_syllable_lens: Vec<usize>,
    /// 星语整句面板：用户点选焦点的词块字符区间 `(start,end)`。
    #[serde(default)]
    pub nova_focus_range: Option<(usize, usize)>,
}

/// 宿主内候选窗外观。字段直接对应「候选与界面」页里用户已设置的值，
/// 由服务随候选数据一起推给 DLL，让 in-process 候选窗和服务浮窗样式一致。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayAppearance {
    pub font_size: i32,
    pub preedit_font_size: i32,
    pub row_height: i32,
    pub corner_radius: i32,
    #[serde(default)]
    pub show_preedit: bool,
    /// 候选横排/竖排（对应设置里的「候选排列」）。默认横排。
    #[serde(default)]
    pub vertical: bool,
    /// 候选/预编辑字体族（对应设置里的「字体」）。空串表示默认 Microsoft YaHei UI。
    /// 之前没传这个字段，宿主内候选窗固定用雅黑，和服务浮窗设置的字体会不一致。
    #[serde(default)]
    pub font_family: String,
    /// 候选行之间的间距（对应设置「候选与界面」的行距）。旧服务不传时为 0，
    /// 共享布局按旧宿主内候选窗的 4px 兜底。
    #[serde(default)]
    pub row_spacing: i32,
    /// 候选窗主题 token（服务解析一次推给 DLL，两边用同一套配色绘制）。
    #[serde(default)]
    pub theme: crate::cand_theme::CandTheme,
    /// 候选栏显示模式（传统模式 / 整句输入模式）。旧服务不传时默认传统模式。
    #[serde(default)]
    pub candidate_mode: ime_session::CandidateMode,
}

impl Default for OverlayAppearance {
    fn default() -> Self {
        Self {
            font_size: 17,
            preedit_font_size: 15,
            row_height: 34,
            corner_radius: 6,
            show_preedit: true,
            vertical: false,
            font_family: "Microsoft YaHei UI".to_string(),
            row_spacing: 4,
            theme: crate::cand_theme::CandTheme::default(),
            candidate_mode: ime_session::CandidateMode::Traditional,
        }
    }
}

/// TSF 中央守护服务返回的响应包
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TsfIpcResponse {
    pub eaten: bool,
    pub commit_text: String,
    /// 是否优先通过原生 TSF 组合会话 (`StartComposition` -> `SetText` -> `EndComposition`) 提交上屏文本
    /// （全屏 / 无边框游戏场景下走原生 CUAS `WM_IME_COMPOSITION`，绕开部分游戏对 `SendInput` 的拦截）
    #[serde(default)]
    pub use_tsf_commit: bool,
    /// 进程内候选窗数据。老版本 DLL 没有这个字段，serde default 保持向后兼容。
    #[serde(default)]
    pub overlay: Option<TsfCandidateOverlay>,
    /// 上屏后光标相对移动的字符数：负值向左（成对符号居中 = -1）、正值向右（跨过右半 = +1）。
    /// 0 表示不移动。由 DLL 在宿主进程内用 TSF `ITfRange::ShiftStart` 完成，不注入按键。
    #[serde(default)]
    pub caret_delta: i32,
    /// 只移动光标、不写任何文本（`caret_delta != 0` 时用于「跨过」自动补出的右半）。
    #[serde(default)]
    pub caret_move_only: bool,
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GUID {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

pub type HRESULT = i32;
pub const S_OK: HRESULT = 0;
pub const S_FALSE: HRESULT = 1;
pub const E_NOINTERFACE: HRESULT = -2147467262i32; // 0x80004002
pub const E_POINTER: HRESULT = -2147467261i32;     // 0x80004003
pub const E_FAIL: HRESULT = -2147467259i32;        // 0x80004005
pub const CLASS_E_NOAGGREGATION: HRESULT = -2147221232i32; // 0x80040110
pub const CLASS_E_CLASSNOTAVAILABLE: HRESULT = -2147221231i32; // 0x80040111

/// 输入法 CLSID: `{8E7A9C12-4F5B-4D8A-9E2C-1B3D5F7A9E01}`
pub const CLSID_RUST_AI_IME: GUID = GUID {
    data1: 0x8E7A_9C12,
    data2: 0x4F5B,
    data3: 0x4D8A,
    data4: [0x9E, 0x2C, 0x1B, 0x3D, 0x5F, 0x7A, 0x9E, 0x01],
};

/// 输入法语言配置 Profile GUID: `{9F8B0D23-5A6C-4E9B-AF3D-2C4E6F8B0A12}`
pub const GUID_RUST_AI_PROFILE: GUID = GUID {
    data1: 0x9F8B_0D23,
    data2: 0x5A6C,
    data3: 0x4E9B,
    data4: [0xAF, 0x3D, 0x2C, 0x4E, 0x6F, 0x8B, 0x0A, 0x12],
};

// 标准 COM 与 Windows TSF (`msctf.h`) 接口 IID / CLSID
pub const IID_IUNKNOWN: GUID = GUID {
    data1: 0x0000_0000,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

pub const IID_ICLASS_FACTORY: GUID = GUID {
    data1: 0x0000_0001,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

pub const IID_ITF_TEXT_INPUT_PROCESSOR: GUID = GUID {
    data1: 0xAA80_E7F7,
    data2: 0x2021,
    data3: 0x11D2,
    data4: [0x93, 0xE0, 0x00, 0x60, 0xB0, 0x67, 0xB8, 0x6E],
};

pub const IID_ITF_TEXT_INPUT_PROCESSOR_EX: GUID = GUID {
    data1: 0x6E4E_2102,
    data2: 0xF9CD,
    data3: 0x433D,
    data4: [0xB4, 0x96, 0x30, 0x3C, 0xE0, 0x3A, 0x65, 0x07],
};

pub const IID_ITF_KEY_EVENT_SINK: GUID = GUID {
    data1: 0xAA80_E7F5,
    data2: 0x2021,
    data3: 0x11D2,
    data4: [0x93, 0xE0, 0x00, 0x60, 0xB0, 0x67, 0xB8, 0x6E],
};

pub const IID_ITF_EDIT_SESSION: GUID = GUID {
    data1: 0xAA80_E803,
    data2: 0x2021,
    data3: 0x11D2,
    data4: [0x93, 0xE0, 0x00, 0x60, 0xB0, 0x67, 0xB8, 0x6E],
};

pub const IID_ITF_KEYSTROKE_MGR: GUID = GUID {
    data1: 0xAA80_E7F0,
    data2: 0x2021,
    data3: 0x11D2,
    data4: [0x93, 0xE0, 0x00, 0x60, 0xB0, 0x67, 0xB8, 0x6E],
};

pub const IID_ITF_INSERT_AT_SELECTION: GUID = GUID {
    data1: 0x55CE_16BA,
    data2: 0x3014,
    data3: 0x41C1,
    data4: [0x9C, 0xEF, 0xFA, 0xDE, 0x14, 0x46, 0xAC, 0x6C],
};

pub const IID_ITF_SOURCE: GUID = GUID {
    data1: 0x4EA4_8A35,
    data2: 0x60AE,
    data3: 0x446F,
    data4: [0x8F, 0xD6, 0xE6, 0xA8, 0xD8, 0x24, 0x59, 0xF7],
};

pub const IID_ITF_THREAD_FOCUS_SINK: GUID = GUID {
    data1: 0xC0F1_DB0C,
    data2: 0x3A20,
    data3: 0x405C,
    data4: [0xA3, 0x03, 0x96, 0xB6, 0x01, 0x0A, 0x88, 0x5F],
};

pub const CLSID_TF_THREAD_MGR: GUID = GUID {
    data1: 0x529A_9E6B,
    data2: 0x6587,
    data3: 0x4F23,
    data4: [0xAB, 0x9E, 0x9C, 0x7D, 0x68, 0x3E, 0x3C, 0x50],
};

pub const IID_ITF_THREAD_MGR: GUID = GUID {
    data1: 0xAA80_E801,
    data2: 0x2021,
    data3: 0x11D2,
    data4: [0x93, 0xE0, 0x00, 0x60, 0xB0, 0x67, 0xB8, 0x6E],
};

pub const IID_ITF_COMPARTMENT_MGR: GUID = GUID {
    data1: 0x7DCF_57AC,
    data2: 0x18AD,
    data3: 0x438B,
    data4: [0x82, 0x4D, 0x97, 0x9B, 0xFF, 0xB7, 0x4B, 0x7C],
};

pub const IID_ITF_COMPARTMENT: GUID = GUID {
    data1: 0xBB08_F7A9,
    data2: 0x607A,
    data3: 0x4384,
    data4: [0x86, 0x23, 0x05, 0x68, 0x92, 0xB6, 0x43, 0x71],
};

pub const GUID_COMPARTMENT_KEYBOARD_DISABLED: GUID = GUID {
    data1: 0x71A5_B253,
    data2: 0x1951,
    data3: 0x466B,
    data4: [0x9F, 0xBC, 0x9C, 0x88, 0x08, 0xFA, 0x84, 0xF2],
};

pub const GUID_COMPARTMENT_EMPTYCONTEXT: GUID = GUID {
    data1: 0xD748_7DBF,
    data2: 0x804E,
    data3: 0x41C5,
    data4: [0x89, 0x4D, 0xAD, 0x96, 0xFD, 0x4E, 0xEA, 0x13],
};

pub const GUID_COMPARTMENT_KEYBOARD_OPENCLOSE: GUID = GUID {
    data1: 0x5827_3AAD,
    data2: 0x01BB,
    data3: 0x4164,
    data4: [0x95, 0xC6, 0x75, 0x5B, 0xA0, 0xB5, 0x16, 0x2D],
};

pub const IID_ITF_CONTEXT_COMPOSITION: GUID = GUID {
    data1: 0xD40C_8AAE,
    data2: 0xAC92,
    data3: 0x4FC7,
    data4: [0x9A, 0x11, 0x0E, 0xE0, 0xE2, 0x3A, 0xA3, 0x9B],
};

pub const IID_ITF_COMPOSITION: GUID = GUID {
    data1: 0x2016_8D64,
    data2: 0x5A8F,
    data3: 0x4A5A,
    data4: [0xB7, 0xBD, 0xCF, 0xA2, 0x9F, 0x4D, 0x0F, 0xD9],
};

pub const IID_ITF_COMPOSITION_SINK: GUID = GUID {
    data1: 0xA781_718C,
    data2: 0x579A,
    data3: 0x4B15,
    data4: [0xA2, 0x80, 0x32, 0xB8, 0x57, 0x7A, 0xCC, 0x5E],
};

pub const CLSID_TF_INPUT_PROCESSOR_PROFILES: GUID = GUID {
    data1: 0x33C5_3A50,
    data2: 0xF456,
    data3: 0x4884,
    data4: [0xB0, 0x49, 0x85, 0xFD, 0x64, 0x3E, 0xCF, 0xED],
};

pub const IID_ITF_INPUT_PROCESSOR_PROFILES: GUID = GUID {
    data1: 0x1F02_B6C5,
    data2: 0x7842,
    data3: 0x4EE6,
    data4: [0x8A, 0x0B, 0x9A, 0x24, 0x18, 0x3A, 0x95, 0xCA],
};

pub const IID_ITF_INPUT_PROCESSOR_PROFILE_MGR: GUID = GUID {
    data1: 0x71C6_E74C,
    data2: 0x0F28,
    data3: 0x11D8,
    data4: [0xA8, 0x2A, 0x00, 0x06, 0x5B, 0x84, 0x43, 0x5C],
};

pub const CLSID_TF_CATEGORY_MGR: GUID = GUID {
    data1: 0xA4B5_44A1,
    data2: 0x438D,
    data3: 0x4B41,
    data4: [0x93, 0x25, 0x86, 0x95, 0x23, 0xE2, 0xD6, 0xC7],
};

pub const IID_ITF_CATEGORY_MGR: GUID = GUID {
    data1: 0xC3AC_EFB5,
    data2: 0xF69D,
    data3: 0x4905,
    data4: [0x93, 0x8F, 0xFC, 0xAD, 0xCF, 0x4B, 0xE8, 0x30],
};

pub const GUID_TFCAT_TIP_KEYBOARD: GUID = GUID {
    data1: 0x3474_5C63,
    data2: 0xB2F0,
    data3: 0x4784,
    data4: [0x8B, 0x67, 0x5E, 0x12, 0xC8, 0x70, 0x1A, 0x31],
};

pub const GUID_TFCAT_TIPCAP_SECUREMODE: GUID = GUID {
    data1: 0x49D2_F9CF,
    data2: 0x1F5E,
    data3: 0x11D7,
    data4: [0xA6, 0xD3, 0x00, 0x06, 0x5B, 0x84, 0x43, 0x5C],
};

pub const GUID_TFCAT_TIPCAP_UIELEMENTENABLED: GUID = GUID {
    data1: 0x49D2_F9CE,
    data2: 0x1F5E,
    data3: 0x11D7,
    data4: [0xA6, 0xD3, 0x00, 0x06, 0x5B, 0x84, 0x43, 0x5C],
};

pub const GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT: GUID = GUID {
    data1: 0xCCF0_5DD7,
    data2: 0x4A87,
    data3: 0x11D7,
    data4: [0xA6, 0xE2, 0x00, 0x06, 0x5B, 0x84, 0x43, 0x5C],
};

pub const GUID_TFCAT_TIPCAP_COMLESS: GUID = GUID {
    data1: 0x3642_15D9,
    data2: 0x75BC,
    data3: 0x11D7,
    data4: [0xA6, 0xEF, 0x00, 0x06, 0x5B, 0x84, 0x43, 0x5C],
};

pub const GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT: GUID = GUID {
    data1: 0x13A0_16DF,
    data2: 0x560B,
    data3: 0x46CD,
    data4: [0x94, 0x7A, 0x4C, 0x3A, 0xF1, 0xE0, 0xE3, 0x5D],
};

pub const GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT: GUID = GUID {
    data1: 0x2550_4FB4,
    data2: 0x7BAB,
    data3: 0x4BC1,
    data4: [0x9C, 0x69, 0xCF, 0x81, 0x89, 0x0F, 0x0E, 0xF5],
};

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
pub struct TF_SELECTION {
    pub range: *mut ITfRange,
    pub style_ase: u32,
    pub style_interim_char: i32,
}

// ============================================================================
// 外部 COM 接口虚表声明 (`ITfThreadMgr`, `ITfKeystrokeMgr`, `ITfContext`, `ITfRange`, `ITfContextView`, `ITfInsertAtSelection`)
// ============================================================================

#[repr(C)]
pub struct IUnknownVtbl {
    pub query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    pub add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    pub release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
pub struct ITfKeystrokeMgrVtbl {
    pub base: IUnknownVtbl,
    pub advise_key_event_sink: unsafe extern "system" fn(*mut ITfKeystrokeMgr, u32, *mut c_void, i32) -> HRESULT,
    pub unadvise_key_event_sink: unsafe extern "system" fn(*mut ITfKeystrokeMgr, u32) -> HRESULT,
}

#[repr(C)]
pub struct ITfKeystrokeMgr {
    pub lp_vtbl: *const ITfKeystrokeMgrVtbl,
}

#[repr(C)]
pub struct ITfSourceVtbl {
    pub base: IUnknownVtbl,
    pub advise_sink: unsafe extern "system" fn(*mut ITfSource, *const GUID, *mut c_void, *mut u32) -> HRESULT,
    pub unadvise_sink: unsafe extern "system" fn(*mut ITfSource, u32) -> HRESULT,
}

#[repr(C)]
pub struct ITfSource {
    pub lp_vtbl: *const ITfSourceVtbl,
}

#[repr(C)]
pub struct ITfContextVtbl {
    pub base: IUnknownVtbl,
    pub request_edit_session: unsafe extern "system" fn(*mut ITfContext, u32, *mut c_void, u32, *mut HRESULT) -> HRESULT,
    pub in_write_session: unsafe extern "system" fn(*mut ITfContext, u32, *mut i32) -> HRESULT,
    pub get_selection: unsafe extern "system" fn(*mut ITfContext, u32, u32, u32, *mut TF_SELECTION, *mut u32) -> HRESULT,
    pub set_selection: unsafe extern "system" fn(*mut ITfContext, u32, u32, *const TF_SELECTION) -> HRESULT,
    pub get_start: unsafe extern "system" fn(*mut ITfContext, u32, *mut *mut ITfRange) -> HRESULT,
    pub get_end: unsafe extern "system" fn(*mut ITfContext, u32, *mut *mut ITfRange) -> HRESULT,
    pub get_active_view: unsafe extern "system" fn(*mut ITfContext, *mut *mut ITfContextView) -> HRESULT,
}

#[repr(C)]
pub struct ITfContext {
    pub lp_vtbl: *const ITfContextVtbl,
}

#[repr(C)]
pub struct ITfRangeVtbl {
    pub base: IUnknownVtbl,
    /// `ITfRange::GetText(ec, dwFlags, pchText, cchText, pcch)`：读纯文本时 dwFlags=0。
    pub get_text: unsafe extern "system" fn(*mut ITfRange, u32, u32, *mut u16, i32, *mut i32) -> HRESULT,
    pub set_text: unsafe extern "system" fn(*mut ITfRange, u32, u32, *const u16, i32) -> HRESULT,
    pub get_formatted_text: *const c_void,
    pub get_embedded: *const c_void,
    pub insert_embedded: *const c_void,
    /// `ITfRange::ShiftStart(ec, cchReq, pcch, pHalt)`：cchReq 为负时向左移动起点。
    pub shift_start: unsafe extern "system" fn(*mut ITfRange, u32, i32, *mut i32, *const c_void) -> HRESULT,
    /// `ITfRange::ShiftEnd(ec, cchReq, pcch, pHalt)`：cchReq 为正时向右移动终点。
    pub shift_end: unsafe extern "system" fn(*mut ITfRange, u32, i32, *mut i32, *const c_void) -> HRESULT,
    pub shift_start_to_range: *const c_void,
    pub shift_end_to_range: *const c_void,
    pub shift_start_region: *const c_void,
    pub shift_end_region: *const c_void,
    pub is_empty: *const c_void,
    pub collapse: unsafe extern "system" fn(*mut ITfRange, u32, u32) -> HRESULT,
}

#[repr(C)]
pub struct ITfRange {
    pub lp_vtbl: *const ITfRangeVtbl,
}

#[repr(C)]
pub struct ITfContextViewVtbl {
    pub base: IUnknownVtbl,
    pub get_range_from_point: *const c_void,
    pub get_text_ext: unsafe extern "system" fn(*mut ITfContextView, u32, *mut ITfRange, *mut RECT, *mut i32) -> HRESULT,
    pub get_screen_ext: unsafe extern "system" fn(*mut ITfContextView, *mut RECT) -> HRESULT,
    pub get_wnd: unsafe extern "system" fn(*mut ITfContextView, *mut isize) -> HRESULT,
}

#[repr(C)]
pub struct ITfContextView {
    pub lp_vtbl: *const ITfContextViewVtbl,
}

/// `ITfDocumentMgr` 只用 `GetTop` / `GetBase`，其余槽位保留占位。
///
/// 用途：桌面服务用低级键盘钩子吃掉了按键，宿主的消息队列根本收不到 WM_KEYDOWN，
/// 于是 `ITfKeyEventSink::OnKeyDown` 不会被调用。这时只能从 `ITfThreadMgr::GetFocus`
/// 反查当前文档管理器，再拿上下文 → 视图去量坐标。
#[repr(C)]
pub struct ITfDocumentMgrVtbl {
    pub base: IUnknownVtbl,
    pub create_context: *const c_void,
    pub push: *const c_void,
    pub pop: *const c_void,
    pub get_top: unsafe extern "system" fn(*mut c_void, *mut *mut ITfContext) -> HRESULT,
    pub get_base: unsafe extern "system" fn(*mut c_void, *mut *mut ITfContext) -> HRESULT,
    pub enum_contexts: *const c_void,
}

#[repr(C)]
pub struct ITfInsertAtSelectionVtbl {
    pub base: IUnknownVtbl,
    pub insert_text_at_selection: unsafe extern "system" fn(*mut ITfInsertAtSelection, u32, u32, *const u16, i32, *mut *mut ITfRange) -> HRESULT,
}

#[repr(C)]
pub struct ITfInsertAtSelection {
    pub lp_vtbl: *const ITfInsertAtSelectionVtbl,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VARIANT {
    pub vt: u16,
    pub w_reserved1: u16,
    pub w_reserved2: u16,
    pub w_reserved3: u16,
    #[cfg(target_pointer_width = "64")]
    pub data: [u64; 2],
    #[cfg(target_pointer_width = "32")]
    pub data: [u32; 2],
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<VARIANT>() == 24);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<VARIANT>() == 16);

const VT_I4: u16 = 3;

impl VARIANT {
    pub fn empty() -> Self {
        Self {
            vt: 0,
            w_reserved1: 0,
            w_reserved2: 0,
            w_reserved3: 0,
            data: [0, 0],
        }
    }

    pub fn from_i32(val: i32) -> Self {
        let mut v = Self::empty();
        v.vt = VT_I4;
        #[cfg(target_pointer_width = "64")]
        {
            v.data[0] = (val as u32) as u64;
        }
        #[cfg(target_pointer_width = "32")]
        {
            v.data[0] = val as u32;
        }
        v
    }

    pub fn as_i32(&self) -> Option<i32> {
        if self.vt == VT_I4 {
            Some((self.data[0] as u32) as i32)
        } else {
            None
        }
    }
}

#[repr(C)]
pub struct ITfCompartmentVtbl {
    pub base: IUnknownVtbl,
    /// `msctf.idl`: `SetValue` 在 vtable 索引 3，`GetValue` 在索引 4
    pub set_value: unsafe extern "system" fn(*mut ITfCompartment, u32, *const VARIANT) -> HRESULT,
    pub get_value: unsafe extern "system" fn(*mut ITfCompartment, *mut VARIANT) -> HRESULT,
}

#[repr(C)]
pub struct ITfCompartment {
    pub lp_vtbl: *const ITfCompartmentVtbl,
}

#[repr(C)]
pub struct ITfCompartmentMgrVtbl {
    pub base: IUnknownVtbl,
    pub get_compartment: unsafe extern "system" fn(
        *mut ITfCompartmentMgr,
        *const GUID,
        *mut *mut ITfCompartment,
    ) -> HRESULT,
    pub clear_compartment: unsafe extern "system" fn(*mut ITfCompartmentMgr, u32, *const GUID) -> HRESULT,
    pub enum_compartments: *const c_void,
}

#[repr(C)]
pub struct ITfCompartmentMgr {
    pub lp_vtbl: *const ITfCompartmentMgrVtbl,
}

#[repr(C)]
pub struct ITfThreadMgrVtbl {
    pub base: IUnknownVtbl,
    pub activate: unsafe extern "system" fn(*mut ITfThreadMgr, *mut u32) -> HRESULT,
    pub deactivate: unsafe extern "system" fn(*mut ITfThreadMgr) -> HRESULT,
    pub create_document_mgr: unsafe extern "system" fn(*mut ITfThreadMgr, *mut *mut c_void) -> HRESULT,
    pub enum_document_mgrs: *const c_void,
    pub get_focus: unsafe extern "system" fn(*mut ITfThreadMgr, *mut *mut c_void) -> HRESULT,
    pub set_focus: unsafe extern "system" fn(*mut ITfThreadMgr, *mut c_void) -> HRESULT,
    pub associate_focus: *const c_void,
    pub is_thread_focus: *const c_void,
    pub get_function_provider: *const c_void,
    pub enum_function_providers: *const c_void,
    pub get_global_compartment: unsafe extern "system" fn(
        *mut ITfThreadMgr,
        *mut *mut ITfCompartmentMgr,
    ) -> HRESULT,
}

#[repr(C)]
pub struct ITfThreadMgr {
    pub lp_vtbl: *const ITfThreadMgrVtbl,
}

#[repr(C)]
pub struct ITfCompositionVtbl {
    pub base: IUnknownVtbl,
    pub get_range: unsafe extern "system" fn(*mut ITfComposition, *mut *mut ITfRange) -> HRESULT,
    pub shift_start: *const c_void,
    pub shift_end: *const c_void,
    pub end_composition: unsafe extern "system" fn(*mut ITfComposition, u32) -> HRESULT,
}

#[repr(C)]
pub struct ITfComposition {
    pub lp_vtbl: *const ITfCompositionVtbl,
}

#[repr(C)]
pub struct ITfContextCompositionVtbl {
    pub base: IUnknownVtbl,
    pub start_composition: unsafe extern "system" fn(
        *mut ITfContextComposition,
        u32,
        *mut ITfRange,
        *mut c_void,
        *mut *mut ITfComposition,
    ) -> HRESULT,
    pub enum_compositions: *const c_void,
    pub find_composition: *const c_void,
    pub take_ownership: *const c_void,
}

#[repr(C)]
pub struct ITfContextComposition {
    pub lp_vtbl: *const ITfContextCompositionVtbl,
}

#[repr(C)]
struct ITfCompositionSinkVtbl {
    base: IUnknownVtbl,
    on_composition_terminated: unsafe extern "system" fn(*mut c_void, u32, *mut ITfComposition) -> HRESULT,
}

#[repr(C)]
struct StaticCompositionSink {
    lp_vtbl: *const ITfCompositionSinkVtbl,
}

unsafe impl Sync for StaticCompositionSink {}

unsafe extern "system" fn comp_sink_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || riid.is_null() {
        return E_POINTER;
    }
    let iid = &*riid;
    if *iid == IID_IUNKNOWN || *iid == IID_ITF_COMPOSITION_SINK {
        *ppv = this;
        S_OK
    } else {
        *ppv = null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn comp_sink_add_ref(_this: *mut c_void) -> u32 {
    2
}

unsafe extern "system" fn comp_sink_release(_this: *mut c_void) -> u32 {
    1
}

unsafe extern "system" fn comp_sink_on_terminated(
    _this: *mut c_void,
    _ec_write: u32,
    _comp: *mut ITfComposition,
) -> HRESULT {
    S_OK
}

static COMP_SINK_VTBL: ITfCompositionSinkVtbl = ITfCompositionSinkVtbl {
    base: IUnknownVtbl {
        query_interface: comp_sink_qi,
        add_ref: comp_sink_add_ref,
        release: comp_sink_release,
    },
    on_composition_terminated: comp_sink_on_terminated,
};

static STATIC_COMP_SINK: StaticCompositionSink = StaticCompositionSink {
    lp_vtbl: &COMP_SINK_VTBL,
};

#[repr(C)]
pub struct ITfInputProcessorProfilesVtbl {
    pub base: IUnknownVtbl,
    pub register: unsafe extern "system" fn(*mut ITfInputProcessorProfiles, *const GUID) -> HRESULT,
    pub unregister: unsafe extern "system" fn(*mut ITfInputProcessorProfiles, *const GUID) -> HRESULT,
    pub add_language_profile: unsafe extern "system" fn(
        *mut ITfInputProcessorProfiles,
        *const GUID,
        u16,
        *const GUID,
        *const u16,
        u32,
        *const u16,
        u32,
        u32,
    ) -> HRESULT,
    pub remove_language_profile: unsafe extern "system" fn(*mut ITfInputProcessorProfiles, *const GUID, u16, *const GUID) -> HRESULT,
    pub enum_input_processor_info: *const c_void,
    pub get_default_language_profile: *const c_void,
    pub set_default_language_profile: unsafe extern "system" fn(*mut ITfInputProcessorProfiles, u16, *const GUID, *const GUID) -> HRESULT,
    pub activate_language_profile: unsafe extern "system" fn(*mut ITfInputProcessorProfiles, *const GUID, u16, *const GUID) -> HRESULT,
    pub get_active_language_profile: *const c_void,
    pub get_language_profile_description: *const c_void,
    pub get_current_language: *const c_void,
    pub change_current_language: *const c_void,
    pub get_language_list: *const c_void,
    pub enum_language_profiles: *const c_void,
    pub enable_language_profile: unsafe extern "system" fn(*mut ITfInputProcessorProfiles, *const GUID, u16, *const GUID, i32) -> HRESULT,
    pub is_enabled_language_profile: *const c_void,
    pub enable_language_profile_by_default: unsafe extern "system" fn(*mut ITfInputProcessorProfiles, *const GUID, u16, *const GUID, i32) -> HRESULT,
}

#[repr(C)]
pub struct ITfInputProcessorProfiles {
    pub lp_vtbl: *const ITfInputProcessorProfilesVtbl,
}

#[repr(C)]
pub struct ITfCategoryMgrVtbl {
    pub base: IUnknownVtbl,
    pub register_category: unsafe extern "system" fn(*mut ITfCategoryMgr, *const GUID, *const GUID, *const GUID) -> HRESULT,
    pub unregister_category: unsafe extern "system" fn(*mut ITfCategoryMgr, *const GUID, *const GUID, *const GUID) -> HRESULT,
}

#[repr(C)]
pub struct ITfCategoryMgr {
    pub lp_vtbl: *const ITfCategoryMgrVtbl,
}

#[allow(dead_code)]
const TF_ES_ASYNCDONTCARE: u32 = 0x0;
const TF_ES_SYNC: u32 = 0x1;
const TF_ES_READ: u32 = 0x2;
const TF_ES_READWRITE: u32 = 0x6;
const TF_IAS_QUERYONLY: u32 = 0x2;
const TF_DEFAULT_SELECTION: u32 = 0xFFFF_FFFF;
const TF_ANCHOR_START: u32 = 0;
const TF_ANCHOR_END: u32 = 1;
const TF_AE_NONE: u32 = 0;
/// TS_E_NOLAYOUT：宿主把文本排版延迟到 edit session 结束后，需要异步重试一次。
const TS_E_NOLAYOUT: i32 = 0x8004_0218u32 as i32;

static DLL_REF_COUNT: AtomicI32 = AtomicI32::new(0);
/// 当前宿主进程内本输入法 TSF TIP 是否处于激活态（`> 0` 激活，`0` 停用）。
/// 导出为具名符号 `RUST_AI_IME_ACTIVE_TIP_COUNT`，供中央守护服务在 `SearchHost.exe` 等 AppContainer
/// 网络隔离宿主中通过 `ReadProcessMemory` 微秒级读取真实输入法激活状态。
#[export_name = "RUST_AI_IME_ACTIVE_TIP_COUNT"]
pub static ACTIVE_TIP_COUNT: AtomicI32 = AtomicI32::new(0);
static LAST_CARET_RECT: Mutex<(i32, i32)> = Mutex::new((0, 0));
/// 最近一次在宿主只读 edit session 内读到的「光标前文本」，随 key_down 上报给中央服务
/// 作为 AI 整句打分的上文。只在宿主 GUI 线程的 edit session 内写入，读取时取快照。
static LAST_TEXT_BEFORE: Mutex<String> = Mutex::new(String::new());
/// 宿主当前选区文本（成对符号包裹选区用），随光标前文本同一次只读 edit session 读出
static LAST_SELECTED_TEXT: Mutex<String> = Mutex::new(String::new());
/// 光标右侧一小段文本（跨过自动补出的右半时校验宿主未删改）
static LAST_TEXT_AFTER: Mutex<String> = Mutex::new(String::new());
/// 最近一次光标坐标是否来自真实插入符测量，而不是窗口兜底（win_fallback）。
/// 兜底坐标只是「窗口左+24, 底-60」，开始菜单/WorkBuddy 拿它当真实光标会让
/// 候选栏钉死在窗口角上，并且服务侧探到的真实坐标永远被宿主锚点压住。
static LAST_CARET_AUTHORITATIVE: AtomicBool = AtomicBool::new(false);
/// 上次同步查询遇到 TS_E_NOLAYOUT 或只拿到兜底坐标：编辑会话退出后补一次异步查询。
static TSF_CARET_RETRY: AtomicBool = AtomicBool::new(false);
static LOCAL_SHIFT_TAP_ARMED: AtomicBool = AtomicBool::new(false);
static COMMIT_POLLER_STARTED: AtomicBool = AtomicBool::new(false);
/// 最近一次 `OnTestKeyDown` 的判定结果：`OnKeyDown` 遇到 IPC 超时时据此保持
/// 「已被本输入法认领的键必须继续吃掉」，避免已认领的字母既被服务处理又漏进宿主文档。
static LOCAL_KEY_TEST_VK: AtomicU32 = AtomicU32::new(0);
static LOCAL_KEY_TEST_EATEN: AtomicBool = AtomicBool::new(false);

/// TIP 激活时缓存的 `ITfThreadMgr` 裸指针（已 AddRef），供
/// `measure_anchor_from_thread_mgr()` 在**没有按键**的情况下反查焦点上下文。
///
/// 为什么要缓存：服务侧的低级键盘钩子把字母键吃掉了（`CallNextHookEx` 不调、返回 1），
/// 按键不会进入宿主消息队列，`ITfKeyEventSink::OnKeyDown` 因此一次都不会被调用。
/// 实测日志：开始菜单里只有在 `eat=false` 的键（Ctrl、非组合态的退格）之后才会冒出
/// `host anchor (...)` —— 这也正好解释了用户说的「按一下 Ctrl 位置就对了」。
static TIP_THREAD_MGR: AtomicUsize = AtomicUsize::new(0);
/// TIP 对象指针（`TsfTextServiceCom`，即各 sink 的 `this`）。
/// `measure_anchor_from_thread_mgr()` 需要它才能调 `update_caret_from_context`
/// 复用那套多级光标查询（`RequestEditSession` 需要 `client_id`）。
static TIP_THIS: AtomicUsize = AtomicUsize::new(0);
/// 最近一次光标坐标来自哪一级回退。只在排查时用（写进 `ime_inproc_debug.log`），
/// 因为「同一台机器同一位置，有时对有时错」只能靠它区分是哪条分支在作怪。
static LAST_CARET_SOURCE: AtomicU8 = AtomicU8::new(SRC_NONE);

/// 用同一 GUI 线程的 Win32 插入符矩形校正 TSF `GetTextExt` 返回的矩形。
///
/// Windows 11 记事本（RichEdit）返回的 `GetTextExt` 矩形高度约是真实插入符高度的
/// 1.8 倍（实测 71px vs Win32 插入符 39px）：有文字的行底边恰好对，换行后的空行
/// 底边会多出约半行（候选窗显得低一行）；行内已有文字后又能对齐。
/// Win32 插入符矩形（`GetGUIThreadInfo`）始终是真实行高与位置，因此仅当两者
/// 横向对齐、Win32 矩形完全落在 TSF 矩形内且 TSF 高度明显偏大时才采用它，
/// 不维护 Win32 caret 的宿主（Chromium/Electron 等）不受影响。
unsafe fn refine_caret_rect_with_sys(rc: &mut [i32; 4]) -> bool {
    let tsf_h = rc[3] - rc[1];
    if tsf_h < 4 {
        return false;
    }
    let Some(sc) = system_caret_screen_rect() else {
        return false;
    };
    let sys_h = sc[3] - sc[1];
    if sys_h < 4 || tsf_h <= sys_h * 3 / 2 {
        return false;
    }
    let x_tol = (sys_h / 2).max(8);
    if (sc[0] - rc[0]).abs() > x_tol {
        return false;
    }
    if sc[1] < rc[1] - 8 || sc[3] > rc[3] + 8 {
        return false;
    }
    debug_log_caret_rect(
        &format!("sys_caret_override(sys_h={})", sys_h),
        &sc,
        true,
    );
    *rc = sc;
    true
}
const SRC_NONE: u8 = 0;
const SRC_TEXT_EXT_CARET: u8 = 1;
const SRC_TEXT_EXT_SELECTION: u8 = 2;
const SRC_SYS_CARET: u8 = 3;
const SRC_GET_CARET_POS: u8 = 4;
const SRC_ZERO_HEIGHT: u8 = 5;
const SRC_SCREEN_EXT: u8 = 6;
const SRC_WIN_FALLBACK: u8 = 7;

/// 最近一次光标坐标的来源标签，供进程内 UI 的日志打印。
pub fn last_caret_source() -> &'static str {
    match LAST_CARET_SOURCE.load(Ordering::Relaxed) {
        SRC_TEXT_EXT_CARET => "text_ext_caret",
        SRC_TEXT_EXT_SELECTION => "text_ext_selection",
        SRC_SYS_CARET => "sys_caret",
        SRC_GET_CARET_POS => "get_caret_pos",
        SRC_ZERO_HEIGHT => "zero_height",
        SRC_SCREEN_EXT => "screen_ext",
        SRC_WIN_FALLBACK => "win_fallback",
        _ => "none",
    }
}

/// Win32 `KEYBDINPUT`（`dwExtraInfo` 为指针宽度，兼容 x64 与 x86 32 位 DLL）
#[cfg(target_os = "windows")]
#[repr(C)]
struct KEYBDINPUT {
    w_vk: u16,
    w_scan: u16,
    dw_flags: u32,
    time: u32,
    dw_extra_info: usize,
}

/// Win32 `INPUT`：联合体大小由 `MOUSEINPUT` 决定，比 `KEYBDINPUT` 多 8 字节（x64 共 40 字节，x86 共 28 字节）
#[cfg(target_os = "windows")]
#[repr(C)]
struct INPUT {
    input_type: u32,
    ki: KEYBDINPUT,
    _pad_union: [u8; 8],
}
#[cfg(target_os = "windows")]
impl INPUT {
    fn unicode(unit: u16, dw_flags: u32) -> Self {
        INPUT {
            input_type: 1, // INPUT_KEYBOARD
            ki: KEYBDINPUT { w_vk: 0, w_scan: unit, dw_flags, time: 0, dw_extra_info: 0 },
            _pad_union: [0; 8],
        }
    }
}
#[cfg(all(target_os = "windows", target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<INPUT>() == 40);
#[cfg(all(target_os = "windows", target_pointer_width = "32"))]
const _: () = assert!(std::mem::size_of::<INPUT>() == 28);

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
extern "system" {
    fn GetModuleFileNameW(h_module: isize, lp_filename: *mut u16, n_size: u32) -> u32;
    fn GetModuleHandleExW(dw_flags: u32, lp_module_name: *const u16, ph_module: *mut isize) -> i32;
    fn OpenMutexW(dw_desired_access: u32, b_inherit_handle: i32, lp_name: *const u16) -> isize;
    fn CloseHandle(h_object: isize) -> i32;
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> isize;
    fn GetProcAddress(h_module: isize, lp_proc_name: *const u8) -> *const c_void;
    fn FreeLibrary(h_lib_module: isize) -> i32;
}

#[cfg(target_os = "windows")]
#[link(name = "user32")]
extern "system" {
    fn GetKeyState(n_virt_key: i32) -> i16;
    fn SendInput(c_inputs: u32, p_inputs: *const INPUT, cb_size: i32) -> u32;
    fn GetForegroundWindow() -> isize;
    fn GetWindowThreadProcessId(h_wnd: isize, lpdw_process_id: *mut u32) -> u32;
    fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> isize;
    fn PostMessageW(h_wnd: isize, msg: u32, w_param: usize, l_param: isize) -> i32;
}

#[cfg(target_os = "windows")]
#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> HRESULT;
    fn CoUninitialize();
    fn CoCreateInstance(
        rclsid: *const GUID,
        p_unk_outer: *mut c_void,
        dw_cls_context: u32,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT;
}

#[cfg(target_os = "windows")]
#[link(name = "oleaut32")]
extern "system" {
    fn VariantClear(pvarg: *mut VARIANT) -> HRESULT;
}

#[cfg(target_os = "windows")]
#[link(name = "advapi32")]
extern "system" {
    fn RegCreateKeyExW(
        h_key: isize,
        lp_sub_key: *const u16,
        reserved: u32,
        lp_class: *const u16,
        dw_options: u32,
        sam_desired: u32,
        lp_security_attributes: *const c_void,
        phk_result: *mut isize,
        lpdw_disposition: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        h_key: isize,
        lp_value_name: *const u16,
        reserved: u32,
        dw_type: u32,
        lp_data: *const u8,
        cb_data: u32,
    ) -> i32;
    fn RegCloseKey(h_key: isize) -> i32;
    fn RegDeleteTreeW(h_key: isize, lp_sub_key: *const u16) -> i32;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn current_exe_basename() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_default()
}

/// 当前宿主进程本身是不是壳层 AppContainer 组件（开始菜单 / 搜索 / 锁屏）。
///
/// 进程内候选窗用这个判断要不要走「主动量锚点」那条路：只有壳层宿主会被服务
/// 吃掉按键，也只有它们需要绕开 `OnKeyDown`。普通桌面程序千万别走
/// `GetScreenExt` —— 那是整个编辑区矩形，拿它的下沿当光标会飘到窗口底部。
///
/// 结果按进程缓存：进程名不会变，而这条判断现在位于每次按键的热路径上
/// （`set_host_anchor_with_owner_ex` 用它决定要不要写锚点缓存）。
pub fn is_current_process_shell_host() -> bool {
    static CACHED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| is_shell_appcontainer_host(&current_exe_basename()))
}

/// 判断宿主进程是否为受 Windows AppContainer 沙箱网络隔离及 DWM Immersive 层级限制的系统壳层组件
/// （如 Win11 搜索 `SearchHost.exe`、开始菜单 `StartMenuExperienceHost.exe` 等）。
/// 在这些进程内，本 TSF DLL 保持激活以接管系统输入法焦点（防止系统回退到微软拼音/小狼毫），
/// 同时将按键拦截与上屏交由桌面会话的中央守护服务直接完成，彻底绕开 AppContainer 环回网络限制！
pub fn is_shell_appcontainer_host(exe_name: &str) -> bool {
    let lower = exe_name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "searchhost.exe"
            | "startmenuexperiencehost.exe"
            | "shellexperiencehost.exe"
            | "searchapp.exe"
            | "searchui.exe"
            | "textinputhost.exe"
            | "lockapp.exe"
    )
}

/// 为输入法安装目录授予 ALL APPLICATION PACKAGES (`S-1-15-2-1`) 与 ALL RESTRICTED APPLICATION PACKAGES (`S-1-15-2-2`)/// 的读取与执行权限，确保 `SearchHost.exe` / `StartMenuExperienceHost.exe` 等 AppContainer 进程可正常加载 `ime_tsf_win.dll`
pub fn ensure_appcontainer_dir_acl(dir: &std::path::Path) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("icacls.exe")
            .arg(dir)
            .args([
                "/grant",
                "*S-1-15-2-1:(OI)(CI)(RX)",
                "*S-1-15-2-2:(OI)(CI)(RX)",
                "*S-1-5-32-545:(OI)(CI)(RX)",
                "/T",
                "/Q",
            ])
            .creation_flags(0x0800_0000)
            .status();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = dir;
    }
}

/// 向中央守护服务 (`127.0.0.1:18435`) 发送一次 IPC 请求并等待响应（短超时，用于轮询/焦点类请求）
pub fn send_tsf_ipc(req: &TsfIpcRequest) -> Option<TsfIpcResponse> {
    send_tsf_ipc_with_timeout(req, 150)
}

/// 带自定义读超时的 IPC。
///
/// 按键（`test_key_down` / `key_down`）必须用足够宽的超时：服务端处理一次按键要跑规则解码、
/// Nova 调度、视图模型构建，还要与主线程的 `sync_ui_windows` 争 `GLOBAL_STATE` 锁；偶发
/// 100–300ms 很正常。超时后若直接返回 `eaten=0`，服务其实已经处理了该键，宿主又收到一个
/// 字母，表现为「编码栏有它、光标处也漏出同一个字母」。
pub fn send_tsf_ipc_with_timeout(req: &TsfIpcRequest, read_timeout_ms: u64) -> Option<TsfIpcResponse> {
    let addr = SocketAddr::from(([127, 0, 0, 1], TSF_IPC_PORT));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(100)).ok()?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(read_timeout_ms)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));

    let mut payload = serde_json::to_string(req).ok()?;
    payload.push('\n');
    stream.write_all(payload.as_bytes()).ok()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    serde_json::from_str::<TsfIpcResponse>(line.trim()).ok()
}

// ============================================================================
// 1. ITfEditSession 实现（用于在目标应用程序中查询精确光标位置 & 直接插入上屏文本）
// ============================================================================

#[repr(C)]
struct TsfEditSessionVtbl {
    base: IUnknownVtbl,
    do_edit_session: unsafe extern "system" fn(*mut TsfEditSessionCom, u32) -> HRESULT,
}

#[repr(C)]
struct TsfEditSessionCom {
    lp_vtbl: *const TsfEditSessionVtbl,
    ref_count: AtomicU32,
    context: *mut ITfContext,
    commit_text: String,
    query_caret_only: bool,
    /// 上屏后（或仅移动光标时）光标相对移动的字符数，负值向左、正值向右。
    caret_delta: i32,
    /// 为 true 时不写文本，只按 caret_delta 移动光标（跨过自动补出的右半）。
    caret_move_only: bool,
    committed_via_tsf: AtomicBool,
}

static EDIT_SESSION_VTBL: TsfEditSessionVtbl = TsfEditSessionVtbl {
    base: IUnknownVtbl {
        query_interface: edit_session_qi,
        add_ref: edit_session_add_ref,
        release: edit_session_release,
    },
    do_edit_session: edit_session_do,
};

impl TsfEditSessionCom {
    unsafe fn new_boxed(context: *mut ITfContext, commit_text: String, query_caret_only: bool) -> *mut Self {
        if !context.is_null() {
            ((*(*context).lp_vtbl).base.add_ref)(context as *mut c_void);
        }
        let b = Box::new(Self {
            lp_vtbl: &EDIT_SESSION_VTBL,
            ref_count: AtomicU32::new(1),
            context,
            commit_text,
            query_caret_only,
            caret_delta: 0,
            caret_move_only: false,
            committed_via_tsf: AtomicBool::new(false),
        });
        Box::into_raw(b)
    }
}

unsafe extern "system" fn edit_session_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || riid.is_null() {
        return E_POINTER;
    }
    let iid = &*riid;
    if *iid == IID_IUNKNOWN || *iid == IID_ITF_EDIT_SESSION {
        *ppv = this;
        edit_session_add_ref(this);
        S_OK
    } else {
        *ppv = null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn edit_session_add_ref(this: *mut c_void) -> u32 {
    let obj = &*(this as *mut TsfEditSessionCom);
    obj.ref_count.fetch_add(1, Ordering::SeqCst) + 1
}

unsafe extern "system" fn edit_session_release(this: *mut c_void) -> u32 {
    let obj = &mut *(this as *mut TsfEditSessionCom);
    let prev = obj.ref_count.fetch_sub(1, Ordering::SeqCst);
    if prev == 1 {
        if !obj.context.is_null() {
            ((*(*obj.context).lp_vtbl).base.release)(obj.context as *mut c_void);
        }
        drop(Box::from_raw(this as *mut TsfEditSessionCom));
        0
    } else {
        prev - 1
    }
}

/// 宿主自己用 Win32 Caret API 画出来的插入符，换算到屏幕坐标。
///
/// 调用点必须在**宿主的 GUI 线程**上（`edit_session_do` 由 `ITfContext::RequestEditSession`
/// 同步投递到该线程执行，正好满足），这样 `GetCurrentThreadId()` 就是宿主线程，
/// `hwndCaret` / `rcCaret` 才是宿主的插入点。
///
/// `MapWindowPoints` 一次搬运整个矩形（两个点），比只搬一个角更稳：
/// 顺带把客户区原点和 DPI 缩放都算进去。
unsafe fn system_caret_screen_rect() -> Option<[i32; 4]> {
    #[repr(C)]
    struct GuiThreadInfo {
        cb_size: u32,
        flags: u32,
        hwnd_active: isize,
        hwnd_focus: isize,
        hwnd_capture: isize,
        hwnd_menu_owner: isize,
        hwnd_move_size: isize,
        hwnd_caret: isize,
        rc_caret: [i32; 4],
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetGUIThreadInfo(id_thread: u32, pgui: *mut GuiThreadInfo) -> i32;
        fn MapWindowPoints(
            hwnd_from: isize,
            hwnd_to: isize,
            lp_points: *mut i32,
            c_points: u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    let mut gti: GuiThreadInfo = std::mem::zeroed();
    gti.cb_size = std::mem::size_of::<GuiThreadInfo>() as u32;
    if GetGUIThreadInfo(GetCurrentThreadId(), &mut gti) == 0 || gti.hwnd_caret == 0 {
        return None;
    }
    // rcCaret 就是 4 个 i32，可以整体当 2 个点搬
    let mut pts = gti.rc_caret;
    // 返回 0 只表示「没有点发生位移」，不是失败，所以不判返回值
    MapWindowPoints(gti.hwnd_caret, 0 /* HWND_DESKTOP */, pts.as_mut_ptr(), 2);
    // 高度为 0 的光标矩形无法用来定位候选窗
    if pts[3] <= pts[1] {
        return None;
    }
    Some(pts)
}

unsafe fn system_caret_screen_point() -> Option<(i32, i32)> {
    system_caret_screen_rect().map(|pts| (pts[0], pts[3]))
}

/// 取当前文本上下文对应的宿主窗口（active view 的 GA_ROOT），用于 DPI 换算与坐标校验。
#[cfg(target_os = "windows")]
unsafe fn caret_ref_window(ctx: *mut ITfContext) -> isize {
    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> isize;
        fn GetAncestor(h_wnd: isize, ga_flags: u32) -> isize;
    }
    if ctx.is_null() {
        return GetForegroundWindow();
    }
    let mut view: *mut ITfContextView = null_mut();
    let mut wnd = 0isize;
    if ((*(*ctx).lp_vtbl).get_active_view)(ctx, &mut view) == S_OK && !view.is_null() {
        ((*(*view).lp_vtbl).get_wnd)(view, &mut wnd);
        ((*(*view).lp_vtbl).base.release)(view as *mut c_void);
    }
    if wnd == 0 {
        return GetForegroundWindow();
    }
    let root = GetAncestor(wnd, 2 /* GA_ROOT */);
    if root != 0 { root } else { wnd }
}

/// 记录一次 `GetTextExt` 原始矩形，便于排查高 DPI / 换行后的锚点偏差。
fn debug_log_caret_rect(src: &str, rc: &[i32; 4], clamped: bool) {
    #[cfg(target_os = "windows")]
    crate::inproc_ui::debug_log_overlay(&format!(
        "caret rect src={} rc=({},{},{},{}) h={} clamped={}",
        src,
        rc[0],
        rc[1],
        rc[2],
        rc[3],
        rc[3] - rc[1],
        clamped
    ));
}

/// 星语式多级光标锚点查询（在宿主 GUI 线程的 edit session 内执行）。
///
/// 与 `WeaselTSF::_QueryCompositionPositionSync` 对齐：
/// 1. `ITfContextView::GetTextExt` 查折叠到起点的选区；
/// 2. 失败 / 零高度时用未折叠的完整选区再查一次（很多宿主只给整段排版）；
/// 3. 回退 Win32 caret（`GUITHREADINFO`）、`GetFocus+GetCaretPos`、零高度 TSF 坐标、
///    最后兜底前景窗口底部（星语 `win_fallback`）；
/// 4. 剔除 `(0,0)` / 窗口角点这类假坐标（星语 `is_corner_point`）；
/// 5. `TS_E_NOLAYOUT` 标记调用方补一次异步 edit session；
/// 6. **LogicalToPhysicalPointForPerMonitorDPI**：DPI 未感知宿主给出的是逻辑坐标，
///    必须按宿主窗口换算成物理像素，否则候选窗会偏移到错误位置（星语
///    `_SetCompositionPosition` 的 OOP 分支做的正是这一步）。
unsafe fn query_caret_multilevel(
    ctx: *mut ITfContext,
    ec: u32,
) -> (Option<(i32, i32)>, bool, bool) {
    #[link(name = "user32")]
    extern "system" {
        fn LogicalToPhysicalPointForPerMonitorDPI(hwnd: isize, lp_point: *mut i32) -> i32;
    }
    let (raw, need_retry, authoritative) = query_caret_multilevel_raw(ctx, ec);
    let converted = raw.map(|(x, y)| {
        let hwnd = caret_ref_window(ctx);
        if hwnd == 0 {
            return (x, y);
        }
        let mut pt = [x, y];
        if LogicalToPhysicalPointForPerMonitorDPI(hwnd, pt.as_mut_ptr()) != 0 {
            (pt[0], pt[1])
        } else {
            (x, y)
        }
    });
    (converted, need_retry, authoritative)
}

/// 实际的多级查询（返回宿主坐标系原始点；DPI 换算由外层负责）。
/// 第三个返回值表示坐标是否来自真实插入符，而不是窗口兜底。
unsafe fn query_caret_multilevel_raw(
    ctx: *mut ITfContext,
    ec: u32,
) -> (Option<(i32, i32)>, bool, bool) {
    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> isize;
        fn GetWindowRect(h_wnd: isize, lp_rect: *mut i32) -> i32;
        fn GetAncestor(h_wnd: isize, ga_flags: u32) -> isize;
        fn GetFocus() -> isize;
        fn GetCaretPos(lp_point: *mut i32) -> i32;
        fn ClientToScreen(h_wnd: isize, lp_point: *mut i32) -> i32;
    }

    // 宿主窗口范围（用于剔除「窗口外/角点」这类假坐标）
    let mut view: *mut ITfContextView = null_mut();
    let mut view_wnd = 0isize;
    if ((*(*ctx).lp_vtbl).get_active_view)(ctx, &mut view) == S_OK && !view.is_null() {
        ((*(*view).lp_vtbl).get_wnd)(view, &mut view_wnd);
    }
    let ref_wnd = if view_wnd != 0 {
        let root = GetAncestor(view_wnd, 2 /* GA_ROOT */);
        if root != 0 { root } else { view_wnd }
    } else {
        GetForegroundWindow()
    };
    let mut wr = [0i32; 4];
    let has_wr = ref_wnd != 0
        && GetWindowRect(ref_wnd, wr.as_mut_ptr()) != 0
        && wr[2] > wr[0]
        && wr[3] > wr[1];

    let in_window = |rc: &[i32; 4]| -> bool {
        if rc == &[0, 0, 0, 0] {
            return false;
        }
        if rc[0] <= -10000 || rc[1] <= -10000 || rc[0] >= 30000 || rc[1] >= 30000 {
            return false;
        }
        if !has_wr {
            return true;
        }
        const MARGIN: i32 = 64;
        rc[0] >= wr[0] - MARGIN
            && rc[0] <= wr[2] + MARGIN
            && rc[1] >= wr[1] - MARGIN
            && rc[1] <= wr[3] + MARGIN
    };
    // 星语 is_corner_point：窗口左上角/右下角的 0 高度矩形是宿主「还没有排版」的哨兵值，
    // 直接采用会把候选钉在屏幕角上。
    let is_corner_point = |rc: &[i32; 4]| -> bool {
        if !has_wr || rc[3] > rc[1] || rc[2] > rc[0] {
            return false;
        }
        (rc[0] - wr[0]).abs() <= 2 && (rc[1] - wr[1]).abs() <= 2
            || (rc[0] - wr[2]).abs() <= 2 && (rc[1] - wr[3]).abs() <= 2
    };

    let mut sel = TF_SELECTION {
        range: null_mut(),
        style_ase: 0,
        style_interim_char: 0,
    };
    let mut fetched = 0u32;
    let mut hr = E_FAIL;
    let mut rc = [0i32; 4];
    let mut zero_height_tsf: Option<[i32; 4]> = None;

    if !view.is_null()
        && ((*(*ctx).lp_vtbl).get_selection)(ctx, ec, TF_DEFAULT_SELECTION, 1, &mut sel, &mut fetched)
            == S_OK
        && !sel.range.is_null()
    {
        // 折叠到起点：绝大多数宿主能给出真正的插入符位置
        ((*(*sel.range).lp_vtbl).collapse)(sel.range, ec, TF_ANCHOR_START);
        let mut clipped = 0i32;
        hr = ((*(*view).lp_vtbl).get_text_ext)(
            view,
            ec,
            sel.range,
            rc.as_mut_ptr() as *mut RECT,
            &mut clipped,
        );
        if hr == S_OK && in_window(&rc) && !is_corner_point(&rc) {
            if rc[3] > rc[1] {
                let adopted = refine_caret_rect_with_sys(&mut rc);
                debug_log_caret_rect("text_ext_caret", &rc, adopted);
                let p = (rc[0], rc[3]);
                ((*(*sel.range).lp_vtbl).base.release)(sel.range as *mut c_void);
                ((*(*view).lp_vtbl).base.release)(view as *mut c_void);
                LAST_CARET_SOURCE.store(SRC_TEXT_EXT_CARET, Ordering::Relaxed);
                return (Some(p), false, true);
            }
            zero_height_tsf = Some(rc);
        }
        // 折叠区间失败时，星语会再查一次未折叠的选区拿到行首坐标
        if hr != S_OK || zero_height_tsf.is_some() {
            let mut sel2 = TF_SELECTION {
                range: null_mut(),
                style_ase: 0,
                style_interim_char: 0,
            };
            let mut fetched2 = 0u32;
            if ((*(*ctx).lp_vtbl).get_selection)(
                ctx,
                ec,
                TF_DEFAULT_SELECTION,
                1,
                &mut sel2,
                &mut fetched2,
            ) == S_OK && !sel2.range.is_null()
            {
                let mut rc2 = [0i32; 4];
                let mut clipped2 = 0i32;
                let hr2 = ((*(*view).lp_vtbl).get_text_ext)(
                    view,
                    ec,
                    sel2.range,
                    rc2.as_mut_ptr() as *mut RECT,
                    &mut clipped2,
                );
                if hr2 == S_OK && in_window(&rc2) && !is_corner_point(&rc2) && rc2[3] > rc2[1] {
                    let adopted = refine_caret_rect_with_sys(&mut rc2);
                    debug_log_caret_rect("text_ext_selection", &rc2, adopted);
                    rc = rc2;
                    let p = (rc[0], rc[3]);
                    ((*(*sel2.range).lp_vtbl).base.release)(sel2.range as *mut c_void);
                    ((*(*sel.range).lp_vtbl).base.release)(sel.range as *mut c_void);
                    ((*(*view).lp_vtbl).base.release)(view as *mut c_void);
                    LAST_CARET_SOURCE.store(SRC_TEXT_EXT_SELECTION, Ordering::Relaxed);
                    return (Some(p), false, true);
                }
                if hr2 == TS_E_NOLAYOUT {
                    hr = hr2;
                }
                ((*(*sel2.range).lp_vtbl).base.release)(sel2.range as *mut c_void);
            }
        }
        ((*(*sel.range).lp_vtbl).base.release)(sel.range as *mut c_void);
    }
    // 记下视图自身的屏幕矩形，作为 `GetTextExt` 完全失败时的兜底。
    //
    // 开始菜单 / 搜索（SearchHost.exe）里 `GetTextExt` 一律返回 TS_E_NOLAYOUT，
    // `GetWindowRect(view 窗口)` 也拿不到有效矩形，于是这里只能退到「窗口角」，
    // 而服务侧又只有整个开始菜单面板的矩形 —— 结果就是候选栏被丢到屏幕顶部。
    // `GetScreenExt` 正是 TSF 为「拿到这个视图在屏幕上的位置」准备的接口，
    // 拿到的就是搜索框本身，比任何窗口猜测都准。
    let mut screen_ext: Option<[i32; 4]> = None;
    if !view.is_null() {
        let mut rc_ext = [0i32; 4];
        if ((*(*view).lp_vtbl).get_screen_ext)(view, rc_ext.as_mut_ptr() as *mut RECT) == S_OK
            && rc_ext[2] > rc_ext[0]
            && rc_ext[3] > rc_ext[1]
            && rc_ext[0] > -10000
            && rc_ext[1] > -10000
            && rc_ext[0] < 30000
            && rc_ext[1] < 30000
        {
            screen_ext = Some(rc_ext);
        }
    }
    ((*(*view).lp_vtbl).base.release)(view as *mut c_void);

    let need_retry = hr == TS_E_NOLAYOUT;
    // 回退 1：宿主自绘的 Win32 插入符（GetGUIThreadInfo）
    if let Some(p) = system_caret_screen_point() {
        LAST_CARET_SOURCE.store(SRC_SYS_CARET, Ordering::Relaxed);
        return (Some(p), need_retry, true);
    }
    // 回退 2：GetFocus + GetCaretPos
    let focus = GetFocus();
    if focus != 0 {
        let mut pt = [0i32; 2];
        if GetCaretPos(pt.as_mut_ptr()) != 0 {
            ClientToScreen(focus, pt.as_mut_ptr());
            if pt[0] > 0 && pt[1] > 0 {
                LAST_CARET_SOURCE.store(SRC_GET_CARET_POS, Ordering::Relaxed);
                return (Some((pt[0], pt[1] + 20)), need_retry, true);
            }
        }
    }
    // 回退 3：零高度的 TSF 矩形（至少能给水平位置）。
    //
    // **必须标成非权威**。这个矩形的高度是 0，说明宿主只给了「这一行的横向位置」，
    // 纵向不可信。实测开始菜单里它比真实插入符低 100px（(318,535) → (318,555)），
    // 一旦当成权威锚点锁定，上屏后接着打字候选栏就往下漂 120px —— 用户实测的
    // 「打字上屏后候选栏漂移到下面的位置」就是它。
    // 星语同样不把这种值当 `_inputRcSet`。
    if let Some(zr) = zero_height_tsf {
        if zr[0] > 0 && zr[1] > 0 {
            LAST_CARET_SOURCE.store(SRC_ZERO_HEIGHT, Ordering::Relaxed);
            return (Some((zr[0], zr[1] + 20)), need_retry, false);
        }
    }
    // 回退 3.5：视图自身的屏幕矩形。`GetTextExt` 拿不到插入符、但视图位置已知时，
    // 把候选栏放到视图左下角之外——对搜索框这种单行输入框，就是紧贴它下面。
    // 同样不是真实插入符，所以 authoritative=false。
    if let Some(rc_ext) = screen_ext {
        LAST_CARET_SOURCE.store(SRC_SCREEN_EXT, Ordering::Relaxed);
        return (Some((rc_ext[0] + 24, rc_ext[3] + 8)), need_retry, false);
    }
    // 回退 4（星语 win_fallback）：宿主窗口底部往上 80px、左边缘内缩 24px。
    // 这**不是真实插入符**，只是「窗口角附近」的兜底位置。必须打 authoritative=false，
    // 否则 DLL 会把它当真实锚点锁定，服务侧更准确的坐标再也进不来。
    //
    // 窗口本身不足 80px 高时（开始菜单/搜索的搜索框就是一个 80px 高的小窗口），
    // 原来取 `wr[1] + 20` 会把候选栏画进搜索框**内部上沿**——实测 SearchHost 的窗口
    // 矩形是 (534,-12)-(?,68)，算出 (558,8)，用户看到的就是「候选栏飘在屏幕顶部」。
    // 这种情况贴到窗口下沿之外，正好落在搜索框下方。
    if has_wr {
        let tall = wr[3] > wr[1] + 80;
        let y = if tall { wr[3] - 80 + 20 } else { wr[3] + 8 };
        LAST_CARET_SOURCE.store(SRC_WIN_FALLBACK, Ordering::Relaxed);
        return (Some((wr[0] + 24, y)), need_retry, false);
    }
    LAST_CARET_SOURCE.store(SRC_NONE, Ordering::Relaxed);
    (None, need_retry, false)
}

/// 在宿主进程的只读 edit session 内读取「光标前文本」，供 AI 整句打分作上文。
///
/// 做法与读光标一致：`GetSelection` 拿到折叠的插入点 range，把起点左移最多 64 个字符，
/// `GetText` 读出这一段。取 UTF-16 尾部 64 个码元（与引擎 `HISTORY_MAX_CHARS` 对齐），
/// 避免长文档整段读取。任何一步失败都写空串（宁可没有上文，也不给错的）。
unsafe fn read_text_before_cursor(ctx: *mut ITfContext, ec: u32) {
    const CAP: usize = 64;
    const TF_STRING_COPY: u32 = 1;

    // 密码框绝不读取 / 上报：既不泄露口令，也避免把口令当 AI 上文。
    #[link(name = "user32")]
    extern "system" {
        fn GetGUIThreadInfo(id_thread: u32, pgui: *mut GuiThreadInfo2) -> i32;
        fn GetCurrentThreadId() -> u32;
        fn GetWindowLongW(h_wnd: isize, n_index: i32) -> i32;
    }
    #[repr(C)]
    struct GuiThreadInfo2 {
        cb_size: u32,
        flags: u32,
        hwnd_active: isize,
        hwnd_focus: isize,
        hwnd_capture: isize,
        hwnd_menu_owner: isize,
        hwnd_move_size: isize,
        hwnd_caret: isize,
        rc_caret: [i32; 4],
    }
    let mut gti: GuiThreadInfo2 = std::mem::zeroed();
    gti.cb_size = std::mem::size_of::<GuiThreadInfo2>() as u32;
    if GetGUIThreadInfo(GetCurrentThreadId(), &mut gti) != 0 && gti.hwnd_focus != 0 {
        const GWL_STYLE: i32 = -16;
        const ES_PASSWORD: i32 = 0x0020;
        if (GetWindowLongW(gti.hwnd_focus, GWL_STYLE) & ES_PASSWORD) != 0 {
            set_last_text_before("");
            set_last_selected_text("");
            set_last_text_after("");
            return;
        }
    }

    let mut sel = TF_SELECTION {
        range: null_mut(),
        style_ase: 0,
        style_interim_char: 0,
    };
    let mut fetched = 0u32;
    if ((*(*ctx).lp_vtbl).get_selection)(ctx, ec, TF_DEFAULT_SELECTION, 1, &mut sel, &mut fetched)
        != S_OK
        || sel.range.is_null()
    {
        set_last_text_before("");
        set_last_selected_text("");
        set_last_text_after("");
        return;
    }
    const SEL_CAP: usize = 512;
    let mut sbuf = vec![0u16; SEL_CAP + 4];
    let mut scopies = 0i32;
    // 折叠前先读完整选区（成对标点包裹选区用）；折叠后这段会变成空。
    let _ = ((*(*sel.range).lp_vtbl).get_text)(
        sel.range,
        ec,
        TF_STRING_COPY,
        sbuf.as_mut_ptr(),
        (SEL_CAP + 4) as i32,
        &mut scopies,
    );
    let selected = if scopies > 0 {
        String::from_utf16_lossy(&sbuf[..scopies as usize])
    } else {
        String::new()
    };
    set_last_selected_text(&selected);

    // 折叠到起点（插入点），再把起点向左移动 CAP 个字符，得到光标前一小段。
    ((*(*sel.range).lp_vtbl).collapse)(sel.range, ec, TF_ANCHOR_START);
    let mut moved = 0i32;
    let _ = ((*(*sel.range).lp_vtbl).shift_start)(
        sel.range,
        ec,
        -(CAP as i32),
        &mut moved,
        null(),
    );
    let mut buf = vec![0u16; CAP + 4];
    let mut copied = 0i32;
    let hr = ((*(*sel.range).lp_vtbl).get_text)(
        sel.range,
        ec,
        TF_STRING_COPY,
        buf.as_mut_ptr(),
        (CAP + 4) as i32,
        &mut copied,
    );
    if hr == S_OK && copied > 0 {
        let text = String::from_utf16_lossy(&buf[..copied as usize]);
        // 只保留末尾 64 个字符（按Unicode 标量），与引擎历史窗口一致。
        let tail: String = text.chars().rev().take(CAP).collect::<Vec<_>>().into_iter().rev().collect();
        set_last_text_before(&tail);
    } else {
        set_last_text_before("");
    }

    // 折叠到终点（插入点），再把终点向右移动 CAP 个字符，得到光标后一小段（跨过右半时校验）。
    ((*(*sel.range).lp_vtbl).collapse)(sel.range, ec, TF_ANCHOR_END);
    let mut moved_after = 0i32;
    let _ = ((*(*sel.range).lp_vtbl).shift_end)(
        sel.range,
        ec,
        CAP as i32,
        &mut moved_after,
        null(),
    );
    let mut abuf = vec![0u16; CAP + 4];
    let mut acopied = 0i32;
    let ahr = ((*(*sel.range).lp_vtbl).get_text)(
        sel.range,
        ec,
        TF_STRING_COPY,
        abuf.as_mut_ptr(),
        (CAP + 4) as i32,
        &mut acopied,
    );
    ((*(*sel.range).lp_vtbl).base.release)(sel.range as *mut c_void);
    let after = if ahr == S_OK && acopied > 0 {
        String::from_utf16_lossy(&abuf[..acopied as usize])
    } else {
        String::new()
    };
    set_last_text_after(&after);
}

fn set_last_text_before(text: &str) {
    if let Ok(mut guard) = LAST_TEXT_BEFORE.lock() {
        guard.clear();
        guard.push_str(text);
    }
}

fn set_last_selected_text(text: &str) {
    if let Ok(mut guard) = LAST_SELECTED_TEXT.lock() {
        guard.clear();
        guard.push_str(text);
    }
}

fn set_last_text_after(text: &str) {
    if let Ok(mut guard) = LAST_TEXT_AFTER.lock() {
        guard.clear();
        guard.push_str(text);
    }
}

/// 在宿主 edit session 内把插入点相对移动 `delta` 个 UTF-16 码元（负值向左、正值向右）。
/// 用于成对符号的「光标居中」（写入 `opening+closing` 后回退 1）与「跨过右半」（右移 1）。
/// 全程走 TSF `ITfRange::ShiftStart` / `ShiftEnd` + `Collapse` + `SetSelection`，
/// 不注入方向键，避免被本输入法的键盘钩子/TSF sink 再次当成一次按键处理。
unsafe fn shift_caret_in_edit_session(ctx: *mut ITfContext, ec: u32, delta: i32) {
    if delta == 0 || ctx.is_null() {
        return;
    }
    let mut sel = TF_SELECTION {
        range: null_mut(),
        style_ase: 0,
        style_interim_char: 0,
    };
    let mut fetched = 0u32;
    if ((*(*ctx).lp_vtbl).get_selection)(ctx, ec, TF_DEFAULT_SELECTION, 1, &mut sel, &mut fetched)
        != S_OK
        || sel.range.is_null()
    {
        return;
    }
    let range = sel.range;
    let mut moved = 0i32;
    if delta < 0 {
        ((*(*range).lp_vtbl).collapse)(range, ec, TF_ANCHOR_START);
        let _ = ((*(*range).lp_vtbl).shift_start)(range, ec, delta, &mut moved, null());
        if moved != 0 {
            ((*(*range).lp_vtbl).collapse)(range, ec, TF_ANCHOR_START);
        }
    } else {
        ((*(*range).lp_vtbl).collapse)(range, ec, TF_ANCHOR_END);
        let _ = ((*(*range).lp_vtbl).shift_end)(range, ec, delta, &mut moved, null());
        if moved != 0 {
            ((*(*range).lp_vtbl).collapse)(range, ec, TF_ANCHOR_END);
        }
    }
    if moved != 0 {
        let new_sel = TF_SELECTION {
            range,
            style_ase: TF_AE_NONE,
            style_interim_char: 0,
        };
        let _ = ((*(*ctx).lp_vtbl).set_selection)(ctx, ec, 1, &new_sel);
    }
    ((*(*range).lp_vtbl).base.release)(range as *mut c_void);
}

/// 只移动光标、不写文本的 edit session（服务返回 `caret_move_only` 时使用）。
unsafe fn move_caret_in_context(obj: &TsfTextServiceCom, pic: *mut ITfContext, delta: i32) {
    if delta == 0 || pic.is_null() {
        return;
    }
    let tid = obj.client_id.load(Ordering::SeqCst);
    let es = TsfEditSessionCom::new_boxed(pic, String::new(), false);
    (*es).caret_move_only = true;
    (*es).caret_delta = delta;
    let mut hr_session: HRESULT = S_OK;
    let hr = ((*(*pic).lp_vtbl).request_edit_session)(
        pic,
        tid,
        es as *mut c_void,
        TF_ES_SYNC | TF_ES_READWRITE,
        &mut hr_session,
    );
    let _ = hr;
    edit_session_release(es as *mut c_void);
}

unsafe extern "system" fn edit_session_do(this: *mut TsfEditSessionCom, ec: u32) -> HRESULT {
    let obj = &*this;
    let ctx = obj.context;
    if ctx.is_null() {
        return E_FAIL;
    }

    // 只读会话（量光标 / 提交前）顺带读取光标前文本，避免为上文额外发起一次 edit session。
    // 写会话（提交上屏）此时文档正被改写，不读。
    if obj.query_caret_only || obj.commit_text.is_empty() {
        read_text_before_cursor(ctx, ec);
    }

    // 1. 查询当前选区/光标的精确屏幕坐标，照抄星语的多级锚点策略：
    //    折叠区间 GetTextExt -> 完整选区 GetTextExt -> Win32 插入符 ->
    //    GetFocus+GetCaretPos -> 零高度 TSF 坐标。
    //    TS_E_NOLAYOUT 时通知调用方挂一次异步只读 session，避免锚点等下一次按键才纠正。
    let (caret_point, need_async_retry, caret_authoritative) = query_caret_multilevel(ctx, ec);
    LAST_CARET_AUTHORITATIVE.store(caret_authoritative, Ordering::SeqCst);
    // 取到窗口兜底坐标也补一次异步查询：首次按键时宿主常常还没排版，
    // edit session 退出后立刻再问一次，往往就能拿到真实 GetTextExt。
    if need_async_retry || !caret_authoritative {
        TSF_CARET_RETRY.store(true, Ordering::SeqCst);
    }
    if let Some((x, y)) = caret_point {
        if let Ok(mut guard) = LAST_CARET_RECT.lock() {
            *guard = (x, y);
        }
    }

    if obj.caret_move_only {
        shift_caret_in_edit_session(ctx, ec, obj.caret_delta);
        return S_OK;
    }
    if obj.query_caret_only || obj.commit_text.is_empty() {
        return S_OK;
    }

    // 2. 优先通过标准 TSF 组合会话 (`StartComposition` -> `SetText` -> `EndComposition`) 提交文本：
    //    在 DirectX / IMM32 游戏（如守望先锋）的 Windows CUAS 桥接层中，这会生成标准 `WM_IME_COMPOSITION(GCS_RESULTSTR)`，
    //    与微软自带拼音完全一致，不受反作弊屏蔽 `SendInput` 影响；若宿主不支持 `ITfContextComposition` 再回退 `InsertTextAtSelection`。
    let utf16: Vec<u16> = obj.commit_text.encode_utf16().collect();
    if utf16.is_empty() {
        return S_OK;
    }

    let mut insert_sel: *mut ITfInsertAtSelection = null_mut();
    let has_insert_sel = ((*(*ctx).lp_vtbl).base.query_interface)(
        ctx as *mut c_void,
        &IID_ITF_INSERT_AT_SELECTION,
        &mut insert_sel as *mut *mut _ as *mut *mut c_void,
    ) == S_OK
        && !insert_sel.is_null();

    // 获取当前选区范围（先用 TF_IAS_QUERYONLY 获取可插入范围，失败时退回 GetSelection）
    let mut target_range: *mut ITfRange = null_mut();
    if has_insert_sel {
        let _ = ((*(*insert_sel).lp_vtbl).insert_text_at_selection)(
            insert_sel,
            ec,
            TF_IAS_QUERYONLY,
            null(),
            0,
            &mut target_range,
        );
    }
    if target_range.is_null() {
        let mut sel2 = TF_SELECTION {
            range: null_mut(),
            style_ase: 0,
            style_interim_char: 0,
        };
        let mut fetched2 = 0u32;
        if ((*(*ctx).lp_vtbl).get_selection)(ctx, ec, TF_DEFAULT_SELECTION, 1, &mut sel2, &mut fetched2) == S_OK
            && !sel2.range.is_null()
        {
            target_range = sel2.range;
        }
    }

    let mut committed = false;
    if !target_range.is_null() {
        let mut ctx_comp: *mut ITfContextComposition = null_mut();
        if ((*(*ctx).lp_vtbl).base.query_interface)(
            ctx as *mut c_void,
            &IID_ITF_CONTEXT_COMPOSITION,
            &mut ctx_comp as *mut *mut _ as *mut *mut c_void,
        ) == S_OK
            && !ctx_comp.is_null()
        {
            let mut comp: *mut ITfComposition = null_mut();
            let sink_ptr = (&STATIC_COMP_SINK) as *const _ as *mut c_void;
            if ((*(*ctx_comp).lp_vtbl).start_composition)(
                ctx_comp,
                ec,
                target_range,
                sink_ptr,
                &mut comp,
            ) == S_OK
                && !comp.is_null()
            {
                let mut comp_range: *mut ITfRange = null_mut();
                let write_range = if ((*(*comp).lp_vtbl).get_range)(comp, &mut comp_range) == S_OK
                    && !comp_range.is_null()
                {
                    comp_range
                } else {
                    target_range
                };
                if ((*(*write_range).lp_vtbl).set_text)(
                    write_range,
                    ec,
                    0,
                    utf16.as_ptr(),
                    utf16.len() as i32,
                ) == S_OK
                {
                    let _ = ((*(*write_range).lp_vtbl).collapse)(write_range, ec, TF_ANCHOR_END);
                    let new_sel = TF_SELECTION {
                        range: write_range,
                        style_ase: TF_AE_NONE,
                        style_interim_char: 0,
                    };
                    let _ = ((*(*ctx).lp_vtbl).set_selection)(ctx, ec, 1, &new_sel);
                    committed = true;
                }
                let _ = ((*(*comp).lp_vtbl).end_composition)(comp, ec);
                if !comp_range.is_null() {
                    ((*(*comp_range).lp_vtbl).base.release)(comp_range as *mut c_void);
                }
                ((*(*comp).lp_vtbl).base.release)(comp as *mut c_void);
            }
            ((*(*ctx_comp).lp_vtbl).base.release)(ctx_comp as *mut c_void);
        }
        ((*(*target_range).lp_vtbl).base.release)(target_range as *mut c_void);
    }

    if !committed && has_insert_sel {
        let mut inserted_range: *mut ITfRange = null_mut();
        let hr_ins = ((*(*insert_sel).lp_vtbl).insert_text_at_selection)(
            insert_sel,
            ec,
            0,
            utf16.as_ptr(),
            utf16.len() as i32,
            &mut inserted_range,
        );
        if hr_ins == S_OK {
            committed = true;
            if !inserted_range.is_null() {
                let _ = ((*(*inserted_range).lp_vtbl).collapse)(inserted_range, ec, TF_ANCHOR_END);
                let new_sel = TF_SELECTION {
                    range: inserted_range,
                    style_ase: TF_AE_NONE,
                    style_interim_char: 0,
                };
                let _ = ((*(*ctx).lp_vtbl).set_selection)(ctx, ec, 1, &new_sel);
                ((*(*inserted_range).lp_vtbl).base.release)(inserted_range as *mut c_void);
            }
        }
    }

    if has_insert_sel {
        ((*(*insert_sel).lp_vtbl).base.release)(insert_sel as *mut c_void);
    }
    // 成对符号「光标居中」：TSF 原生提交成功后，在同一个 edit session 内把插入点回退 1 字符，
    // 落在自动补出的左右两半之间（不注入方向键）。
    if committed && obj.caret_delta != 0 {
        shift_caret_in_edit_session(ctx, ec, obj.caret_delta);
    }
    obj.committed_via_tsf.store(committed, Ordering::SeqCst);

    S_OK
}

// ============================================================================
// 2. TsfTextService COM 对象（同时实现 `ITfTextInputProcessorEx` 与 `ITfKeyEventSink`）
// ============================================================================

#[repr(C)]
struct ITfTextInputProcessorExVtbl {
    base: IUnknownVtbl,
    activate: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> HRESULT,
    deactivate: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    activate_ex: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32) -> HRESULT,
}

#[repr(C)]
struct ITfKeyEventSinkVtbl {
    base: IUnknownVtbl,
    on_set_focus: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
    on_test_key_down: unsafe extern "system" fn(*mut c_void, *mut ITfContext, usize, isize, *mut i32) -> HRESULT,
    on_test_key_up: unsafe extern "system" fn(*mut c_void, *mut ITfContext, usize, isize, *mut i32) -> HRESULT,
    on_key_down: unsafe extern "system" fn(*mut c_void, *mut ITfContext, usize, isize, *mut i32) -> HRESULT,
    on_key_up: unsafe extern "system" fn(*mut c_void, *mut ITfContext, usize, isize, *mut i32) -> HRESULT,
    on_preserved_key: unsafe extern "system" fn(*mut c_void, *mut ITfContext, *const GUID, *mut i32) -> HRESULT,
}

#[repr(C)]
struct ITfThreadFocusSinkVtbl {
    base: IUnknownVtbl,
    on_set_thread_focus: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    on_kill_thread_focus: unsafe extern "system" fn(*mut c_void) -> HRESULT,
}

#[repr(C)]
pub struct TsfTextServiceCom {
    tip_vtbl: *const ITfTextInputProcessorExVtbl,
    sink_vtbl: *const ITfKeyEventSinkVtbl,
    focus_sink_vtbl: *const ITfThreadFocusSinkVtbl,
    ref_count: AtomicU32,
    thread_mgr: Mutex<*mut c_void>,
    client_id: AtomicU32,
    activated: AtomicBool,
    focus_cookie: AtomicU32,
}

unsafe impl Send for TsfTextServiceCom {}
unsafe impl Sync for TsfTextServiceCom {}

const SINK_OFFSET: usize = std::mem::size_of::<*const ITfTextInputProcessorExVtbl>();
const FOCUS_SINK_OFFSET: usize = SINK_OFFSET + std::mem::size_of::<*const ITfKeyEventSinkVtbl>();

#[inline]
unsafe fn from_sink_ptr(p: *mut c_void) -> *mut TsfTextServiceCom {
    (p as *mut u8).sub(SINK_OFFSET) as *mut TsfTextServiceCom
}

#[inline]
unsafe fn from_focus_sink_ptr(p: *mut c_void) -> *mut TsfTextServiceCom {
    (p as *mut u8).sub(FOCUS_SINK_OFFSET) as *mut TsfTextServiceCom
}

static TIP_VTBL: ITfTextInputProcessorExVtbl = ITfTextInputProcessorExVtbl {
    base: IUnknownVtbl {
        query_interface: tip_qi,
        add_ref: tip_add_ref,
        release: tip_release,
    },
    activate: tip_activate,
    deactivate: tip_deactivate,
    activate_ex: tip_activate_ex,
};

static SINK_VTBL: ITfKeyEventSinkVtbl = ITfKeyEventSinkVtbl {
    base: IUnknownVtbl {
        query_interface: sink_qi,
        add_ref: sink_add_ref,
        release: sink_release,
    },
    on_set_focus: sink_on_set_focus,
    on_test_key_down: sink_on_test_key_down,
    on_test_key_up: sink_on_test_key_up,
    on_key_down: sink_on_key_down,
    on_key_up: sink_on_key_up,
    on_preserved_key: sink_on_preserved_key,
};

static FOCUS_SINK_VTBL: ITfThreadFocusSinkVtbl = ITfThreadFocusSinkVtbl {
    base: IUnknownVtbl {
        query_interface: focus_sink_qi,
        add_ref: focus_sink_add_ref,
        release: focus_sink_release,
    },
    on_set_thread_focus: focus_sink_on_set_thread_focus,
    on_kill_thread_focus: focus_sink_on_kill_thread_focus,
};

impl TsfTextServiceCom {
    pub fn new_boxed() -> *mut Self {
        DLL_REF_COUNT.fetch_add(1, Ordering::SeqCst);
        let b = Box::new(Self {
            tip_vtbl: &TIP_VTBL,
            sink_vtbl: &SINK_VTBL,
            focus_sink_vtbl: &FOCUS_SINK_VTBL,
            ref_count: AtomicU32::new(1),
            thread_mgr: Mutex::new(null_mut()),
            client_id: AtomicU32::new(0),
            activated: AtomicBool::new(false),
            focus_cookie: AtomicU32::new(u32::MAX),
        });
        Box::into_raw(b)
    }
}

unsafe extern "system" fn tip_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || riid.is_null() {
        return E_POINTER;
    }
    let iid = &*riid;
    let obj = this as *mut TsfTextServiceCom;
    if *iid == IID_IUNKNOWN
        || *iid == IID_ITF_TEXT_INPUT_PROCESSOR
        || *iid == IID_ITF_TEXT_INPUT_PROCESSOR_EX
    {
        *ppv = obj as *mut c_void;
        tip_add_ref(obj as *mut c_void);
        S_OK
    } else if *iid == IID_ITF_KEY_EVENT_SINK {
        *ppv = (&(*obj).sink_vtbl) as *const _ as *mut c_void;
        tip_add_ref(obj as *mut c_void);
        S_OK
    } else if *iid == IID_ITF_THREAD_FOCUS_SINK {
        *ppv = (&(*obj).focus_sink_vtbl) as *const _ as *mut c_void;
        tip_add_ref(obj as *mut c_void);
        S_OK
    } else {
        *ppv = null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn tip_add_ref(this: *mut c_void) -> u32 {
    let obj = &*(this as *mut TsfTextServiceCom);
    obj.ref_count.fetch_add(1, Ordering::SeqCst) + 1
}

unsafe extern "system" fn tip_release(this: *mut c_void) -> u32 {
    let obj = &*(this as *mut TsfTextServiceCom);
    let prev = obj.ref_count.fetch_sub(1, Ordering::SeqCst);
    if prev == 1 {
        if obj.activated.load(Ordering::SeqCst) {
            let _ = tip_deactivate(this);
        }
        drop(Box::from_raw(this as *mut TsfTextServiceCom));
        DLL_REF_COUNT.fetch_sub(1, Ordering::SeqCst);
        0
    } else {
        prev - 1
    }
}

/// 通过无网络开销的 Win32 `PostMessageW` 向中央状态栏窗口投递 TSF 激活/停用状态事件。
/// 即便在受网络环回隔离的 AppContainer 宿主进程或普通桌面进程中，也可在微秒级通知中央服务。
fn notify_server_tip_state_winmsg(active: bool) {
    #[cfg(target_os = "windows")]
    unsafe {
        let cls = to_wide("RustAiGlobalImeStatusPillV1");
        let hwnd = FindWindowW(cls.as_ptr(), std::ptr::null());
        if hwnd != 0 {
            let _ = PostMessageW(
                hwnd,
                WM_APP_TSF_TIP_STATE,
                if active { 1 } else { 0 },
                std::process::id() as isize,
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = active;
    }
}

/// 通知中央服务取消当前组合。AppContainer 宿主不能走 TCP 环回，仍用已放行的 Win32 消息。
fn notify_server_cancel_composition() {
    #[cfg(target_os = "windows")]
    unsafe {
        let cls = to_wide("RustAiGlobalImeStatusPillV1");
        let hwnd = FindWindowW(cls.as_ptr(), std::ptr::null());
        if hwnd != 0 {
            let _ = PostMessageW(
                hwnd,
                WM_APP_TSF_CANCEL_COMPOSITION,
                std::process::id() as usize,
                0,
            );
        }
    }
}

/// 焦点从一个输入框/宿主移到另一个输入框时调用：
/// 1. 立刻收起当前进程内的候选窗并解锁锚点；
/// 2. 通知服务取消同一份 composition，避免旧的拼音/候选/幽灵文本跨窗口残留。
fn cancel_composition_on_focus_loss() {
    #[cfg(target_os = "windows")]
    {
        crate::inproc_ui::hide_from("focus_loss");
        notify_server_cancel_composition();
    }
    #[cfg(not(target_os = "windows"))]
    {
        // 非 Windows 构建没有 TSF 候选窗，也没有中央服务。
    }
}

/// 通知中央服务：当前宿主进程在「可用文本输入上下文」中收到了 Shift 按下，允许本次单击切换中英文
fn notify_server_shift_armed() {
    #[cfg(target_os = "windows")]
    unsafe {
        let cls = to_wide("RustAiGlobalImeStatusPillV1");
        let hwnd = FindWindowW(cls.as_ptr(), std::ptr::null());
        if hwnd != 0 {
            let _ = PostMessageW(
                hwnd,
                WM_APP_TSF_SHIFT_ARMED,
                0,
                std::process::id() as isize,
            );
        }
    }
}

/// 从任意支持 `ITfCompartmentMgr` 的 COM 对象（`ITfThreadMgr` / `ITfDocumentMgr` / `ITfContext`）读取 `VT_I4` 隔间值
pub unsafe fn get_compartment_i32(unk: *mut c_void, guid: &GUID) -> Option<i32> {
    if unk.is_null() {
        return None;
    }
    let unk_vtbl = *(unk as *mut *const IUnknownVtbl);
    let mut comp_mgr: *mut ITfCompartmentMgr = null_mut();
    if ((*unk_vtbl).query_interface)(
        unk,
        &IID_ITF_COMPARTMENT_MGR,
        &mut comp_mgr as *mut *mut _ as *mut *mut c_void,
    ) != S_OK
        || comp_mgr.is_null()
    {
        return None;
    }
    let mut comp: *mut ITfCompartment = null_mut();
    let mut out = None;
    if ((*(*comp_mgr).lp_vtbl).get_compartment)(comp_mgr, guid, &mut comp) == S_OK && !comp.is_null() {
        let mut var = VARIANT::empty();
        if ((*(*comp).lp_vtbl).get_value)(comp, &mut var) == S_OK {
            out = var.as_i32();
            #[cfg(target_os = "windows")]
            {
                let _ = VariantClear(&mut var);
            }
        }
        ((*(*comp).lp_vtbl).base.release)(comp as *mut c_void);
    }
    ((*(*comp_mgr).lp_vtbl).base.release)(comp_mgr as *mut c_void);
    out
}

/// 向支持 `ITfCompartmentMgr` 的 COM 对象写入 `VT_I4` 隔间值（例如 `GUID_COMPARTMENT_KEYBOARD_OPENCLOSE = 1`）
pub unsafe fn set_compartment_i32(unk: *mut c_void, tid: u32, guid: &GUID, val: i32) -> bool {
    if unk.is_null() {
        return false;
    }
    let unk_vtbl = *(unk as *mut *const IUnknownVtbl);
    let mut comp_mgr: *mut ITfCompartmentMgr = null_mut();
    if ((*unk_vtbl).query_interface)(
        unk,
        &IID_ITF_COMPARTMENT_MGR,
        &mut comp_mgr as *mut *mut _ as *mut *mut c_void,
    ) != S_OK
        || comp_mgr.is_null()
    {
        return false;
    }
    let mut comp: *mut ITfCompartment = null_mut();
    let mut ok = false;
    if ((*(*comp_mgr).lp_vtbl).get_compartment)(comp_mgr, guid, &mut comp) == S_OK && !comp.is_null() {
        let var = VARIANT::from_i32(val);
        ok = ((*(*comp).lp_vtbl).set_value)(comp, tid, &var) == S_OK;
        ((*(*comp).lp_vtbl).base.release)(comp as *mut c_void);
    }
    ((*(*comp_mgr).lp_vtbl).base.release)(comp_mgr as *mut c_void);
    ok
}

/// 按微软 TSF 规范 (`SampleIME` / `WeaselTSF::_IsKeyboardDisabled`) 检查当前上下文是否禁用了输入法：
/// 当游戏处于正常游玩状态（未开聊天框）或焦点位于密码框/空上下文时，`GUID_COMPARTMENT_KEYBOARD_DISABLED`
/// 或 `GUID_COMPARTMENT_EMPTYCONTEXT` 为非零，此时必须直接放行所有按键（含 Shift 技能键与 WASD）。
unsafe fn is_keyboard_disabled(obj: &TsfTextServiceCom, pic: *mut ITfContext) -> bool {
    if pic.is_null() {
        return true;
    }
    if get_compartment_i32(pic as *mut c_void, &GUID_COMPARTMENT_KEYBOARD_DISABLED)
        .unwrap_or(0)
        != 0
        || get_compartment_i32(pic as *mut c_void, &GUID_COMPARTMENT_EMPTYCONTEXT)
            .unwrap_or(0)
            != 0
    {
        return true;
    }

    // 复制并 AddRef `ITfThreadMgr` 指针后立即释放互斥锁，避免持锁期间触发 COM 重入死锁
    let ptim = if let Ok(guard) = obj.thread_mgr.lock() {
        let p = *guard;
        if !p.is_null() {
            let unk_vtbl = *(p as *mut *const IUnknownVtbl);
            ((*unk_vtbl).add_ref)(p);
        }
        p
    } else {
        null_mut()
    };
    if ptim.is_null() {
        return false;
    }

    let mut disabled = false;
    if get_compartment_i32(ptim, &GUID_COMPARTMENT_KEYBOARD_DISABLED).unwrap_or(0) != 0 {
        disabled = true;
    } else {
        let mut tm: *mut ITfThreadMgr = null_mut();
        let unk_vtbl = *(ptim as *mut *const IUnknownVtbl);
        if ((*unk_vtbl).query_interface)(
            ptim,
            &IID_ITF_THREAD_MGR,
            &mut tm as *mut *mut _ as *mut *mut c_void,
        ) == S_OK
            && !tm.is_null()
        {
            let mut doc_mgr: *mut c_void = null_mut();
            if ((*(*tm).lp_vtbl).get_focus)(tm, &mut doc_mgr) == S_OK && !doc_mgr.is_null() {
                if get_compartment_i32(doc_mgr, &GUID_COMPARTMENT_KEYBOARD_DISABLED).unwrap_or(0) != 0
                    || get_compartment_i32(doc_mgr, &GUID_COMPARTMENT_EMPTYCONTEXT).unwrap_or(0) != 0
                {
                    disabled = true;
                }
                let dm_vtbl = *(doc_mgr as *mut *const IUnknownVtbl);
                ((*dm_vtbl).release)(doc_mgr);
            }
            ((*(*tm).lp_vtbl).base.release)(tm as *mut c_void);
        }
    }

    let unk_vtbl = *(ptim as *mut *const IUnknownVtbl);
    ((*unk_vtbl).release)(ptim);
    disabled
}

unsafe extern "system" fn tip_activate(
    this: *mut c_void,
    ptim: *mut c_void,
    tid: u32,
) -> HRESULT {
    tip_activate_ex(this, ptim, tid, 0)
}

unsafe extern "system" fn tip_activate_ex(
    this: *mut c_void,
    ptim: *mut c_void,
    tid: u32,
    _dw_flags: u32,
) -> HRESULT {
    if ptim.is_null() {
        return E_POINTER;
    }
    let obj = &*(this as *mut TsfTextServiceCom);
    let was_active = obj.activated.swap(true, Ordering::SeqCst);
    if !was_active {
        ACTIVE_TIP_COUNT.fetch_add(1, Ordering::SeqCst);
    }
    obj.client_id.store(tid, Ordering::SeqCst);

    let unk_vtbl = *(ptim as *mut *const IUnknownVtbl);
    ((*unk_vtbl).add_ref)(ptim);
    if let Ok(mut guard) = obj.thread_mgr.lock() {
        if !(*guard).is_null() {
            ((*unk_vtbl).release)(*guard);
        }
        *guard = ptim;
    }
    // 同一份引用另存一份给 `measure_anchor_from_thread_mgr()`：
    // 它需要在「服务吃掉了按键、OnKeyDown 不会来」的情况下量坐标。
    TIP_THREAD_MGR.store(ptim as usize, Ordering::SeqCst);
    TIP_THIS.store(this as usize, Ordering::SeqCst);

    // 1. 挂载 ITfKeyEventSink（先尝试卸载同 tid 上可能残留的旧 Sink）
    let mut ks_mgr: *mut ITfKeystrokeMgr = null_mut();
    if ((*unk_vtbl).query_interface)(
        ptim,
        &IID_ITF_KEYSTROKE_MGR,
        &mut ks_mgr as *mut *mut _ as *mut *mut c_void,
    ) == S_OK
        && !ks_mgr.is_null()
    {
        let _ = ((*(*ks_mgr).lp_vtbl).unadvise_key_event_sink)(ks_mgr, tid);
        let sink_ptr = (&obj.sink_vtbl) as *const _ as *mut c_void;
        let _ = ((*(*ks_mgr).lp_vtbl).advise_key_event_sink)(ks_mgr, tid, sink_ptr, 1);
        ((*(*ks_mgr).lp_vtbl).base.release)(ks_mgr as *mut c_void);
    }

    // 2. 挂载 ITfThreadFocusSink，使窗口切焦（例如在 Edge 浏览器不同标签页或新建标签页点击时）也能可靠上报 activate
    let mut tf_src: *mut ITfSource = null_mut();
    if ((*unk_vtbl).query_interface)(
        ptim,
        &IID_ITF_SOURCE,
        &mut tf_src as *mut *mut _ as *mut *mut c_void,
    ) == S_OK
        && !tf_src.is_null()
    {
        let prev_cookie = obj.focus_cookie.swap(u32::MAX, Ordering::SeqCst);
        if prev_cookie != u32::MAX {
            let _ = ((*(*tf_src).lp_vtbl).unadvise_sink)(tf_src, prev_cookie);
        }
        let mut cookie: u32 = u32::MAX;
        let focus_sink_ptr = (&obj.focus_sink_vtbl) as *const _ as *mut c_void;
        if ((*(*tf_src).lp_vtbl).advise_sink)(
            tf_src,
            &IID_ITF_THREAD_FOCUS_SINK,
            focus_sink_ptr,
            &mut cookie,
        ) == S_OK
            && cookie != u32::MAX
        {
            obj.focus_cookie.store(cookie, Ordering::SeqCst);
        }
        ((*(*tf_src).lp_vtbl).base.release)(tf_src as *mut c_void);
    }

    // 3. 按 TSF 规范设置 `GUID_COMPARTMENT_KEYBOARD_OPENCLOSE = 1`，
    //    使 Windows CUAS (`ImmGetOpenStatus`) 与游戏聊天框明确识别本输入法处于开启可用态
    let _ = set_compartment_i32(ptim, tid, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, 1);

    notify_server_tip_state_winmsg(true);

    // 在受限 AppContainer 壳层组件（SearchHost.exe / StartMenuExperienceHost.exe）中，
    // 保持本 TSF TIP 激活以阻止系统切回微软拼音，同时跳过环回 TCP 通信交由中央守护服务直接拦截按键。
    // 但与星语一致：候选窗仍在宿主进程内创建，由服务通过 WM_COPYDATA 推送候选数据，
    // 这样候选窗处于 Immersive 同一个 Z 序带，不会被开始菜单/搜索面板盖住。
    let exe_name = current_exe_basename();
    if is_shell_appcontainer_host(&exe_name) {
        #[cfg(target_os = "windows")]
        // 激活时尚无 TSF 上下文；若下一次按键已记下 active view 会复用它，
        // 否则退回前景窗口。进程内窗口先建好，服务才能推候选过来。
        crate::inproc_ui::ensure_registered(0);
        return S_OK;
    }

    // 启动单实例进程内异步上屏轮询线程（支持鼠标点击候选框在管理员窗口如 Taskmgr.exe 中正常上屏）
    if !COMMIT_POLLER_STARTED.swap(true, Ordering::SeqCst) {
        // 轮询线程常驻于本 DLL 代码中：先将 DLL 钉住（GET_MODULE_HANDLE_EX_FLAG_PIN），
        // 防止宿主进程调用 CoFreeUnusedLibraries 卸载 DLL 后线程唤醒时访问已卸载代码导致宿主崩溃
        #[cfg(target_os = "windows")]
        {
            const GET_MODULE_HANDLE_EX_FLAG_PIN: u32 = 0x0000_0001;
            const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
            let mut h_pin: isize = 0;
            let _ = GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                com_dll_get_class_object as *const u16,
                &mut h_pin,
            );
        }
        std::thread::spawn(|| {
            let my_pid = std::process::id();
            loop {
                std::thread::sleep(Duration::from_millis(55));
                if ACTIVE_TIP_COUNT.load(Ordering::SeqCst) <= 0 {
                    continue;
                }
                #[cfg(target_os = "windows")]
                unsafe {
                    let fg = GetForegroundWindow();
                    if fg == 0 {
                        continue;
                    }
                    let mut fg_pid: u32 = 0;
                    GetWindowThreadProcessId(fg, &mut fg_pid);
                    if fg_pid != my_pid {
                        continue;
                    }
                    if let Some(resp) = send_tsf_ipc(&TsfIpcRequest {
                        op: "poll_commit".to_string(),
                        vk: 0,
                        shift: false,
                        ctrl: false,
                        alt: false,
                        caret_x: 0,
                        caret_y: 0,
                        exe_name: String::new(),
                        pid: my_pid,
                        text_before: String::new(),
                        selected_text: String::new(),
                        text_after: String::new(),
                    }) {
                        if !resp.commit_text.is_empty() {
                            let _ = send_unicode_from_tsf(&resp.commit_text);
                        }
                    }
                }
            }
        });
    }

    // 通知中央守护服务：TSF 正式输入法已激活
    if send_tsf_ipc(&TsfIpcRequest {
        op: "activate".to_string(),
        vk: 0,
        shift: false,
        ctrl: false,
        alt: false,
        caret_x: 0,
        caret_y: 0,
        exe_name,
        pid: std::process::id(),
        text_before: String::new(),
        selected_text: String::new(),
        text_after: String::new(),
    })
    .is_none()
    {
        #[cfg(target_os = "windows")]
        {
            // 先检查全局单实例命名互斥量，若守护服务已在启动加载词库中则绝不重复拉起新进程
            let mutex_name = to_wide("Local\\RustAiPinyinImeGlobalServerSingletonMutex_v1");
            let h_mtx = OpenMutexW(0x0010_0000 /* SYNCHRONIZE */, 0, mutex_name.as_ptr());
            if h_mtx != 0 {
                CloseHandle(h_mtx);
            } else if let Ok(dll_p) = get_this_dll_path() {
                if let Some(parent) = std::path::Path::new(&dll_p).parent() {
                    let server_exe = parent.join("RustAI拼音输入法.exe");
                    if server_exe.exists() {
                        use std::os::windows::process::CommandExt;
                        let _ = std::process::Command::new(server_exe)
                            .creation_flags(0x0800_0000)
                            .spawn();
                    }
                }
            }
        }
    }

    S_OK
}

unsafe extern "system" fn tip_deactivate(this: *mut c_void) -> HRESULT {
    let obj = &*(this as *mut TsfTextServiceCom);
    // 仅当实例确实处于已激活状态时才执行注销与 IPC 通知，防止 msctf 探测接口后释放未激活实例导致误发 deactivate！
    if !obj.activated.swap(false, Ordering::SeqCst) {
        return S_OK;
    }
    #[cfg(target_os = "windows")]
    crate::inproc_ui::hide_from("tip_deactivate");
    // 服务侧必须走 cancel_composition()，不能只清几个字段：
    // 否则锁定词块/翻页/幽灵文本会留到下一个输入框。
    notify_server_cancel_composition();
    let tid = obj.client_id.swap(0, Ordering::SeqCst);
    let focus_cookie = obj.focus_cookie.swap(u32::MAX, Ordering::SeqCst);
    let ptim = if let Ok(mut guard) = obj.thread_mgr.lock() {
        let p = *guard;
        *guard = null_mut();
        p
    } else {
        null_mut()
    };
    // 引用只留一份：`obj.thread_mgr` 归还它，缓存里的裸指针必须同时失效，
    // 否则 `measure_anchor_from_thread_mgr()` 会去调已释放的 COM 对象。
    TIP_THREAD_MGR.store(0, Ordering::SeqCst);
    TIP_THIS.store(0, Ordering::SeqCst);

    if !ptim.is_null() {
        let unk_vtbl = *(ptim as *mut *const IUnknownVtbl);
        if focus_cookie != u32::MAX {
            let mut tf_src: *mut ITfSource = null_mut();
            if ((*unk_vtbl).query_interface)(
                ptim,
                &IID_ITF_SOURCE,
                &mut tf_src as *mut *mut _ as *mut *mut c_void,
            ) == S_OK
                && !tf_src.is_null()
            {
                let _ = ((*(*tf_src).lp_vtbl).unadvise_sink)(tf_src, focus_cookie);
                ((*(*tf_src).lp_vtbl).base.release)(tf_src as *mut c_void);
            }
        }
        let mut ks_mgr: *mut ITfKeystrokeMgr = null_mut();
        if ((*unk_vtbl).query_interface)(
            ptim,
            &IID_ITF_KEYSTROKE_MGR,
            &mut ks_mgr as *mut *mut _ as *mut *mut c_void,
        ) == S_OK
            && !ks_mgr.is_null()
        {
            let _ = ((*(*ks_mgr).lp_vtbl).unadvise_key_event_sink)(ks_mgr, tid);
            ((*(*ks_mgr).lp_vtbl).base.release)(ks_mgr as *mut c_void);
        }
        ((*unk_vtbl).release)(ptim);
    }

    let prev_cnt = ACTIVE_TIP_COUNT.fetch_sub(1, Ordering::SeqCst);
    if prev_cnt <= 1 {
        ACTIVE_TIP_COUNT.store(0, Ordering::SeqCst);
    }
    notify_server_tip_state_winmsg(false);
    let exe_name = current_exe_basename();
    if !is_shell_appcontainer_host(&exe_name) {
        let _ = send_tsf_ipc(&TsfIpcRequest {
            op: "deactivate".to_string(),
            vk: 0,
            shift: false,
            ctrl: false,
            alt: false,
            caret_x: 0,
            caret_y: 0,
            exe_name,
            pid: std::process::id(),
            text_before: String::new(),
            selected_text: String::new(),
            text_after: String::new(),
        });
    }

    S_OK
}

unsafe extern "system" fn sink_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    tip_qi(from_sink_ptr(this) as *mut c_void, riid, ppv)
}

unsafe extern "system" fn sink_add_ref(this: *mut c_void) -> u32 {
    tip_add_ref(from_sink_ptr(this) as *mut c_void)
}

unsafe extern "system" fn sink_release(this: *mut c_void) -> u32 {
    tip_release(from_sink_ptr(this) as *mut c_void)
}

unsafe extern "system" fn focus_sink_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    tip_qi(from_focus_sink_ptr(this) as *mut c_void, riid, ppv)
}

unsafe extern "system" fn focus_sink_add_ref(this: *mut c_void) -> u32 {
    tip_add_ref(from_focus_sink_ptr(this) as *mut c_void)
}

unsafe extern "system" fn focus_sink_release(this: *mut c_void) -> u32 {
    tip_release(from_focus_sink_ptr(this) as *mut c_void)
}

unsafe extern "system" fn focus_sink_on_set_thread_focus(this: *mut c_void) -> HRESULT {
    LOCAL_SHIFT_TAP_ARMED.store(false, Ordering::SeqCst);
    let obj = &*from_focus_sink_ptr(this);
    if obj.activated.load(Ordering::SeqCst) {
        // 线程焦点变化意味着换了输入框/宿主：上一轮未上屏组合必须取消，
        // 否则会出现「切到别的程序后旧拼音还在、候选栏沿用旧锚点」。
        cancel_composition_on_focus_loss();
        if ACTIVE_TIP_COUNT.load(Ordering::SeqCst) <= 0 {
            ACTIVE_TIP_COUNT.store(1, Ordering::SeqCst);
        }
        notify_server_tip_state_winmsg(true);
        let exe_name = current_exe_basename();
        if !is_shell_appcontainer_host(&exe_name) {
            let _ = send_tsf_ipc(&TsfIpcRequest {
                op: "activate".to_string(),
                vk: 0,
                shift: false,
                ctrl: false,
                alt: false,
                caret_x: 0,
                caret_y: 0,
                exe_name,
                pid: std::process::id(),
                text_before: String::new(),
                selected_text: String::new(),
                text_after: String::new(),
            });
        }
    }
    S_OK
}

unsafe extern "system" fn focus_sink_on_kill_thread_focus(_this: *mut c_void) -> HRESULT {
    LOCAL_SHIFT_TAP_ARMED.store(false, Ordering::SeqCst);
    cancel_composition_on_focus_loss();
    S_OK
}

unsafe extern "system" fn sink_on_set_focus(this: *mut c_void, f_foreground: i32) -> HRESULT {
    LOCAL_SHIFT_TAP_ARMED.store(false, Ordering::SeqCst);
    let obj = &*from_sink_ptr(this);
    if obj.activated.load(Ordering::SeqCst) {
        // OnSetFocus 无论获得还是失去焦点都意味着文档焦点改变，
        // 旧组合不应跟着用户跳到新输入框。
        cancel_composition_on_focus_loss();
    }
    if f_foreground != 0 && obj.activated.load(Ordering::SeqCst) {
        if ACTIVE_TIP_COUNT.load(Ordering::SeqCst) <= 0 {
            ACTIVE_TIP_COUNT.store(1, Ordering::SeqCst);
        }
        notify_server_tip_state_winmsg(true);
        let exe_name = current_exe_basename();
        if !is_shell_appcontainer_host(&exe_name) {
            let _ = send_tsf_ipc(&TsfIpcRequest {
                op: "activate".to_string(),
                vk: 0,
                shift: false,
                ctrl: false,
                alt: false,
                caret_x: 0,
                caret_y: 0,
                exe_name,
                pid: std::process::id(),
                text_before: String::new(),
                selected_text: String::new(),
                text_after: String::new(),
            });
        }
    }
    S_OK
}

unsafe fn query_key_modifiers() -> (bool, bool, bool) {
    #[cfg(target_os = "windows")]
    {
        let shift = (GetKeyState(0x10) as u16 & 0x8000) != 0;
        let ctrl = (GetKeyState(0x11) as u16 & 0x8000) != 0;
        let alt = (GetKeyState(0x12) as u16 & 0x8000) != 0;
        (shift, ctrl, alt)
    }
    #[cfg(not(target_os = "windows"))]
    {
        (false, false, false)
    }
}

/// 在目标应用进程内直接通过 `SendInput(KEYEVENTF_UNICODE)` 注入上屏文本（兼容 Chromium/Electron/微信/VS Code/Notepad/管理员窗口等 100% 场景）
#[cfg(target_os = "windows")]
unsafe fn send_unicode_from_tsf(text: &str) -> u32 {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    if utf16.is_empty() {
        return 0;
    }
    let mut inputs = Vec::with_capacity(utf16.len() * 2);
    for &unit in &utf16 {
        inputs.push(INPUT::unicode(unit, 0x0004)); // KEYEVENTF_UNICODE
        inputs.push(INPUT::unicode(unit, 0x0004 | 0x0002)); // KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
    }
    SendInput(
        inputs.len() as u32,
        inputs.as_ptr(),
        std::mem::size_of::<INPUT>() as i32,
    )
}

#[cfg(not(target_os = "windows"))]
unsafe fn send_unicode_from_tsf(_text: &str) -> u32 {
    0
}

unsafe fn update_caret_from_context(obj: &TsfTextServiceCom, pic: *mut ITfContext) {
    if pic.is_null() {
        return;
    }
    // 清零交给「确实取到新坐标」时覆盖：宿主尚未排版时保留上一次锚点，
    // 避免候选窗闪回屏幕角落（星语同样不轻易丢弃已锁定的输入位置）。
    TSF_CARET_RETRY.store(false, Ordering::SeqCst);
    let tid = obj.client_id.load(Ordering::SeqCst);
    let es = TsfEditSessionCom::new_boxed(pic, String::new(), true);
    let mut hr_session: HRESULT = S_OK;
    let _ = ((*(*pic).lp_vtbl).request_edit_session)(
        pic,
        tid,
        es as *mut c_void,
        TF_ES_SYNC | TF_ES_READ,
        &mut hr_session,
    );
    edit_session_release(es as *mut c_void);

    // 宿主把排版推迟到 edit session 退出后：立刻补一次异步查询纠正锚点。
    if TSF_CARET_RETRY.swap(false, Ordering::SeqCst) {
        let es2 = TsfEditSessionCom::new_boxed(pic, String::new(), true);
        let mut hr2: HRESULT = S_OK;
        let _ = ((*(*pic).lp_vtbl).request_edit_session)(
            pic,
            tid,
            es2 as *mut c_void,
            TF_ES_READ, // 不带 TF_ES_SYNC = 异步
            &mut hr2,
        );
        edit_session_release(es2 as *mut c_void);
    }
}

unsafe fn commit_text_to_context(
    obj: &TsfTextServiceCom,
    pic: *mut ITfContext,
    text: String,
    use_tsf_commit: bool,
    caret_delta: i32,
) {
    if text.is_empty() {
        return;
    }
    // 全屏 / 无边框游戏场景，以及成对符号（需要精确把光标回退到两半之间）优先走原生 TSF
    // 组合会话提交 (`StartComposition` -> `SetText` -> `EndComposition`)：
    // Windows CUAS 会自动将其转译为标准 `WM_IME_COMPOSITION(GCS_RESULTSTR)`，彻底绕开部分游戏对 `SendInput` 的过滤；
    // 若当前上下文不支持写锁或提交失败，再无缝回退到宿主进程内 `SendInput(KEYEVENTF_UNICODE)`。
    if (use_tsf_commit || caret_delta != 0) && !pic.is_null() {
        let tid = obj.client_id.load(Ordering::SeqCst);
        let es = TsfEditSessionCom::new_boxed(pic, text.clone(), false);
        (*es).caret_delta = caret_delta;
        let mut hr_session: HRESULT = S_OK;
        let hr = ((*(*pic).lp_vtbl).request_edit_session)(
            pic,
            tid,
            es as *mut c_void,
            TF_ES_SYNC | TF_ES_READWRITE,
            &mut hr_session,
        );
        let ok = hr == S_OK
            && hr_session == S_OK
            && (*es).committed_via_tsf.load(Ordering::SeqCst);
        edit_session_release(es as *mut c_void);
        if ok {
            return;
        }
    }
    // 常规桌面 / 管理员窗口回退路径：延迟 6ms 在目标进程内使用 Unicode SendInput 上屏
    // （等待 OnKeyDown 返回 *pf_eaten=1 后再以目标进程自身权限注入，兼容 Taskmgr.exe 及 Chrome/Electron/WinUI3）
    let text_clone = text;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(6));
        unsafe {
            let _ = send_unicode_from_tsf(&text_clone);
        }
    });
}

unsafe extern "system" fn sink_on_test_key_down(
    this: *mut c_void,
    pic: *mut ITfContext,
    w_param: usize,
    _l_param: isize,
    pf_eaten: *mut i32,
) -> HRESULT {
    if pf_eaten.is_null() {
        return E_POINTER;
    }
    let vk = (w_param & 0xFF) as u32;
    LOCAL_KEY_TEST_VK.store(vk, Ordering::SeqCst);
    LOCAL_KEY_TEST_EATEN.store(false, Ordering::SeqCst);
    // 立即放行由 SendInput(KEYEVENTF_UNICODE) 注入的 VK_PACKET (0xE7) 字符事件
    if vk == 0xE7 || vk == 0 {
        *pf_eaten = 0;
        return S_OK;
    }
    let exe_name = current_exe_basename();
    if is_shell_appcontainer_host(&exe_name) {
        *pf_eaten = 0;
        return S_OK;
    }
    let obj = &*from_sink_ptr(this);
    if is_keyboard_disabled(obj, pic) {
        LOCAL_SHIFT_TAP_ARMED.store(false, Ordering::SeqCst);
        *pf_eaten = 0;
        return S_OK;
    }

    let (shift, ctrl, alt) = query_key_modifiers();
    // 单按 Shift 键在本地标记候选切换状态，不吃掉按键以便 Shift 组合键正常工作；
    // 仅在首次按下（非按住连发）时通知中央服务：当前存在可用 TSF 输入上下文（如游戏内已打开聊天框）
    if matches!(vk, 0x10 | 0xA0 | 0xA1) {
        let clean_shift = !ctrl && !alt;
        let prev_armed = LOCAL_SHIFT_TAP_ARMED.swap(clean_shift, Ordering::SeqCst);
        if clean_shift && !prev_armed {
            notify_server_shift_armed();
        }
        *pf_eaten = 0;
        return S_OK;
    }
    LOCAL_SHIFT_TAP_ARMED.store(false, Ordering::SeqCst);

    // 放行带有 Alt 或 Ctrl 的快捷键（除 Ctrl+Space 0x20 与 Ctrl+Left/Right 0x25/0x27 外）
    if alt || (ctrl && !matches!(vk, 0x20 | 0x25 | 0x27)) {
        *pf_eaten = 0;
        return S_OK;
    }

    if let Some(resp) = send_tsf_ipc_with_timeout(&TsfIpcRequest {
        op: "test_key_down".to_string(),
        vk,
        shift,
        ctrl,
        alt,
        caret_x: 0,
        caret_y: 0,
        exe_name,
        pid: std::process::id(),
        text_before: String::new(),
        selected_text: String::new(),
        text_after: String::new(),
    }, 1000) {
        *pf_eaten = if resp.eaten { 1 } else { 0 };
    } else {
        *pf_eaten = 0;
    }
    LOCAL_KEY_TEST_EATEN.store(*pf_eaten != 0, Ordering::SeqCst);
    S_OK
}

unsafe extern "system" fn sink_on_test_key_up(
    this: *mut c_void,
    pic: *mut ITfContext,
    w_param: usize,
    _l_param: isize,
    pf_eaten: *mut i32,
) -> HRESULT {
    if pf_eaten.is_null() {
        return E_POINTER;
    }
    // 绝不吞掉 WM_KEYUP，避免目标应用误判 Shift 等修饰键卡住
    *pf_eaten = 0;
    let vk = (w_param & 0xFF) as u32;
    if matches!(vk, 0x10 | 0xA0 | 0xA1) && LOCAL_SHIFT_TAP_ARMED.swap(false, Ordering::SeqCst) {
        let exe_name = current_exe_basename();
        if is_shell_appcontainer_host(&exe_name) {
            return S_OK;
        }
        let obj = &*from_sink_ptr(this);
        if is_keyboard_disabled(obj, pic) {
            return S_OK;
        }
        let (shift, ctrl, alt) = query_key_modifiers();
        if let Some(resp) = send_tsf_ipc(&TsfIpcRequest {
            op: "key_up".to_string(),
            vk: 0x10,
            shift,
            ctrl,
            alt,
            caret_x: 0,
            caret_y: 0,
            exe_name,
            pid: std::process::id(),
            text_before: String::new(),
            selected_text: String::new(),
            text_after: String::new(),
        }) {
            if !resp.commit_text.is_empty() {
                commit_text_to_context(obj, pic, resp.commit_text, resp.use_tsf_commit, resp.caret_delta);
            }
        }
    }
    S_OK
}

unsafe extern "system" fn sink_on_key_down(
    this: *mut c_void,
    pic: *mut ITfContext,
    w_param: usize,
    _l_param: isize,
    pf_eaten: *mut i32,
) -> HRESULT {
    if pf_eaten.is_null() {
        return E_POINTER;
    }
    let vk = (w_param & 0xFF) as u32;
    if vk == 0xE7 || vk == 0 {
        *pf_eaten = 0;
        return S_OK;
    }
    // 单独的 Shift 不作为一次输入上报：服务端会把 0x10 映射成 VirtualKey::Shift，
    // 在拼写中按下 Shift 就立刻提交原码并切成英文，Shift+Tab 组合键根本来不及生效。
    // 中英切换统一由 OnTestKeyUp 的「单击 Shift」判定（短按松开、期间没有其它按键）负责；
    // 这里保留 LOCAL_SHIFT_TAP_ARMED，让松开 Shift 时仍能发出 key_up。
    if matches!(vk, 0x10 | 0xA0 | 0xA1) {
        *pf_eaten = 0;
        return S_OK;
    }
    let exe_name = current_exe_basename();
    if is_shell_appcontainer_host(&exe_name) {
        #[cfg(target_os = "windows")]
        {
            // 按键仍由桌面服务钩子接管，但锚点必须在宿主进程内量：
            // 跨进程 GetGUIThreadInfo 拿不到 Immersive 输入框的插入符。
            let obj = &*from_sink_ptr(this);
            let owner = context_view_hwnd(pic);
            update_caret_from_context(obj, pic);
            let (x, y) = LAST_CARET_RECT.lock().map(|g| *g).unwrap_or((0, 0));
            let caret_authoritative = LAST_CARET_AUTHORITATIVE.load(Ordering::SeqCst);
            // **不要在这里用 `GetScreenExt` 兜底。**
            //
            // 试过两次，两次都是错的：开始菜单 / 搜索里 `GetScreenExt` 返回的是
            // **整个面板**矩形，`rc[3]+8` 会落到面板最下面。实测 DLL 因此上报过
            // (114,2082) —— 候选栏直接跳到面板底部，用户看到的就是「退格删光会
            // 跳到之前的位置」。
            //
            // 现在只认权威插入符。量不到就 `unlock_anchor()`，让服务侧用
            // `SHELL_ANCHOR_CACHE` 里那次成功测量过的坐标，那才是对的。
            //
            // `query_caret_multilevel` 失败时返回的是 win_fallback（**不是 None**），
            // 所以判断依据只能是 `caret_authoritative`，不能看 x/y 是否为 0。
            let usable_anchor = caret_authoritative;
            if x > 0 && y > 0 && usable_anchor {
                // owner 必须一起传：进程内 popup 要绑定输入 view，而不是整屏面板。
                crate::inproc_ui::set_host_anchor_with_owner_ex((x, y), owner, true);
                // 锚点刚更新：立刻按自己的坐标重摆一次，别让服务推来的
                // 面板猜测值先在屏幕上显示一帧。
                crate::inproc_ui::reposition_with_host_anchor(owner);
            } else {
                // 只拿到窗口兜底点：解锁宿主锚点，让服务侧的缓存坐标生效。
                crate::inproc_ui::unlock_anchor();
            }
            // 只上报**权威**坐标。以前兜底点也上报，结果把服务侧的
            // `INPROC_ANCHOR_VALID` 和 `cand_pos` 一起污染成 (114,2082)，
            // 后续每次按键都从那个错位置起算。
            let cls: Vec<u16> = "RustAiGlobalImeCandOverlayV1"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let service = FindWindowW(cls.as_ptr(), null());
            if service != 0 && usable_anchor && x > 0 && y > 0 {
                crate::inproc_ui::debug_log_overlay(&format!(
                    "post anchor ({},{}) authoritative={} owner={}",
                    x, y, caret_authoritative, owner
                ));
                PostMessageW(service, WM_APP_TSF_OVERLAY_ANCHOR, x as usize, y as isize);
            }
            crate::inproc_ui::ensure_registered(owner);
        }
        *pf_eaten = 0;
        return S_OK;
    }
    let obj = &*from_sink_ptr(this);
    if is_keyboard_disabled(obj, pic) {
        LOCAL_SHIFT_TAP_ARMED.store(false, Ordering::SeqCst);
        *pf_eaten = 0;
        return S_OK;
    }
    LOCAL_SHIFT_TAP_ARMED.store(false, Ordering::SeqCst);

    update_caret_from_context(obj, pic);
    let (caret_x, caret_y) = LAST_CARET_RECT.lock().map(|g| *g).unwrap_or((0, 0));
    // 星语：真实插入符锚点必须在宿主进程内测量并锁定；窗口兜底点不算，
    // 否则 WebView / WorkBuddy 这类宿主会把候选栏钉在窗口角上不跟光标。
    //
    // 这里**不要**再用 `GetScreenExt` 兜底。`query_caret_multilevel` 失败时返回的是
    // win_fallback（**不是 None**），以前靠「x/y 是否为 0」判断有没有坐标是错的；
    // 后来改成 `GetScreenExt` 覆盖，结果在开始菜单里拿到的是整个面板矩形，
    // 把候选栏甩到面板底部（实测 (114,2082)）。判断依据只能是 `caret_authoritative`。
    let usable_anchor = LAST_CARET_AUTHORITATIVE.load(Ordering::SeqCst);
    crate::inproc_ui::set_host_anchor_with_owner_ex(
        (caret_x, caret_y),
        context_view_hwnd(pic),
        usable_anchor,
    );
    if usable_anchor {
        // 同壳层分支：锚点一变就按自己的坐标重摆，别让服务侧的猜测值先显示。
        crate::inproc_ui::reposition_with_host_anchor(context_view_hwnd(pic));
    }
    if !usable_anchor || caret_x <= 0 || caret_y <= 0 {
        // 搜索面板弹出但还没有光标时，绝不显示候选窗。Pulse 在这个状态下
        // 创建/定位候选窗会与搜索下拉重叠并触发崩溃。
        crate::inproc_ui::suppress_overlay_for_missing_caret();
    }
    let (shift, ctrl, alt) = query_key_modifiers();

    if let Some(resp) = send_tsf_ipc_with_timeout(&TsfIpcRequest {
        op: "key_down".to_string(),
        vk,
        shift,
        ctrl,
        alt,
        caret_x,
        caret_y,
        exe_name: exe_name.clone(),
        pid: std::process::id(),
        // 光标前文本 / 选区 / 光标后文本由本次 update_caret_from_context 的只读 edit session 顺便读出。
        text_before: LAST_TEXT_BEFORE.lock().map(|g| g.clone()).unwrap_or_default(),
        selected_text: LAST_SELECTED_TEXT.lock().map(|g| g.clone()).unwrap_or_default(),
        text_after: LAST_TEXT_AFTER.lock().map(|g| g.clone()).unwrap_or_default(),
    }, 1000) {
        *pf_eaten = if resp.eaten { 1 } else { 0 };
        // 照抄星语 in-process UI：候选窗在宿主进程内创建，owner 为当前 active view，
        // 这样 Immersive/AppContainer 宿主（开始菜单、搜索框）不会被跨进程 topmost 浮窗遮挡。
        #[cfg(target_os = "windows")]
        {
            let owner = context_view_hwnd(pic);
            // 普通宿主也要注册进程内候选窗 HWND。服务侧的 inproc 标志只认
            // WM_APP_TSF_OVERLAY_REGISTER（原本仅 AppContainer 宿主使用），
            // 不注册就会同时画一份跨进程 topmost 浮窗，和宿主进程内的候选窗
            // 双显；两份窗口位置不同时，用户看到的就是「地址栏候选栏偏移」。
            crate::inproc_ui::ensure_registered(owner);
            if let Some(overlay) = resp.overlay.clone() {
                crate::inproc_ui::update_from_ipc(overlay, (caret_x, caret_y), owner);
            } else {
                // 服务侧只在 `is_composing()` 时才返回 overlay。把拼音删光之后
                // overlay 与 commit_text **同时为空**，旧代码的
                // `if let Some(..) { } else if !commit_text.is_empty() { }`
                // 两个分支都不进，于是什么都不做 —— 候选窗就永远留在屏幕上
                // （用户实测：文字删光了框还在，点别处才消失）。
                crate::inproc_ui::hide_if_visible("key_down:no_overlay");
            }
        }
        if resp.caret_move_only {
            move_caret_in_context(obj, pic, resp.caret_delta);
        } else if !resp.commit_text.is_empty() {
            commit_text_to_context(
                obj,
                pic,
                resp.commit_text,
                resp.use_tsf_commit,
                resp.caret_delta,
            );
        }
    } else {
        // IPC 失败/超时：OnTestKeyDown 已经认领（eaten=1）的键仍需继续吃掉，
        // 否则服务若其实已处理了这次按键，字母会同时出现在编码栏和宿主文档里。
        let claimed = LOCAL_KEY_TEST_VK.load(Ordering::SeqCst) == vk
            && LOCAL_KEY_TEST_EATEN.load(Ordering::SeqCst);
        *pf_eaten = if claimed { 1 } else { 0 };
    }
    S_OK
}

/// 取当前文本上下文对应的窗口句柄，用作进程内候选窗的 owner。
///
/// 星语 `CCandidateList::_GetActiveWnd()` 直接返回 `ITfContextView::GetWnd`，
/// 不取 `GA_ROOT`。Immersive/AppContainer 宿主的 root 是整屏面板，拿它当 owner
/// 会让候选窗掉到搜索结果列表下面；必须绑定真正的输入 view 窗口。
#[cfg(target_os = "windows")]
unsafe fn context_view_hwnd(pic: *mut ITfContext) -> isize {
    #[link(name = "user32")]
    extern "system" {
        fn GetFocus() -> isize;
    }
    if pic.is_null() {
        return GetFocus();
    }
    let mut view: *mut ITfContextView = null_mut();
    let mut hwnd = 0isize;
    if ((*(*pic).lp_vtbl).get_active_view)(pic, &mut view) == S_OK && !view.is_null() {
        ((*(*view).lp_vtbl).get_wnd)(view, &mut hwnd);
        ((*(*view).lp_vtbl).base.release)(view as *mut c_void);
    }
    if hwnd != 0 { hwnd } else { GetFocus() }
}

/// 在没有按键事件的情况下，从 `ITfThreadMgr` 反查当前焦点上下文，量出真实插入符。
///
/// **为什么必须有这条路**：桌面守护服务为了绕开 AppContainer 的环回网络限制，
/// 用 `WH_KEYBOARD_LL` 钩子直接吃掉按键（`eat=true` → 返回 1）。被吃掉的键
/// 根本不会进入宿主消息队列，宿主也就不会调用 TSF 的
/// `ITfKeyEventSink::OnKeyDown` —— 我们一次都量不到插入符。
///
/// 日志实证（SearchHost.exe）：
/// ```text
/// [80346] hook key done exe=SearchHost.exe vk=75 eat=true     ← 吃了，DLL 收不到
/// [84720] hook key done exe=SearchHost.exe vk=8  eat=false    ← 放行，DLL 收到
/// [84723] host anchor (290,435) owner=658336 authoritative=true ← 锚点终于有了
/// ```
/// 用户看到的就是「第一次输入候选栏在搜索框右上方，按一下 Ctrl 就归位」。
///
/// **不要用 `GetScreenExt`**：在开始菜单 / 搜索里它返回的是**整个面板**
/// `(0,162,800,912)`，拿 `rc[3]+8` 当光标会把候选栏甩到面板最下面
/// （用户实测截图确认过）。所以这里复用 `update_caret_from_context` 的
/// 完整多级查询：`GetTextExt` → Win32 caret → `GetFocus+GetCaretPos` …
/// 只有拿到**权威**坐标才返回，兜底值一律返回 `None`，交给上层用缓存。
///
/// # Safety
/// 必须在创建 `ITfThreadMgr` 的那个线程（宿主 UI 线程）上调用。
pub unsafe fn measure_anchor_from_thread_mgr() -> Option<(i32, i32)> {
    let tm = TIP_THREAD_MGR.load(Ordering::SeqCst) as *mut ITfThreadMgr;
    let obj = TIP_THIS.load(Ordering::SeqCst) as *mut TsfTextServiceCom;
    if tm.is_null() || obj.is_null() {
        return None;
    }
    let mut doc_mgr: *mut c_void = null_mut();
    if ((*(*tm).lp_vtbl).get_focus)(tm, &mut doc_mgr) != S_OK || doc_mgr.is_null() {
        return None;
    }
    let dm_vtbl = *(doc_mgr as *mut *const ITfDocumentMgrVtbl);
    // 优先 GetTop（当前编辑上下文），退到 GetBase。
    let mut ctx: *mut ITfContext = null_mut();
    let mut hr = ((*dm_vtbl).get_top)(doc_mgr, &mut ctx);
    if hr != S_OK || ctx.is_null() {
        hr = ((*dm_vtbl).get_base)(doc_mgr, &mut ctx);
    }
    let result = if hr == S_OK && !ctx.is_null() {
        update_caret_from_context(&*obj, ctx);
        ((*(*ctx).lp_vtbl).base.release)(ctx as *mut c_void);
        let authoritative = LAST_CARET_AUTHORITATIVE.load(Ordering::SeqCst);
        let (x, y) = LAST_CARET_RECT.lock().map(|g| *g).unwrap_or((0, 0));
        if authoritative && x > 0 && y > 0 {
            Some((x, y))
        } else {
            None
        }
    } else {
        None
    };
    ((*dm_vtbl).base.release)(doc_mgr);
    result
}

unsafe extern "system" fn sink_on_key_up(
    this: *mut c_void,
    pic: *mut ITfContext,
    _w_param: usize,
    _l_param: isize,
    pf_eaten: *mut i32,
) -> HRESULT {
    if !pf_eaten.is_null() {
        *pf_eaten = 0;
    }
    // **按键抬起后重新量一次插入符。**
    //
    // `OnKeyDown` 里量到的坐标是「这个键生效之前」的插入符：TSF 在宿主处理按键
    // 之前回调我们，那时文本还没变。对普通字母无所谓（只差一个字宽），但回车会让
    // 插入符**下移一整行** —— 那时量到的还是上一行，候选栏就停在换行前的位置，
    // 用户看到的就是「换行后候选栏位置不对」。
    //
    // `OnKeyUp` 触发时宿主已经把编辑应用完了，这里量到的才是真正的新位置。
    // 只更新锚点、不显示窗口：`reposition_with_host_anchor` 自身有
    // `IsWindowVisible` 守卫，隐藏状态下不会把候选窗重新弹出来。
    if !pic.is_null() {
        let obj = &*from_sink_ptr(this);
        let owner = context_view_hwnd(pic);
        update_caret_from_context(obj, pic);
        let (x, y) = LAST_CARET_RECT.lock().map(|g| *g).unwrap_or((0, 0));
        if LAST_CARET_AUTHORITATIVE.load(Ordering::SeqCst) && x > 0 && y > 0 {
            crate::inproc_ui::set_host_anchor_with_owner_ex((x, y), owner, true);
            crate::inproc_ui::reposition_with_host_anchor(owner);
        }
    }
    S_OK
}

unsafe extern "system" fn sink_on_preserved_key(
    _this: *mut c_void,
    _pic: *mut ITfContext,
    _rguid: *const GUID,
    pf_eaten: *mut i32,
) -> HRESULT {
    if !pf_eaten.is_null() {
        *pf_eaten = 0;
    }
    S_OK
}

// ============================================================================
// 3. IClassFactory 实现
// ============================================================================

#[repr(C)]
struct IClassFactoryVtbl {
    base: IUnknownVtbl,
    create_instance: unsafe extern "system" fn(*mut c_void, *mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    lock_server: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
}

#[repr(C)]
struct TsfClassFactory {
    lp_vtbl: *const IClassFactoryVtbl,
}

unsafe impl Sync for TsfClassFactory {}

static CLASS_FACTORY_VTBL: IClassFactoryVtbl = IClassFactoryVtbl {
    base: IUnknownVtbl {
        query_interface: cf_qi,
        add_ref: cf_add_ref,
        release: cf_release,
    },
    create_instance: cf_create_instance,
    lock_server: cf_lock_server,
};

static STATIC_CLASS_FACTORY: TsfClassFactory = TsfClassFactory {
    lp_vtbl: &CLASS_FACTORY_VTBL,
};

unsafe extern "system" fn cf_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || riid.is_null() {
        return E_POINTER;
    }
    let iid = &*riid;
    if *iid == IID_IUNKNOWN || *iid == IID_ICLASS_FACTORY {
        *ppv = this;
        S_OK
    } else {
        *ppv = null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn cf_add_ref(_this: *mut c_void) -> u32 {
    2
}

unsafe extern "system" fn cf_release(_this: *mut c_void) -> u32 {
    1
}

unsafe extern "system" fn cf_create_instance(
    _this: *mut c_void,
    p_unk_outer: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    *ppv = null_mut();
    if !p_unk_outer.is_null() {
        return CLASS_E_NOAGGREGATION;
    }
    let instance = TsfTextServiceCom::new_boxed();
    let hr = tip_qi(instance as *mut c_void, riid, ppv);
    tip_release(instance as *mut c_void);
    hr
}

unsafe extern "system" fn cf_lock_server(_this: *mut c_void, f_lock: i32) -> HRESULT {
    if f_lock != 0 {
        DLL_REF_COUNT.fetch_add(1, Ordering::SeqCst);
    } else {
        DLL_REF_COUNT.fetch_sub(1, Ordering::SeqCst);
    }
    S_OK
}

// ============================================================================
// 4. 标准 COM DLL 导出入口实现 (`DllGetClassObject`, `DllCanUnloadNow`, `DllRegisterServer`, `DllUnregisterServer`)
// ============================================================================

pub unsafe fn com_dll_get_class_object(
    rclsid: *const c_void,
    riid: *const c_void,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || rclsid.is_null() || riid.is_null() {
        return E_POINTER;
    }
    *ppv = null_mut();
    let clsid = &*(rclsid as *const GUID);
    if *clsid != CLSID_RUST_AI_IME {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    cf_qi(
        (&STATIC_CLASS_FACTORY) as *const _ as *mut c_void,
        riid as *const GUID,
        ppv,
    )
}

pub fn com_dll_can_unload_now() -> HRESULT {
    if DLL_REF_COUNT.load(Ordering::SeqCst) <= 0 {
        S_OK
    } else {
        S_FALSE
    }
}

#[cfg(target_os = "windows")]
unsafe fn get_this_dll_path() -> Result<String, HRESULT> {
    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
    const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;
    let mut h_mod: isize = 0;
    let ok = GetModuleHandleExW(
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        com_dll_get_class_object as *const u16,
        &mut h_mod,
    );
    if ok == 0 || h_mod == 0 {
        return Err(E_FAIL);
    }
    let mut buf = [0u16; 512];
    let len = GetModuleFileNameW(h_mod, buf.as_mut_ptr(), buf.len() as u32);
    if len == 0 {
        return Err(E_FAIL);
    }
    Ok(String::from_utf16_lossy(&buf[..len as usize]))
}

#[cfg(target_os = "windows")]
pub unsafe fn com_dll_register_server() -> HRESULT {
    let dll_path = match get_this_dll_path() {
        Ok(p) => p,
        Err(hr) => return hr,
    };
    if let Some(parent_dir) = std::path::Path::new(&dll_path).parent() {
        ensure_appcontainer_dir_acl(parent_dir);
    }

    // 1. 写入 HKLM\SOFTWARE\Classes\CLSID\{8E7A9C12-4F5B-4D8A-9E2C-1B3D5F7A9E01}\InprocServer32
    const HKEY_LOCAL_MACHINE: isize = -2147483646isize; // 0x80000002
    const KEY_WRITE: u32 = 0x20006;
    const REG_SZ: u32 = 1;

    let clsid_key = to_wide("SOFTWARE\\Classes\\CLSID\\{8E7A9C12-4F5B-4D8A-9E2C-1B3D5F7A9E01}");
    let inproc_key = to_wide(
        "SOFTWARE\\Classes\\CLSID\\{8E7A9C12-4F5B-4D8A-9E2C-1B3D5F7A9E01}\\InprocServer32",
    );
    let desc_w = to_wide("Rust AI 拼音输入法 (TSF)");
    let dll_w = to_wide(&dll_path);
    let model_name_w = to_wide("ThreadingModel");
    let apartment_w = to_wide("Apartment");

    let mut h_key: isize = 0;
    let mut disp: u32 = 0;
    if RegCreateKeyExW(
        HKEY_LOCAL_MACHINE,
        clsid_key.as_ptr(),
        0,
        null(),
        0,
        KEY_WRITE,
        null(),
        &mut h_key,
        &mut disp,
    ) != 0
    {
        return E_FAIL;
    }
    let _ = RegSetValueExW(
        h_key,
        null(),
        0,
        REG_SZ,
        desc_w.as_ptr() as *const u8,
        (desc_w.len() * 2) as u32,
    );
    RegCloseKey(h_key);

    if RegCreateKeyExW(
        HKEY_LOCAL_MACHINE,
        inproc_key.as_ptr(),
        0,
        null(),
        0,
        KEY_WRITE,
        null(),
        &mut h_key,
        &mut disp,
    ) != 0
    {
        return E_FAIL;
    }
    let _ = RegSetValueExW(
        h_key,
        null(),
        0,
        REG_SZ,
        dll_w.as_ptr() as *const u8,
        (dll_w.len() * 2) as u32,
    );
    let _ = RegSetValueExW(
        h_key,
        model_name_w.as_ptr(),
        0,
        REG_SZ,
        apartment_w.as_ptr() as *const u8,
        (apartment_w.len() * 2) as u32,
    );
    RegCloseKey(h_key);

    // 2. 调用 TSF ITfInputProcessorProfiles 注册输入法与简体中文 (0x0804) Profile
    let _ = CoInitializeEx(null_mut(), 0x2 /* COINIT_APARTMENTTHREADED */);
    let mut profiles: *mut ITfInputProcessorProfiles = null_mut();
    if CoCreateInstance(
        &CLSID_TF_INPUT_PROCESSOR_PROFILES,
        null_mut(),
        1 /* CLSCTX_INPROC_SERVER */,
        &IID_ITF_INPUT_PROCESSOR_PROFILES,
        &mut profiles as *mut *mut _ as *mut *mut c_void,
    ) == S_OK
        && !profiles.is_null()
    {
        let _ = ((*(*profiles).lp_vtbl).register)(profiles, &CLSID_RUST_AI_IME);
        let name_str = "Rust AI 拼音输入法";
        let name_utf16 = to_wide(name_str);
        let icon_file_str = std::path::Path::new(&dll_path)
            .parent()
            .map(|p| p.join("rust_ai_ime.ico"))
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| dll_path.clone());
        let icon_utf16 = to_wide(&icon_file_str);
        let _ = ((*(*profiles).lp_vtbl).add_language_profile)(
            profiles,
            &CLSID_RUST_AI_IME,
            0x0804, // zh-CN
            &GUID_RUST_AI_PROFILE,
            name_utf16.as_ptr(),
            (name_utf16.len() - 1) as u32,
            icon_utf16.as_ptr(),
            (icon_utf16.len() - 1) as u32,
            0,
        );
        let _ = ((*(*profiles).lp_vtbl).enable_language_profile)(
            profiles,
            &CLSID_RUST_AI_IME,
            0x0804,
            &GUID_RUST_AI_PROFILE,
            1,
        );
        let _ = ((*(*profiles).lp_vtbl).enable_language_profile_by_default)(
            profiles,
            &CLSID_RUST_AI_IME,
            0x0804,
            &GUID_RUST_AI_PROFILE,
            1,
        );
        let _ = ((*(*profiles).lp_vtbl).set_default_language_profile)(
            profiles,
            0x0804,
            &CLSID_RUST_AI_IME,
            &GUID_RUST_AI_PROFILE,
        );
        ((*(*profiles).lp_vtbl).base.release)(profiles as *mut c_void);
    }

    // 3. 调用 ITfCategoryMgr 注册键盘输入法类别与 UWP/系统托盘支持类别
    let mut cat_mgr: *mut ITfCategoryMgr = null_mut();
    if CoCreateInstance(
        &CLSID_TF_CATEGORY_MGR,
        null_mut(),
        1,
        &IID_ITF_CATEGORY_MGR,
        &mut cat_mgr as *mut *mut _ as *mut *mut c_void,
    ) == S_OK
        && !cat_mgr.is_null()
    {
        for cat in [
            &GUID_TFCAT_TIP_KEYBOARD,
            &GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
            &GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
            &GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
            &GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT,
            &GUID_TFCAT_TIPCAP_COMLESS,
            &GUID_TFCAT_TIPCAP_SECUREMODE,
        ] {
            let _ = ((*(*cat_mgr).lp_vtbl).register_category)(
                cat_mgr,
                &CLSID_RUST_AI_IME,
                cat,
                &CLSID_RUST_AI_IME,
            );
        }
        ((*(*cat_mgr).lp_vtbl).base.release)(cat_mgr as *mut c_void);
    }

    install_layout_or_tip(true);

    CoUninitialize();
    S_OK
}

/// 调用 Windows `input.dll!InstallLayoutOrTip` 将本输入法正式写入当前用户 `Control Panel\International\User Profile\zh-Hans-CN`
/// 与 `CTF\SortOrder\AssemblyItem`（对齐小狼毫 Weasel 与微软拼音在 Win10/Win11 下的用户态输入法列表注册）
#[cfg(target_os = "windows")]
unsafe fn install_layout_or_tip(install: bool) {
    let dll_w = to_wide("input.dll");
    let h_mod = LoadLibraryW(dll_w.as_ptr());
    if h_mod != 0 {
        let p = GetProcAddress(h_mod, b"InstallLayoutOrTip\0".as_ptr());
        if !p.is_null() {
            type InstallLayoutOrTipFn = unsafe extern "system" fn(*const u16, u32) -> i32;
            let func: InstallLayoutOrTipFn = std::mem::transmute(p);
            let tip_id = to_wide(
                "0804:{8E7A9C12-4F5B-4D8A-9E2C-1B3D5F7A9E01}{9F8B0D23-5A6C-4E9B-AF3D-2C4E6F8B0A12}",
            );
            // flags: 0 = 安装并启用, 1 = ILOT_UNINSTALL (卸载)
            let _ = func(tip_id.as_ptr(), if install { 0 } else { 1 });
        }
        FreeLibrary(h_mod);
    }
}

#[cfg(target_os = "windows")]
pub unsafe fn com_dll_unregister_server() -> HRESULT {
    let _ = CoInitializeEx(null_mut(), 0x2);

    install_layout_or_tip(false);

    let mut cat_mgr: *mut ITfCategoryMgr = null_mut();
    if CoCreateInstance(
        &CLSID_TF_CATEGORY_MGR,
        null_mut(),
        1,
        &IID_ITF_CATEGORY_MGR,
        &mut cat_mgr as *mut *mut _ as *mut *mut c_void,
    ) == S_OK
        && !cat_mgr.is_null()
    {
        for cat in [
            &GUID_TFCAT_TIP_KEYBOARD,
            &GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
            &GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
            &GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
            &GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT,
            &GUID_TFCAT_TIPCAP_COMLESS,
            &GUID_TFCAT_TIPCAP_SECUREMODE,
        ] {
            let _ = ((*(*cat_mgr).lp_vtbl).unregister_category)(
                cat_mgr,
                &CLSID_RUST_AI_IME,
                cat,
                &CLSID_RUST_AI_IME,
            );
        }
        ((*(*cat_mgr).lp_vtbl).base.release)(cat_mgr as *mut c_void);
    }

    let mut profiles: *mut ITfInputProcessorProfiles = null_mut();
    if CoCreateInstance(
        &CLSID_TF_INPUT_PROCESSOR_PROFILES,
        null_mut(),
        1,
        &IID_ITF_INPUT_PROCESSOR_PROFILES,
        &mut profiles as *mut *mut _ as *mut *mut c_void,
    ) == S_OK
        && !profiles.is_null()
    {
        let _ = ((*(*profiles).lp_vtbl).remove_language_profile)(
            profiles,
            &CLSID_RUST_AI_IME,
            0x0804,
            &GUID_RUST_AI_PROFILE,
        );
        let _ = ((*(*profiles).lp_vtbl).unregister)(profiles, &CLSID_RUST_AI_IME);
        ((*(*profiles).lp_vtbl).base.release)(profiles as *mut c_void);
    }

    const HKEY_LOCAL_MACHINE: isize = -2147483646isize;
    let clsid_key = to_wide("SOFTWARE\\Classes\\CLSID\\{8E7A9C12-4F5B-4D8A-9E2C-1B3D5F7A9E01}");
    let _ = RegDeleteTreeW(HKEY_LOCAL_MACHINE, clsid_key.as_ptr());

    CoUninitialize();
    S_OK
}

/// 检查当前系统中是否已成功注册本 TSF COM 输入法
pub fn is_tsf_com_registered() -> bool {
    #[cfg(target_os = "windows")]
    unsafe {
        const HKEY_LOCAL_MACHINE: isize = -2147483646isize;
        const KEY_READ: u32 = 0x20019;
        #[link(name = "advapi32")]
        extern "system" {
            fn RegOpenKeyExW(
                h_key: isize,
                lp_sub_key: *const u16,
                ul_options: u32,
                sam_desired: u32,
                phk_result: *mut isize,
            ) -> i32;
        }
        let sub = to_wide(
            "SOFTWARE\\Classes\\CLSID\\{8E7A9C12-4F5B-4D8A-9E2C-1B3D5F7A9E01}\\InprocServer32",
        );
        let mut hk: isize = 0;
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, sub.as_ptr(), 0, KEY_READ, &mut hk) == 0 && hk != 0 {
            RegCloseKey(hk);
            return true;
        }
        false
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// 已注册的 TIP DLL 路径（`HKLM\SOFTWARE\Classes\CLSID\{...}\InprocServer32` 的默认值）。
///
/// 用来区分「安装器部署的正式安装」和「服务自己往 %LOCALAPPDATA% 里丢的临时副本」：
/// 前者由 Inno Setup 装进 `System32\IME\RustAIPinyin` 并注册，服务不该再覆盖它 ——
/// 否则每次启动都会把注册表指回用户目录，安装器装的那份就白装了。
pub fn registered_tip_dll_path() -> Option<String> {
    unsafe { read_registered_inproc_server(0) }
}

/// 32 位 TIP 的注册路径。32 位 `regsvr32` 写的是 `HKLM\SOFTWARE\Classes\WOW6432Node\CLSID\...`，
/// 64 位进程要带 `KEY_WOW64_32KEY` 才看得见。
pub fn registered_tip_dll_path_x86() -> Option<String> {
    const KEY_WOW64_32KEY: u32 = 0x0100;
    unsafe { read_registered_inproc_server(KEY_WOW64_32KEY) }
}

#[cfg(target_os = "windows")]
unsafe fn read_registered_inproc_server(extra_access: u32) -> Option<String> {
    const HKEY_LOCAL_MACHINE: isize = -2147483646isize;
    const KEY_READ: u32 = 0x20019;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            h_key: isize,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut isize,
        ) -> i32;
        fn RegQueryValueExW(
            h_key: isize,
            lp_value_name: *const u16,
            lp_reserved: *mut u32,
            lp_type: *mut u32,
            lp_data: *mut u8,
            lpcb_data: *mut u32,
        ) -> i32;
        fn RegCloseKey(h_key: isize) -> i32;
    }
    let sub = to_wide(
        "SOFTWARE\\Classes\\CLSID\\{8E7A9C12-4F5B-4D8A-9E2C-1B3D5F7A9E01}\\InprocServer32",
    );
    let mut hk: isize = 0;
    if RegOpenKeyExW(
        HKEY_LOCAL_MACHINE,
        sub.as_ptr(),
        0,
        KEY_READ | extra_access,
        &mut hk,
    ) != 0
        || hk == 0
    {
        return None;
    }
    let mut buf = [0u16; 512];
    let mut cb: u32 = (buf.len() * 2) as u32;
    let mut reg_type: u32 = 0;
    let rc = RegQueryValueExW(
        hk,
        std::ptr::null(),
        std::ptr::null_mut(),
        &mut reg_type,
        buf.as_mut_ptr() as *mut u8,
        &mut cb,
    );
    RegCloseKey(hk);
    if rc != 0 || cb < 2 {
        return None;
    }
    let len = (cb as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..len])
        .trim_end_matches('\0')
        .to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

#[cfg(not(target_os = "windows"))]
unsafe fn read_registered_inproc_server(_extra_access: u32) -> Option<String> {
    None
}

#[repr(C)]
pub struct TF_INPUTPROCESSORPROFILE {
    pub dw_profile_type: u32,
    pub langid: u16,
    pub clsid: GUID,
    pub guid_profile: GUID,
    pub catid: GUID,
    pub hkl_substitute: isize,
    pub dw_caps: u32,
    pub hkl: isize,
    pub dw_flags: u32,
}

#[cfg(all(target_os = "windows", target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<TF_INPUTPROCESSORPROFILE>() == 88);
#[cfg(all(target_os = "windows", target_pointer_width = "32"))]
const _: () = assert!(std::mem::size_of::<TF_INPUTPROCESSORPROFILE>() == 72);

#[repr(C)]
struct ITfInputProcessorProfileMgrVtbl {
    base: IUnknownVtbl,
    activate_profile: unsafe extern "system" fn(
        *mut ITfInputProcessorProfileMgr,
        u32,
        u16,
        *const GUID,
        *const GUID,
        isize,
        u32,
    ) -> HRESULT,
    deactivate_profile: *const c_void,
    get_profile: *const c_void,
    enum_profiles: *const c_void,
    release_input_processor: *const c_void,
    register_profile: *const c_void,
    unregister_profile: *const c_void,
    get_active_profile: unsafe extern "system" fn(
        *mut ITfInputProcessorProfileMgr,
        *const GUID,
        *mut TF_INPUTPROCESSORPROFILE,
    ) -> HRESULT,
}

#[repr(C)]
struct ITfInputProcessorProfileMgr {
    lp_vtbl: *const ITfInputProcessorProfileMgrVtbl,
}

static TSF_ACTIVE_CACHE_AT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
// 0 = None, 1 = Some(false), 2 = Some(true)
static TSF_ACTIVE_CACHE_VAL: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// 使 `is_our_tip_active_in_tsf` 的短期缓存立即失效（在收到 TSF 激活/停用通知时调用）
pub fn invalidate_tsf_active_cache() {
    TSF_ACTIVE_CACHE_AT_MS.store(0, Ordering::Relaxed);
}

/// 查询当前 Windows 会话 (`ITfInputProcessorProfileMgr::GetActiveProfile`) 实时激活的键盘输入法是否为本输入法。
/// 即使用户在选中 Windows 桌面 (`Progman` / `WorkerW`) 等无输入框焦点区域通过 `Win+Space` 或托盘语言栏切换输入法，
/// 该接口也能在零通知延迟下直接反映当前会话真实选中的输入法 `CLSID`。
/// 内置 120ms 原子缓存，确保在低级键盘钩子等高频路径中调用接近零开销。
pub fn is_our_tip_active_in_tsf() -> Option<bool> {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::time::{SystemTime, UNIX_EPOCH};
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let cached_at = TSF_ACTIVE_CACHE_AT_MS.load(Ordering::Relaxed);
        if cached_at != 0 && now_ms.saturating_sub(cached_at) < 120 {
            return match TSF_ACTIVE_CACHE_VAL.load(Ordering::Relaxed) {
                1 => Some(false),
                2 => Some(true),
                _ => None,
            };
        }

        let _ = CoInitializeEx(null_mut(), 0x2);
        let mut mgr: *mut ITfInputProcessorProfileMgr = null_mut();
        let hr_inst = CoCreateInstance(
            &CLSID_TF_INPUT_PROCESSOR_PROFILES,
            null_mut(),
            1,
            &IID_ITF_INPUT_PROCESSOR_PROFILE_MGR,
            &mut mgr as *mut *mut _ as *mut *mut c_void,
        );
        if hr_inst != S_OK || mgr.is_null() {
            return None;
        }
        let mut prof: TF_INPUTPROCESSORPROFILE = std::mem::zeroed();
        let hr = ((*(*mgr).lp_vtbl).get_active_profile)(mgr, &GUID_TFCAT_TIP_KEYBOARD, &mut prof);
        ((*(*mgr).lp_vtbl).base.release)(mgr as *mut c_void);
        if hr != S_OK {
            return None;
        }
        // TF_PROFILETYPE_INPUTPROCESSOR = 1；若为 2 (纯键盘布局如美式英语) 或 CLSID 为微软拼音/其他输入法，返回 Some(false)
        let res = if prof.dw_profile_type == 1 && prof.clsid == CLSID_RUST_AI_IME {
            Some(true)
        } else if prof.dw_profile_type == 1 || prof.dw_profile_type == 2 {
            Some(false)
        } else {
            None
        };
        let code = match res {
            Some(false) => 1,
            Some(true) => 2,
            None => 0,
        };
        TSF_ACTIVE_CACHE_VAL.store(code, Ordering::Relaxed);
        TSF_ACTIVE_CACHE_AT_MS.store(now_ms, Ordering::Relaxed);
        res
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// 在当前用户会话中启用并激活本 TSF 拼音输入法（使 Win+Space 语言栏立即生效）
pub fn activate_tsf_profile_for_current_user() -> bool {
    #[cfg(target_os = "windows")]
    unsafe {
        let _ = CoInitializeEx(null_mut(), 0x2);
        install_layout_or_tip(true);
        let mut ok = false;

        let mut profiles: *mut ITfInputProcessorProfiles = null_mut();
        if CoCreateInstance(
            &CLSID_TF_INPUT_PROCESSOR_PROFILES,
            null_mut(),
            1,
            &IID_ITF_INPUT_PROCESSOR_PROFILES,
            &mut profiles as *mut *mut _ as *mut *mut c_void,
        ) == S_OK
            && !profiles.is_null()
        {
            let _ = ((*(*profiles).lp_vtbl).enable_language_profile)(
                profiles,
                &CLSID_RUST_AI_IME,
                0x0804,
                &GUID_RUST_AI_PROFILE,
                1,
            );
            let _ = ((*(*profiles).lp_vtbl).enable_language_profile_by_default)(
                profiles,
                &CLSID_RUST_AI_IME,
                0x0804,
                &GUID_RUST_AI_PROFILE,
                1,
            );
            let _ = ((*(*profiles).lp_vtbl).set_default_language_profile)(
                profiles,
                0x0804,
                &CLSID_RUST_AI_IME,
                &GUID_RUST_AI_PROFILE,
            );
            let _ = ((*(*profiles).lp_vtbl).activate_language_profile)(
                profiles,
                &CLSID_RUST_AI_IME,
                0x0804,
                &GUID_RUST_AI_PROFILE,
            );

            let mut mgr: *mut ITfInputProcessorProfileMgr = null_mut();
            if ((*(*profiles).lp_vtbl).base.query_interface)(
                profiles as *mut c_void,
                &IID_ITF_INPUT_PROCESSOR_PROFILE_MGR,
                &mut mgr as *mut *mut _ as *mut *mut c_void,
            ) == S_OK
                && !mgr.is_null()
            {
                // TF_PROFILETYPE_INPUTPROCESSOR = 1
                // msctf.h 标准常量：
                // TF_IPPMF_FORPROCESS = 0x1000_0000
                // TF_IPPMF_FORSESSION = 0x2000_0000
                // TF_IPPMF_ENABLEPROFILE = 0x0000_0001
                // TF_IPPMF_DONTCARECURRENTINPUTLANGUAGE = 0x0000_0004
                let hr = ((*(*mgr).lp_vtbl).activate_profile)(
                    mgr,
                    1,
                    0x0804,
                    &CLSID_RUST_AI_IME,
                    &GUID_RUST_AI_PROFILE,
                    0,
                    0x2000_0000 | 0x0000_0001 | 0x0000_0004,
                );
                if hr == S_OK {
                    ok = true;
                }
                ((*(*mgr).lp_vtbl).base.release)(mgr as *mut c_void);
            }
            ((*(*profiles).lp_vtbl).base.release)(profiles as *mut c_void);
        }
        CoUninitialize();
        ok
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}
