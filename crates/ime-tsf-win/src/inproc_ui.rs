//! 宿主进程内候选窗（照抄星语 Weasel/Nova 的 in-process UI 路线）
//!
//! 星语在 AppContainer / Immersive 宿主里不在桌面服务进程画 topmost 浮窗，
//! 而是在 TSF DLL 所在进程内创建以输入窗口为 owner 的 popup，因此天然处于
//! 同一个 DWM Z 序带，开始菜单/搜索面板不会再盖住候选窗。
//!
//! 本模块只负责「显示/隐藏 + 定位 + GDI 绘制」，输入仍由中央服务处理；
//! 普通桌面宿主通过 IPC 响应拿到候选数据，Immersive 宿主通过 WM_COPYDATA
//! 推送拿到候选数据（AppContainer 进程不能连 127.0.0.1 回环）。

#![cfg(target_os = "windows")]

use crate::cand_theme::CandTheme;
use crate::cand_ui::{
    self, build_nova_panel, CandCandidate, CandFonts, CandLayout, CandSentence, CandSyllable,
    CandView, NovaChipInput, MeasureDc,
};
use crate::tsf_com::{TsfCandidateOverlay, TSF_IPC_PORT};
use std::ffi::c_void;
use std::mem::zeroed;
use std::ptr::null;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

type Hwnd = isize;

const WS_POPUP: u32 = 0x8000_0000;
const WS_CLIPSIBLINGS: u32 = 0x0400_0000;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
const WS_EX_TOPMOST: u32 = 0x0000_0008;

const SWP_NOACTIVATE: u32 = 0x0010;
const HWND_TOPMOST: isize = -1;
const SW_SHOWNA: i32 = 8;

const WM_DESTROY: u32 = 0x0002;
const WM_PAINT: u32 = 0x000F;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_COPYDATA: u32 = 0x004A;
const WM_LBUTTONDOWN: u32 = 0x0201;

/// 服务向 DLL 推送「候选窗数据 + 锚点」的窗口消息。
pub const WM_APP_TSF_OVERLAY_PUSH: u32 = 0x8000 + 0x7E;
/// DLL 向服务注册进程内候选窗 HWND 的窗口消息（w_param=PID, l_param=HWND）。
pub const WM_APP_TSF_OVERLAY_REGISTER: u32 = 0x8000 + 0x7F;
/// DLL 向服务上报候选窗 UI 协议版本（w_param=版本号, l_param=HWND）。
/// 服务据此识别仍驻留在宿主进程里的旧版 DLL：旧版不会发这条消息，
/// 服务会改用自己的浮窗接管显示，避免旧 DLL 继续画白色不透明候选栏。
pub const WM_APP_TSF_UI_VERSION: u32 = 0x8000 + 0x7D;
/// 当前 DLL 的候选窗 UI 协议版本：2 = 整句面板透明逐像素 alpha 分层窗。
pub const UI_PROTOCOL_VERSION: usize = 3;

const MONITOR_DEFAULTTONEAREST: u32 = 0x0000_0002;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct PaintStruct {
    hwnd: Hwnd,
    hdc: isize,
    f_erase: i32,
    rc_paint: Rect,
    f_restore: i32,
    f_inc_update: i32,
    reserved: [u8; 8],
}

#[repr(C)]
struct CopyDataStruct {
    dw_data: usize,
    cb_data: u32,
    lp_data: *mut c_void,
}

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: Option<unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize>,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: isize,
    h_icon: isize,
    h_cursor: isize,
    hbr_background: isize,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: isize,
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(lpwcx: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        dw_ex_style: u32,
        lp_class_name: *const u16,
        lp_window_name: *const u16,
        dw_style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        hwnd_parent: Hwnd,
        h_menu: isize,
        h_instance: isize,
        lp_param: *mut c_void,
    ) -> Hwnd;
    fn DestroyWindow(hwnd: Hwnd) -> i32;
    fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
    fn SetWindowPos(hwnd: Hwnd, after: Hwnd, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    fn InvalidateRect(hwnd: Hwnd, rect: *const Rect, erase: i32) -> i32;
    fn BeginPaint(hwnd: Hwnd, ps: *mut PaintStruct) -> isize;
    fn EndPaint(hwnd: Hwnd, ps: *const PaintStruct) -> i32;
    fn GetClientRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
    fn GetStockObject(index: i32) -> isize;
    fn MonitorFromRect(rect: *const Rect, flags: u32) -> isize;
    fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> i32;
    fn GetDpiForWindow(hwnd: Hwnd) -> u32;
    fn GetForegroundWindow() -> Hwnd;
    fn FindWindowW(class_name: *const u16, window_name: *const u16) -> Hwnd;
    fn PostMessageW(hwnd: Hwnd, msg: u32, w_param: usize, l_param: isize) -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
    fn IsWindowVisible(hwnd: Hwnd) -> i32;
    fn GetWindowDpiAwarenessContext(hwnd: Hwnd) -> isize;
    fn GetAwarenessFromDpiAwarenessContext(ctx: isize) -> i32;
    fn SetThreadDpiAwarenessContext(ctx: isize) -> isize;
    // 用 `*mut i32`（4 个 i32 = left/top/right/bottom）而不是自定义 Rect：
    // tsf_com.rs 里也声明了同一个符号，两套结构体签名会触发
    // `clashing_extern_declarations` 警告。
    fn GetWindowRect(hwnd: Hwnd, rect: *mut i32) -> i32;
    fn DefWindowProcW(hwnd: Hwnd, msg: u32, w_param: usize, l_param: isize) -> isize;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleExW(flags: u32, module_name: *const u16, module: *mut isize) -> i32;
    fn GetModuleHandleW(module_name: *const u16) -> isize;
    fn GetLastError() -> u32;
}

#[repr(C)]
struct MonitorInfo {
    cb_size: u32,
    rc_monitor: Rect,
    rc_work: Rect,
    flags: u32,
}

/// 服务推送过来的完整负载，JSON 编码后走 WM_COPYDATA。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OverlayPush {
    pub overlay: Option<TsfCandidateOverlay>,
    pub anchor_x: i32,
    pub anchor_y: i32,
    pub owner_hint: usize,
    /// true = DLL 已在宿主进程内量到真实插入符，服务推送的 anchor 只是兜底，不得覆盖它。
    /// 老版本服务没有这个字段，serde default 保持兼容（false → 用推送锚点）。
    #[serde(default)]
    pub use_host_anchor: bool,
}

struct OverlayState {
    hwnd: Hwnd,
    owner: Hwnd,
    /// TSF active view 窗口（星语 `_GetActiveWnd()`），进程内 popup 的 owner。
    /// 必须是 view 窗口本身，不是 `GA_ROOT` 的整屏 Immersive 顶层窗口。
    view_owner: Hwnd,
    anchor: (i32, i32),
    /// 宿主进程内 TSF 已量到有效插入符（星语 `_inputRcSet`）
    host_anchor_valid: bool,
    /// 本次组合已锁定锚点，后续按键不再重新定位（星语 `_inputRcSet` + `fixed`）
    anchor_locked: bool,
    overlay: TsfCandidateOverlay,
    /// 共享候选栏字体组合（拼音 / 候选 / 序号 / 整句标签 / 图标 / 箭头）。
    fonts: CandFonts,
    /// 当前字体对应的 (字体族, scale, 候选字号, 预编辑字号)；任一变化就重建字体。
    font_key: (String, i32, i32, i32, i32),
    /// 当前窗口的 DPI 百分比（96 DPI = 100）。窗口尺寸按它放大，字体和所有
    /// 绘制坐标也必须按它放大，否则高 DPI 下窗口巨大、内容却挤在左上角。
    scale: i32,
    /// 上次计算窗口尺寸时用的屏幕可用宽度（物理像素），paint 复用同一值保证
    /// 尺寸与绘制/截断完全一致。
    layout_max_w: i32,
    /// 当前是否以「整句面板」透明分层窗呈现（`WS_EX_LAYERED` + 逐像素 alpha）。
    layered: bool,
    /// 整句面板是否向上生长（光标在屏幕下方/下面放不下时翻到光标上方）。
    upward: bool,
}

impl Default for OverlayState {
    fn default() -> Self {
        Self {
            hwnd: 0,
            owner: 0,
            view_owner: 0,
            anchor: (0, 0),
            host_anchor_valid: false,
            anchor_locked: false,
            overlay: TsfCandidateOverlay::default(),
            fonts: CandFonts::default(),
            font_key: (String::new(), 0, 0, 0, 0),
            scale: 100,
            layout_max_w: 0,
            layered: false,
            upward: false,
        }
    }
}

/// 把 100% 基准像素按 DPI 百分比换算成物理像素。
#[inline]
fn px(v: i32, scale: i32) -> i32 {
    v.saturating_mul(scale.max(1)) / 100
}

static OVERLAY: std::sync::LazyLock<Mutex<OverlayState>> =
    std::sync::LazyLock::new(|| Mutex::new(OverlayState::default()));

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 进程内候选窗诊断日志，写入独立的 `ime_inproc_debug.log`（避免和服务的
/// `ime_caret_debug.log` 交叉覆盖）。默认关闭，仅当设置 RUST_AI_IME_DEBUG_CARET=1
/// 时写；单文件上限约 512KB，写满即停，避免长期打字把磁盘写爆。
pub(crate) fn debug_log_overlay(msg: &str) {
    if std::env::var_os("RUST_AI_IME_DEBUG_CARET").is_none() {
        return;
    }
    use std::io::Write;
    #[cfg(target_os = "windows")]
    let tag = unsafe {
        extern "system" {
            fn GetCurrentProcessId() -> u32;
            fn GetCurrentThreadId() -> u32;
        }
        format!("[p{} t{}]", GetCurrentProcessId(), GetCurrentThreadId())
    };
    #[cfg(not(target_os = "windows"))]
    let tag = String::new();
    if let Some(tmp) = std::env::var_os("TEMP") {
        let path = std::path::PathBuf::from(tmp).join("ime_inproc_debug.log");
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() > 4 * 1024 * 1024 {
                return;
            }
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() % 100000)
                .unwrap_or(0);
            let _ = writeln!(f, "inproc {} [{}] {}", tag, ts, msg);
        }
    }
}

/// 把推送过来的候选数据转成共享渲染器的视图模型。服务推送的字段已经够画
/// 完整的服务浮窗样式（拼音音节、整句分段、序号、注音、AI 标记、翻页箭头）。
fn build_view(o: &TsfCandidateOverlay, upward: bool) -> CandView {
    let app = cand_ui::normalize_app(&o.appearance);
    let mut syllables = Vec::new();
    if app.show_preedit {
        if o.preedit_spans.is_empty() {
            if !o.preedit.is_empty() {
                syllables.push(CandSyllable {
                    text: o.preedit.clone(),
                    caret_chars: o.preedit_caret_chars.first().copied().flatten(),
                    ..Default::default()
                });
            }
        } else {
            for (idx, (text, active)) in o.preedit_spans.iter().enumerate() {
                // 光标位置与已锁定音节必须一起推过来，否则左右方向键在句中改拼音时
                // 进程内候选窗看不到光标，也看不到哪些音节已经锁定。
                syllables.push(CandSyllable {
                    text: text.clone(),
                    active: *active,
                    pinned: o.preedit_pinned.get(idx).copied().unwrap_or(false),
                    caret_chars: o.preedit_caret_chars.get(idx).copied().flatten(),
                    hover: false,
                });
            }
        }
    }
    let sentence = if o.sentence.is_empty() && o.sentence_parts.is_empty() {
        None
    } else {
        let parts = if o.sentence_parts.is_empty() {
            vec![(o.sentence.clone(), false)]
        } else {
            o.sentence_parts.clone()
        };
        Some(CandSentence {
            parts,
            selected: o.sentence_selected,
            hover: false,
            active_syllable: o.sentence_active_syllable,
        })
    };
    let candidates = o
        .candidates
        .iter()
        .take(9)
        .enumerate()
        .map(|(i, text)| CandCandidate {
            num: i as i32 + 1,
            text: text.clone(),
            hint: o.candidate_hints.get(i).cloned().flatten(),
            selected: !o.sentence_selected && i == o.selected,
            hover: false,
            ai: o.candidate_ai.get(i).copied().unwrap_or(false),
            // 普通候选列表保持原样：词块只在独立的星语整句面板里着色。
            blocks: Vec::new(),
        })
        .collect();

    // 星语整句面板：仅当设置为「整句输入模式」且服务已算好字母行/词块时接管候选栏。
    let nova_panel = if o.appearance.candidate_mode == ime_session::CandidateMode::Sentence
        && !o.nova_letters.is_empty()
    {
        let ci = o
            .candidate_blocks
            .get(o.selected)
            .filter(|b| !b.is_empty())
            .map(|_| o.selected)
            .or_else(|| {
                o.candidate_blocks
                    .first()
                    .filter(|b| !b.is_empty())
                    .map(|_| 0)
            });
        ci.map(|idx| {
            let blocks = &o.candidate_blocks[idx];
            let show_share = o.appearance.theme.show_share;
            let inputs: Vec<NovaChipInput> = blocks
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    let (ks, ke) = o.nova_key_ranges.get(i).copied().unwrap_or((0, 0));
                    let focused = o
                        .nova_focus_range
                        .map(|(s, e)| b.start == s && b.end == e)
                        .unwrap_or(b.focused);
                    NovaChipInput {
                        text: b.text.clone(),
                        share: b.confidence,
                        has_share: show_share && b.confidence > 0.0,
                        pinned: b.pinned,
                        focused,
                        corrected: b.corrected,
                        uncertain: b.uncertain,
                        key_start: ks,
                        key_end: ke,
                    alts: b
                        .alternatives
                        .iter()
                        .map(|a| cand_ui::NovaAltInput {
                            text: a.text.clone(),
                            share: a.confidence,
                            from: a.from.unwrap_or(b.start),
                        })
                        .collect(),
                    }
                })
                .collect();
            build_nova_panel(&o.nova_letters, o.nova_cursor, &inputs, &o.nova_syllable_lens)
        })
    } else {
        None
    };

    CandView {
        appearance: app,
        syllables,
        sentence,
        candidates,
        ghost: None,
        ghost_hover: false,
        alt: None,
        nova_panel,
        upward,
        tool_hover: None,
        prev_enabled: o.has_prev_page,
        next_enabled: o.has_next_page,
        prev_hover: false,
        next_hover: false,
    }
}

/// 若 DPI、字号、行距或字体族设置变化，重建整套字体。必须在持 OVERLAY 锁时调用。
unsafe fn refresh_fonts(state: &mut OverlayState, scale: i32) {
    let app = cand_ui::normalize_app(&state.overlay.appearance);
    let key = (
        app.font_family.clone(),
        scale,
        app.font_size,
        app.preedit_font_size,
        cand_ui::nova_body_logical_for(app.font_size, &app.theme),
    );
    if state.font_key == key && state.fonts.cand != 0 {
        return;
    }
    state.fonts.delete();
    state.fonts = CandFonts::build(&app, scale);
    state.font_key = key;
    state.scale = scale;
    debug_log_overlay(&format!(
        "fonts rebuilt: family={} scale={} cand={} preedit={}",
        app.font_family, scale, app.font_size, app.preedit_font_size
    ));
}

/// 用当前字体实测候选栏尺寸与热区（布局算法与服务浮窗完全共用）。
unsafe fn layout_state(state: &OverlayState, view: &CandView, max_w: i32) -> CandLayout {
    let dc = MeasureDc::new(&state.fonts);
    cand_ui::layout_cand(view, state.scale, max_w, &|kind, text| {
        dc.width(&state.fonts, kind, text)
    })
}

fn work_area_for(x: i32, y: i32) -> Rect {
    let pt = Point { x, y };
    let mut r = Rect {
        left: 0,
        top: 0,
        right: unsafe { GetSystemMetrics(0) },
        bottom: unsafe { GetSystemMetrics(1) },
    };
    unsafe {
        let mon = MonitorFromRect(
            &Rect {
                left: x,
                top: y,
                right: x + 1,
                bottom: y + 1,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        if mon != 0 {
            let mut mi: MonitorInfo = zeroed();
            mi.cb_size = std::mem::size_of::<MonitorInfo>() as u32;
            if GetMonitorInfoW(mon, &mut mi) != 0 {
                r = mi.rc_work;
            }
        }
        let _ = pt;
    }
    r
}

/// 宿主窗口是 DPI 未感知（System DPI 虚拟化）时，把 TSF 的物理像素锚点换算成
/// 该窗口使用的逻辑坐标，否则高缩放下候选窗会被 DWM 再放大一次（两倍偏移）。
///
/// 只有在宿主窗口确实处于 UNAWARE 上下文时才换算；PER_MONITOR / SYSTEM aware
/// 宿主本来就使用物理坐标，直接返回原值。
unsafe fn host_anchor_to_window_coords(owner: Hwnd, anchor: (i32, i32)) -> (i32, i32) {
    if owner == 0 || anchor.0 <= 0 || anchor.1 <= 0 {
        return anchor;
    }
    let ctx = GetWindowDpiAwarenessContext(owner);
    if ctx == 0 {
        return anchor;
    }
    // DPI_AWARENESS 枚举：0=INVALID、1=UNAWARE、2=SYSTEM_AWARE、3=PER_MONITOR_AWARE。
    // 之前误写成 UNAWARE=0，导致所有有效窗口都在这里直接返回、换算从未生效。
    let awareness = GetAwarenessFromDpiAwarenessContext(ctx);
    if awareness != 1 {
        return anchor;
    }
    let lw = GetSystemMetrics(0);
    let lh = GetSystemMetrics(1);
    let prev = SetThreadDpiAwarenessContext(-4 /* PER_MONITOR_AWARE_V2 */);
    let pw = GetSystemMetrics(0);
    let ph = GetSystemMetrics(1);
    if prev != 0 {
        SetThreadDpiAwarenessContext(prev);
    }
    if lw <= 0 || lh <= 0 || pw <= 0 || ph <= 0 || (pw == lw && ph == lh) {
        return anchor;
    }
    let sx = lw as f64 / pw as f64;
    let sy = lh as f64 / ph as f64;
    if !(0.25..=1.0).contains(&sx) || !(0.25..=1.0).contains(&sy) {
        return anchor;
    }
    let out = (
        (anchor.0 as f64 * sx).round() as i32,
        (anchor.1 as f64 * sy).round() as i32,
    );
    debug_log_overlay(&format!(
        "host anchor aware={} logical={}x{} physical={}x{} ({},{})->({},{})",
        awareness, lw, lh, pw, ph, anchor.0, anchor.1, out.0, out.1
    ));
    out
}

/// 让候选窗避开光标：优先放下，其次放上；两侧都放不下时选空间更大的一侧。
/// 返回 `(y, upward)`；`upward=true` 表示整句面板要翻到光标上方、向上生长。
/// 整句面板照搬星语 `NovaPanel.wantsUpward`：光标落在屏幕下方三分之一，
/// 或者下方放不下整棵树，就放到光标上方。
/// place_window 会做工作区收边，这里只决定上下。
fn choose_overlay_y(wa: Rect, anchor: (i32, i32), height: i32, sentence: bool) -> (i32, bool) {
    let below_space = wa.bottom - (anchor.1 + 10);
    let above_space = anchor.1 - 8 - wa.top;
    if sentence {
        let wa_h = (wa.bottom - wa.top).max(1);
        let lower_part = anchor.1 - wa.top > wa_h * 2 / 3;
        let upward = lower_part || below_space < height;
        if upward {
            return (anchor.1 - height - 8, true);
        }
        return (anchor.1 + 10, false);
    }
    if below_space >= height {
        (anchor.1 + 10, false)
    } else if above_space >= height {
        (anchor.1 - height - 8, true)
    } else if above_space >= below_space {
        (anchor.1 - height - 8, true)
    } else {
        (anchor.1 + 10, false)
    }
}

fn place_window(hwnd: Hwnd, anchor: (i32, i32), y: i32, size: (i32, i32)) {
    if hwnd == 0 {
        return;
    }
    let wa = work_area_for(anchor.0, anchor.1);
    let x = anchor
        .0
        .clamp(wa.left + 2, (wa.right - size.0 - 2).max(wa.left + 2));
    // 这里只做安全收边，不再把上方位置强行拉回工作区顶部——那会重新压住光标。
    let y = y.clamp(wa.top + 2, (wa.bottom - size.1 - 2).max(wa.top + 2));
    // 对齐星语 `WeaselPanel::_Reposition`：每次定位都重新插入 TOPMOST 带。
    // 不能用 SWP_NOZORDER —— Immersive 宿主里 owned popup 会被搜索结果面板压到下面。
    // 同时把尺寸也设好（去掉 SWP_NOSIZE），这样调用点就不必先 MoveWindow 到
    // (0,0) 改尺寸再挪回来 —— 那会在每次按键时让窗口在屏幕左上角闪一帧。
    // 不能用 SWP_NOREDRAW：窗口跟随光标逐字移动时需要重绘来擦掉旧位置的像素，
    // 否则 Chromium 类宿主（WorkBuddy/文件管理器搜索框）里旧位置的候选栏会残留，
    // 看起来像「两个候选窗同时显示、来回闪烁」。
    unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            size.0,
            size.1,
            SWP_NOACTIVATE,
        );
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: Hwnd,
    msg: u32,
    w_param: usize,
    l_param: isize,
) -> isize {
    match msg {
        WM_PAINT => {
            let mut ps: PaintStruct = zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            if hdc != 0 {
                let state = OVERLAY.lock().unwrap();
                if state.layered {
                    // 星语整句面板：透明分层窗，逐像素 alpha 呈现（无白色整窗底/边框）。
                    let view = build_view(&state.overlay, state.upward);
                    if view.nova_panel.is_some() {
                        let mut rc: Rect = zeroed();
                        let max_w = if state.layout_max_w > 0 {
                            state.layout_max_w
                        } else if GetClientRect(hwnd, &mut rc) != 0 {
                            rc.right.max(1)
                        } else {
                            1
                        };
                        let layout = layout_state(&state, &view, max_w);
                        let theme: &CandTheme = &view.appearance.theme;
                        let mut wr = [0i32; 4];
                        GetWindowRect(hwnd, wr.as_mut_ptr());
                        cand_ui::present_cand_layered(
                            hwnd,
                            (wr[0], wr[1]),
                            &view,
                            &layout,
                            &state.fonts,
                            theme,
                            state.scale,
                            100,
                        );
                    }
                } else {
                    paint(hdc, hwnd, &state);
                }
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_ERASEBKGND => 1,
        WM_COPYDATA => {
            if NO_CARET_SUPPRESS.load(Ordering::Relaxed) {
                hide_from("no_caret");
                return 1;
            }
            if l_param != 0 {
                let cd = &*(l_param as *const CopyDataStruct);
                if cd.cb_data > 0 && !cd.lp_data.is_null() {
                    let bytes = std::slice::from_raw_parts(
                        cd.lp_data as *const u8,
                        cd.cb_data as usize,
                    );
                    if let Ok(text) = std::str::from_utf8(bytes) {
                        if let Ok(push) = serde_json::from_str::<OverlayPush>(text) {
                            update_overlay(
                                push.overlay.unwrap_or_default(),
                                (push.anchor_x, push.anchor_y),
                                push.owner_hint as Hwnd,
                                push.use_host_anchor,
                            );
                        }
                    }
                }
            }
            1
        }
        WM_LBUTTONDOWN => 0,
        WM_DESTROY => {
            let dead_hwnd = OVERLAY.lock().map(|s| s.hwnd).unwrap_or(0);
            if let Ok(mut state) = OVERLAY.lock() {
                unsafe { state.fonts.delete() };
                state.fonts = CandFonts::default();
                state.font_key = (String::new(), 0, 0, 0, 0);
                state.hwnd = 0;
                state.host_anchor_valid = false;
                state.anchor_locked = false;
            }
            notify_service_unregister(dead_hwnd);
            0
        }
        // 关键：未处理的消息（尤其 WM_NCCREATE/WM_CREATE）必须交给 DefWindowProcW。
        // 返回 0 会让 WM_NCCREATE 失败，CreateWindowExW 随之返回 NULL 且不设置错误码 ——
        // 这正是进程内候选窗一直创建不出来、服务只能退回跨进程浮窗的根因。
        _ => unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) },
    }
}

fn paint(hdc: isize, hwnd: Hwnd, state: &OverlayState) {
    let mut rc: Rect = unsafe { zeroed() };
    if unsafe { GetClientRect(hwnd, &mut rc) } == 0 {
        return;
    }
    let view = build_view(&state.overlay, state.upward);
    let max_w = if state.layout_max_w > 0 {
        state.layout_max_w
    } else {
        rc.right.max(1)
    };
    let layout = unsafe { layout_state(state, &view, max_w) };
    let theme: &CandTheme = &view.appearance.theme;
    unsafe {
        cand_ui::paint_cand(
            hdc,
            &view,
            &layout,
            &state.fonts,
            theme,
            state.scale,
            true,
        );
    }
}

fn ensure_window(owner: Hwnd, scale: i32) -> Hwnd {
    // 快路径：已有窗口且 owner 未变，直接复用。
    let stale = {
        let state = OVERLAY.lock().unwrap();
        if state.hwnd != 0 && state.owner == owner {
            return state.hwnd;
        }
        state.hwnd
    };
    // 销毁旧窗口**必须**在不持 OVERLAY 锁的情况下做。
    //
    // `DestroyWindow` 会同步把 WM_DESTROY 派发到本进程的 `overlay_wnd_proc`，
    // 而那里（WM_DESTROY 分支）同样要 `OVERLAY.lock()`。`std::sync::Mutex`
    // 不可重入 —— 持锁销毁就是同一线程自己把自己锁死，宿主 UI 线程永久挂起。
    //
    // 实测后果（SearchHost.exe）：开始菜单完全不能打字，候选栏不出现；
    // 服务侧所有 WM_COPYDATA 推送 `SendMessageTimeoutW` 都超时返回 0。
    // 触发条件是 owner 变化（第一次建窗时 CreateWindowEx 因 ERROR_ACCESS_DENIED
    // 退化成 owner=0，下一次 update_overlay 拿真实 owner 进来就必然走这条销毁路径）。
    if stale != 0 {
        unsafe {
            DestroyWindow(stale);
        }
        if let Ok(mut state) = OVERLAY.lock() {
            if state.hwnd == stale {
                state.hwnd = 0;
            }
        }
    }
    let class_name = wide("RustAiTsfInProcCandV1");
    // 窗口类的 hInstance 必须与 CreateWindowExW 传的一致。优先用本 DLL 的
    // HMODULE（FROM_ADDRESS，不加 PIN —— PIN 在部分宿主里会失败并返回 0，
    // 导致 hInstance=0、RegisterClassEx 注册畸形类、CreateWindowEx 全失败）。
    // 拿不到时退回宿主 exe 的 HMODULE：进程内窗口类用 exe 实例同样合法。
    let mut dll_handle = 0isize;
    unsafe {
        // 先试 PIN|FROM_ADDRESS（钉住 DLL，避免 CoFreeUnusedLibraries 卸载后
        // WndProc 变悬空）；部分宿主/上下文下该调用会失败，再退到仅 FROM_ADDRESS。
        let mut ok = GetModuleHandleExW(
            0x0000_0001 | 0x0000_0004,
            overlay_wnd_proc as *const u16,
            &mut dll_handle,
        );
        if ok == 0 || dll_handle == 0 {
            dll_handle = 0;
            ok = GetModuleHandleExW(0x0000_0004, overlay_wnd_proc as *const u16, &mut dll_handle);
        }
        if ok == 0 || dll_handle == 0 {
            dll_handle = GetModuleHandleW(null());
        }
    }
    debug_log_overlay(&format!("h_instance={}", dll_handle));
    let mut wc: WndClassExW = unsafe { zeroed() };
    wc.cb_size = std::mem::size_of::<WndClassExW>() as u32;
    wc.style = 3;
    wc.lpfn_wnd_proc = Some(overlay_wnd_proc);
    wc.h_instance = dll_handle;
    wc.h_cursor = unsafe { GetStockObject(0x7F00 /* IDC_ARROW */) };
    wc.hbr_background = unsafe { GetStockObject(0 /* WHITE_BRUSH */) };
    wc.lpsz_class_name = class_name.as_ptr();
    debug_log_overlay(&format!(
        "wndclass cb={} hcursor={} hbr={}",
        wc.cb_size, wc.h_cursor, wc.hbr_background
    ));
    // hwnd 声明在 unsafe 块之外：建窗结束后要在锁内写回状态。
    let mut hwnd: Hwnd = 0;
    unsafe {
        #[link(name = "user32")]
        extern "system" {
            fn GetAncestor(h_wnd: Hwnd, ga_flags: u32) -> Hwnd;
        }
        let atom = RegisterClassExW(&wc);
        debug_log_overlay(&format!("RegisterClassEx atom={} err={}", atom, GetLastError()));
        // active view 可能是子窗口，WS_POPUP 不接受子窗口作为 owner，
        // CreateWindowExW 会直接失败，服务就永远收不到注册消息（搜索面板
        // 里 `inproc=false` 的根因）。先试 active view（Immersive 宿主 Z 序最优），
        // 失败再退到它的顶层窗口，最后才用无 owner。
        let root = GetAncestor(owner, 2 /* GA_ROOT */);
        let mut owner_candidates = vec![owner];
        if root != 0 && root != owner {
            owner_candidates.push(root);
        }
        if owner != 0 {
            owner_candidates.push(0);
        }
        // 不要用 WS_EX_NOREDIRECTIONBITMAP：该样式告诉 DWM「窗口内容不参与合成」，        // 本意是给 DirectComposition 用的。候选窗是 GDI 绘制（FillRect/TextOutW），
        // 作为 owned popup 带上它后，绘制结果不会出现在屏幕上 —— 窗口 visible=1、
        // 位置尺寸都正确，但客户区是一片 WHITE_BRUSH 白，用户完全看不到候选栏。
        // （实测：候选窗自身 DC 读到 0xffffff，连背景色 0xF8FAFC 和文字都没有。）
        // 只用星语候选窗所需的最小集，CreateWindowEx 在受限宿主里也能成功。
        let ex_styles = [
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        ];
        'outer: for ex_style in ex_styles {
            for cand_owner in &owner_candidates {
                let cand_owner = *cand_owner;
                hwnd = CreateWindowExW(
                    ex_style,
                    class_name.as_ptr(),
                    wide("RustAI TSF In-Proc Candidate").as_ptr(),
                    WS_POPUP | WS_CLIPSIBLINGS,
                    0,
                    0,
                    10,
                    10,
                    cand_owner,
                    0,
                    dll_handle,
                    std::ptr::null_mut(),
                );
                let err = if hwnd == 0 { GetLastError() } else { 0 };
                debug_log_overlay(&format!(
                    "CreateWindowEx ex={:#x} owner={} -> hwnd={} err={}",
                    ex_style,
                    cand_owner,
                    hwnd,
                    err
                ));
                if hwnd != 0 {
                    break 'outer;
                }
            }
        }
        // 语义 owner 仍是 active view；实际创建可能已退到顶层窗口。
    }
    // 建窗期间同样不能持锁：WM_NCCREATE / WM_CREATE 会同步回调 `overlay_wnd_proc`。
    // 所以窗口属性统一在 unsafe 块结束后再写回。
    if let Ok(mut state) = OVERLAY.lock() {
        state.hwnd = hwnd;
        state.owner = owner;
        // 字体随窗口一起按 DPI/字号创建；refresh_fonts 内部按 key 去重，
        // update_overlay 里还会再调一次，保证字号设置变化时也重建。
        unsafe { refresh_fonts(&mut state, scale) };
    }
    hwnd
}

/// 兼容旧调用点；新代码请传 active view owner。
pub fn set_host_anchor(anchor: (i32, i32)) {
    set_host_anchor_with_owner_ex(anchor, 0, true);
}

/// TSF 在宿主进程内量到真实插入符锚点（已转成物理像素），并记住 active view 窗口。
///
/// 星语 `CCandidateList::_MakeUIWindow` 用 `_GetActiveWnd()`（即 `ITfContextView::GetWnd`）
/// 作为 popup 的 owner，而不是 `GA_ROOT` 的整屏 Immersive 顶层窗口 —— 后者会让候选窗
/// 落到开始菜单搜索结果面板的 Z 序带下面，这正是用户看到的「候选栏在背面」。
pub fn set_host_anchor_with_owner(anchor: (i32, i32), owner: Hwnd) {
    set_host_anchor_with_owner_ex(anchor, owner, true);
}

/// `authoritative=false` 表示这份坐标来自窗口兜底（win_fallback），不是真实插入符。
///
/// 用户实测：开始菜单和 WorkBuddy 的 TSF `GetTextExt` 取不到排版，旧代码把
/// "(窗口左+24, 窗口底-60)" 当成真实锚点并锁定；服务侧探到的真实坐标因此永远被忽略，
/// 表现为「候选栏不实时跟光标、切换一次窗口后才恢复」。兜底坐标不能再参与锁定。
pub fn set_host_anchor_with_owner_ex(anchor: (i32, i32), owner: Hwnd, authoritative: bool) {
    debug_log_overlay(&format!(
        "host anchor ({},{}) owner={} authoritative={}",
        anchor.0, anchor.1, owner, authoritative
    ));
    // owner 与锚点有关：active view 变了就说明换了输入框/宿主，必须重新取锚点。
    if owner != 0 {
        if let Ok(mut state) = OVERLAY.lock() {
            if state.view_owner != owner {
                state.view_owner = owner;
                state.anchor_locked = false;
                state.host_anchor_valid = false;
            }
        }
    }
    if anchor.0 <= 0 || anchor.1 <= 0 {
        return;
    }
    if !authoritative {
        // 只解锁，不采用。update_overlay() 会改用服务推送过来的 anchor。
        unlock_anchor();
        return;
    }
    clear_missing_caret_suppression();
    // 记下「真量到过」的锚点。壳层宿主的搜索框位置是固定的，
    // 量到一次之后即使后续量不到（文档为空、没有排版）也能直接复用。
    // 写入前先做合理性检查：缓存会把一次坏测量放大成持续错误。
    //
    // **只在壳层宿主里写缓存**。这两个缓存是给「开始菜单搜索框是单行输入框」
    // 这个前提服务的（x 随文字增长、y 恒定）。记事本 / Typora 是多行编辑器，
    // 换行后 y 本来就会变；如果它们的坐标也写进来，ANCHOR_MIN 会记下某个
    // 别的程序的 y，随后把开始菜单的候选栏拉到那个高度上去。
    if crate::tsf_com::is_current_process_shell_host()
        && anchor_looks_sane(owner, anchor.0, anchor.1)
    {
        if let Ok(mut g) = LAST_GOOD_ANCHOR.lock() {
            *g = (anchor.0, anchor.1);
        }
        track_anchor_min(anchor.0, anchor.1);
    }
    // 星语 50px sticky 会吞掉连续输入时光标右移（<50px 的位移完全不刷新），
    // 用户明确要求「实时跟着光标走」。这里只在极小抖动范围内保持不变。
    const ANCHOR_STICKY_PX: i32 = 4;
    if let Ok(mut state) = OVERLAY.lock() {
        if state.anchor_locked
            && (anchor.0 - state.anchor.0).abs() <= ANCHOR_STICKY_PX
            && (anchor.1 - state.anchor.1).abs() <= ANCHOR_STICKY_PX
        {
            return;
        }
        state.anchor = anchor;
        state.host_anchor_valid = true;
        state.anchor_locked = false; // 交给 update_overlay 在真正显示时重新锁定
    }
}

/// 组合结束：解锁锚点，下一次组合重新定位。
pub fn unlock_anchor() {
    if let Ok(mut state) = OVERLAY.lock() {
        state.anchor_locked = false;
        state.host_anchor_valid = false;
    }
}

/// 普通桌面宿主：IPC 响应带回候选数据，直接刷新进程内候选窗。
pub fn update_from_ipc(overlay: TsfCandidateOverlay, anchor: (i32, i32), owner: Hwnd) {
    // 走 IPC 的普通宿主先由 TSF 量到锚点并调用 set_host_anchor，
    // 这里让宿主锚点优先于 IPC 携带的原始坐标。
    //
    // 注意：这里**不能**用 NO_CARET_SUPPRESS 提前隐藏。首次按键时宿主往往还没排版，
    // 锚点必然不是权威值，一旦在这里 hide，用户会看到「第一个字母没有候选栏」，
    // 第二个字母才出现——比位置略有偏差更糟。该标志只用于 WM_COPYDATA（壳层）路径。
    update_overlay(overlay, anchor, owner, true);
}

/// 用刚锁定/更新的宿主锚点重新摆放并刷新候选窗。
///
/// 对齐星语的做法（`_UpdateCompositionWindowSync` → `_SetCompositionPosition`）：
/// **位置必须在同一进程内、在显示之前算好**。星语的 DLL 直接把自己的 `RECT`
/// 交给自己的面板对象，没有任何跨进程往返。
///
/// 我们的链路是 DLL → 服务 → DLL：服务对壳层宿主只能拿到整个开始菜单面板的矩形，
/// 推回来的锚点是猜测值。如果先按它显示、等 ANCHOR 到了再挪，用户就会看到
/// 候选栏先出现在错误位置（实测 (558,8)，搜索框右上方）。
///
/// 所以壳层分支锁定锚点后立刻调这里，用自己量到的坐标重摆一次，
/// 让错误位置连一帧都留不下。
pub fn reposition_with_host_anchor(owner_hint: Hwnd) {
    let (overlay, owner, hwnd) = {
        let Ok(state) = OVERLAY.lock() else {
            return;
        };
        if state.hwnd == 0 || !state.host_anchor_valid || !state.overlay.visible {
            return;
        }
        let owner = if owner_hint != 0 {
            owner_hint
        } else {
            state.view_owner
        };
        (state.overlay.clone(), owner, state.hwnd)
    };
    // **只在窗口已经显示时重摆，绝不在这里把窗口显示出来。**
    //
    // 否则上屏那一键会闪一下：`sink_on_key_down` 先调这里（用上一轮的旧内容
    // 显示窗口），紧接着 IPC 返回「无候选」，`hide_if_visible` 又把它隐藏。
    // 日志实测：
    // ```text
    // [37663] enter update_overlay visible=true ... visible_after_show=1
    // [37667] HIDE reason=key_down:no_overlay was_visible=1
    // ```
    // 用户看到的就是「一打字候选栏就闪一下 / 被关掉」。
    //
    // 而「锚点刚锁定、要盖掉服务推来的猜测值」这个目的仍然成立：窗口若还没显示，
    // 稍后 `update_from_ipc` 里的 `update_overlay` 会因为 `host_anchor_valid`
    // 已经为真而直接采用宿主锚点，不需要这里提前显示。
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return;
    }
    // anchor 参数传 (0,0)：宿主锚点已有效，`update_overlay` 会优先用它。
    update_overlay(overlay, (0, 0), owner, true);
}

/// 最近一次**真量到**的宿主锚点 `(owner, x, y)`。
///
/// 为什么需要它：开始菜单搜索框是空的，`GetTextExt` 对空文档拿不到排版，
/// 第一次输入时无论怎么查都量不到真实插入符。但那个搜索框的位置是固定的 ——
/// 只要在同一个宿主窗口里成功量到过一次（比如用户按过 Ctrl 或退格，或者
/// 已经上屏过文字），后面每次开菜单都能直接复用，不必再等一次「按 Ctrl 归位」。
static LAST_GOOD_ANCHOR: Mutex<(i32, i32)> = Mutex::new((0, 0));

/// 本进程内见过的**最小** x / y。
///
/// 壳层宿主的搜索框是**单行输入框**，这两条性质直接解决两个用户实测问题：
///
/// - **x**：光标 x 随文字向右增长，最小 x 就是「搜索框为空时光标在哪」。
///   关掉菜单再打开时搜索框被清空，光标回到最左 —— 此时应当用最小 x，
///   而不是沿用上一次长句末尾的 x（用户截图：重开菜单后候选栏飘到屏幕右侧）。
/// - **y**：单行输入框的纵向位置恒定。但上屏之后 `GetTextExt` 偶发返回一个
///   **低 120px** 的矩形（实测 (234,555) vs (234,435)），导致「上屏后接着打字
///   候选栏掉下去、再上屏又回来」。取最小值能自动滤掉这种偶发高值。
///
/// **故意不按 owner 索引**：SearchHost 每次开菜单都会换一个新的 XAML 宿主窗口
/// （日志实测 owner 从 984126 变成 11535132），按 owner 索引会让缓存和复位全部
/// 失配 —— 这正是「重开菜单还是上次位置」的直接原因。壳层进程里只有一个搜索框，
/// 用单槽单调最小值即可。
static ANCHOR_MIN: Mutex<(i32, i32)> = Mutex::new((0, 0));

/// 记录一次锚点观测，维护 `ANCHOR_MIN`。
fn track_anchor_min(x: i32, y: i32) {
    if x <= 0 || y <= 0 {
        return;
    }
    if let Ok(mut m) = ANCHOR_MIN.lock() {
        if m.0 <= 0 || m.1 <= 0 {
            *m = (x, y);
        } else {
            m.0 = m.0.min(x);
            m.1 = m.1.min(y);
        }
    }
}

/// 单行输入框里 y 的容差。超过这个幅度就认为量到的是偶发高值。
const SINGLE_LINE_Y_TOLERANCE: i32 = 60;

/// 锚点合理性检查：必须落在 owner 窗口矩形（外扩 128px）以内。
///
/// 为什么需要：缓存会把**一次**坏测量放大成持续错误。实测缓存里曾存进
/// `(114,2406)`（屏幕外的兜底坐标），之后连续两次开菜单候选栏都被拉到那里，
/// 直到 DLL 重新量到 `(262,435)` 才自愈。写入缓存前必须先过这一关。
///
/// 拿不到 owner 矩形时一律放行，宁可不用这个检查也不能误杀正常锚点。
fn anchor_looks_sane(owner: Hwnd, x: i32, y: i32) -> bool {
    if x <= 0 || y <= 0 {
        return false;
    }
    if owner == 0 {
        return true;
    }
    let mut wr = [0i32; 4];
    if unsafe { GetWindowRect(owner, wr.as_mut_ptr()) } == 0
        || wr[2] <= wr[0]
        || wr[3] <= wr[1]
    {
        return true;
    }
    const MARGIN: i32 = 128;
    x >= wr[0] - MARGIN
        && x <= wr[2] + MARGIN
        && y >= wr[1] - MARGIN
        && y <= wr[3] + MARGIN
}

/// 壳层宿主里主动量一次宿主锚点。
///
/// **根因**：桌面守护服务为了绕开 AppContainer 环回限制，用低级键盘钩子直接
/// 吃掉字母键（`eat=true` → 钩子返回 1）。被吃掉的键不会进入宿主消息队列，
/// 宿主自然也不会调用 TSF 的 `ITfKeyEventSink::OnKeyDown`，`sink_on_key_down`
/// 里那条 `GetScreenExt` 分支一次都跑不到 —— 锚点始终为空，窗口只能吃服务
/// 跨进程猜出来的坐标。
///
/// 日志实证（SearchHost.exe）：
/// ```text
/// [80346] hook key done ... vk=75 eat=true     ← 吃了，DLL 收不到
/// [84720] hook key done ... vk=8  eat=false    ← 放行（退格），DLL 收到
/// [84723] host anchor (290,435) authoritative=true
/// ```
/// 这正好对上用户的两句反馈：「第一次输入在右上方」「按一下 Ctrl 就回到正确位置」
/// 「退格删除完再打字也回到正确位置」—— 因为 Ctrl 和退格是 `eat=false` 的键。
///
/// 所以这里不等按键：直接用 TIP 缓存的 `ITfThreadMgr` 反查焦点视图量一次。
/// 只在「壳层宿主 + 还没有宿主锚点」时触发，量到就锁定，服务推来的猜测值随之失效。
fn maybe_measure_host_anchor(owner: Hwnd) {
    // 防重入：这条路径是在 WM_COPYDATA（服务 SendMessage 过来）里跑的，
    // 量坐标要走 COM。万一宿主在查询过程中派发了消息，会重新进到
    // update_overlay → 又调这里，绕成环。用一次性的闸门挡掉。
    static MEASURING: AtomicBool = AtomicBool::new(false);
    if MEASURING.swap(true, Ordering::SeqCst) {
        return;
    }
    let need = {
        let Ok(state) = OVERLAY.lock() else {
            MEASURING.store(false, Ordering::SeqCst);
            return;
        };
        !state.host_anchor_valid
    };
    if !need || !crate::tsf_com::is_current_process_shell_host() {
        MEASURING.store(false, Ordering::SeqCst);
        return;
    }
    let measured = unsafe { crate::tsf_com::measure_anchor_from_thread_mgr() };
    MEASURING.store(false, Ordering::SeqCst);
    // 量不到就退到「上次真量到的锚点」。开始菜单搜索框为空时 `GetTextExt`
    // 拿不到排版，这是常态，不是异常 —— 但同一个搜索框的位置不会变。
    let anchor = measured.or_else(|| {
        let g = LAST_GOOD_ANCHOR.lock().ok()?;
        // 单槽、不按 owner 过滤：SearchHost 每次开菜单都换 owner，
        // 按 owner 匹配会让缓存永远失效（见 ANCHOR_MIN 的注释）。
        if g.0 > 0 && g.1 > 0 {
            Some((g.0, g.1))
        } else {
            None
        }
    });
    let Some((x, y)) = anchor else {
        debug_log_overlay("measure FAILED and no cached anchor");
        return;
    };
    if !anchor_looks_sane(owner, x, y) {
        debug_log_overlay(&format!("measure anchor ({},{}) rejected (out of owner)", x, y));
        return;
    }
    // 单行输入框：纵向位置恒定，把偶发的「低 120px」高值压回历史最小值。
    // 上屏之后 `GetTextExt` 会偶发返回 (234,555)，而同一搜索框的正确值是 (234,435)，
    // 不压的话表现就是「上屏后接着打字候选栏掉下去、再上屏又回来」。
    let y = if let Ok(m) = ANCHOR_MIN.lock() {
        if m.1 > 0 && y > m.1 + SINGLE_LINE_Y_TOLERANCE {
            debug_log_overlay(&format!(
                "clamp anchor y {} -> {} (single-line box)",
                y, m.1
            ));
            m.1
        } else {
            y
        }
    } else {
        y
    };
    debug_log_overlay(&format!(
        "measure anchor ({},{}) from_cache={} source={}",
        x,
        y,
        measured.is_none(),
        crate::tsf_com::last_caret_source()
    ));
    set_host_anchor_with_owner_ex((x, y), owner, true);
}

/// 更新候选窗内容与位置。owner 变化时重建窗口（对齐星语 `_MakeUIWindow`）。
///
/// `prefer_host_anchor` = true 时，若宿主进程内已量到有效锚点则以它为准，
/// 忽略 `anchor` 参数（服务跨进程探测的坐标在 DPI 缩放 / Immersive 宿主里不可靠）。
pub fn update_overlay(
    overlay: TsfCandidateOverlay,
    anchor: (i32, i32),
    owner_hint: Hwnd,
    prefer_host_anchor: bool,
) {
    if !overlay.visible {
        hide_from("update_overlay:visible=false"); // 内部已 unlock_anchor()
        return;
    }
    // owner 优先级：服务显式指定 > TSF 记下的 active view > 前景顶层窗口。
    // 开始菜单 / 搜索框里必须用 active view，不能用 GA_ROOT 整屏面板。
    let remembered_owner = OVERLAY.lock().map(|s| s.view_owner).unwrap_or(0);
    let owner = if owner_hint != 0 {
        owner_hint
    } else if remembered_owner != 0 {
        remembered_owner
    } else {
        unsafe { GetForegroundWindow() }
    };
    debug_log_overlay(&format!(
        "enter update_overlay visible={} owner_hint={} remembered={} owner={} candidates={}",
        overlay.visible,
        owner_hint,
        remembered_owner,
        owner,
        overlay.candidates.len()
    ));
    let dpi = if owner != 0 {
        unsafe { GetDpiForWindow(owner) }
    } else {
        96
    };
    let scale = if dpi == 0 { 100 } else { (dpi * 100 / 96) as i32 };
    // 壳层宿主：服务吃掉按键 → OnKeyDown 不来 → 锚点永远为空。这里补量一次。
    maybe_measure_host_anchor(owner);
    let hwnd = ensure_window(owner, scale);
    debug_log_overlay(&format!("ensure_window -> hwnd={}", hwnd));
    if hwnd == 0 {
        return;
    }
    // 锚点优先级：宿主进程内 TSF 量到的真实插入符 > 服务跨进程推送的兜底坐标
    let (anchor, from_host) = {
        let mut state = OVERLAY.lock().unwrap();
        let from_host = prefer_host_anchor && state.host_anchor_valid;
        let chosen = if from_host { state.anchor } else { anchor };
        state.anchor = chosen;
        // 首次拿到有效锚点即锁定（星语 _inputRcSet）：之后同一组合内
        // 服务推送的兜底坐标与宿主重排产生的新坐标都不能再挪动窗口。
        if chosen.0 > 0 && chosen.1 > 0 {
            state.host_anchor_valid = true;
            state.anchor_locked = true;
        }
        (chosen, from_host)
    };
    // TSF 给的是物理像素；DPI 未感知宿主里的窗口坐标是逻辑像素，需要换算，
    // 否则 200% 缩放下候选窗会落到光标的右下方两倍距离处。
    let anchor = if from_host {
        unsafe { host_anchor_to_window_coords(owner, anchor) }
    } else {
        anchor
    };
    // 光标贴着屏幕底部时，候选窗必须避让输入框。
    // 尺寸必须用真实字体实测（不再用 est_text_w 估算），否则拼音音节多时窗口偏窄会裁字。
    let wa = work_area_for(anchor.0, anchor.1);
    let max_w = ((wa.right - wa.left) - px(24, scale)).max(px(160, scale));
    let (size, y, layered_changed, layered_now, upward_now) = {
        let mut state = OVERLAY.lock().unwrap();
        state.overlay = overlay;
        // 字号/字体族设置或 DPI 变化后重建字体（ensure_window 快路径不会处理这些）。
        unsafe { refresh_fonts(&mut state, scale) };
        let mut view = build_view(&state.overlay, false);
        let mut layout = unsafe { layout_state(&state, &view, max_w) };
        state.layout_max_w = max_w;
        // 整句面板走透明分层窗；普通候选栏保持原来的 GDI 窗口。
        let layered_now = view.nova_panel.is_some();
        let layered_changed = state.layered != layered_now;
        state.layered = layered_now;
        let (y, upward) = choose_overlay_y(wa, anchor, layout.h, layered_now);
        let upward_now = upward && layered_now;
        if upward_now {
            // 向上生长会翻转面板内各段的上下顺序（高度不变），重算热区与尺寸。
            view.upward = true;
            layout = unsafe { layout_state(&state, &view, max_w) };
        }
        state.upward = upward_now;
        debug_log_overlay(&format!(
            "layout scale={} max_w={} w={} h={} upward={} syls={} caret={:?} pinned={:?} cands={:?}",
            scale,
            max_w,
            layout.w,
            layout.h,
            upward_now,
            view.syllables.len(),
            view.syllables.iter().map(|s| s.caret_chars).collect::<Vec<_>>(),
            view.syllables.iter().map(|s| s.pinned).collect::<Vec<_>>(),
            view.candidates.iter().map(|c| c.text.as_str()).collect::<Vec<_>>()
        ));
        ((layout.w, layout.h), y, layered_changed, layered_now, upward_now)
    };
    if layered_changed {
        unsafe {
            cand_ui::set_window_layered(hwnd, layered_now);
            // 整句面板透明浮层去掉 DWM 圆角/描边（否则透明区域外会多出一圈浅灰边框）。
            cand_ui::set_window_plain_frame(hwnd, layered_now, 0xFFFF_FFFF);
        }
    }
    // 先把窗口定位到光标处并设好尺寸，最后才显示。
    // 旧顺序是 MoveWindow(hwnd,0,0,...) → ShowWindow → place_window，
    // 窗口会先在屏幕左上角以目标尺寸显示一帧，再被挪到光标处 —— 每敲一个键
    // 都重演一次，表现为候选栏在「左上角 ↔ 光标处」疯狂闪烁。
    // 现在 place_window 自身会一并设尺寸，显示前窗口已在正确位置，杜绝闪烁。
    place_window(hwnd, anchor, y, size);
    unsafe {
        ShowWindow(hwnd, SW_SHOWNA);
    }
    let visible_after_show = unsafe { IsWindowVisible(hwnd) };
    debug_log_overlay(&format!(
        "owner={} view_owner={} hwnd={} anchor=({},{}) y={} upward={} shown={} visible_after_show={}",
        owner,
        remembered_owner,
        hwnd,
        anchor.0,
        anchor.1,
        y,
        upward_now,
        OVERLAY.lock().map(|s| s.overlay.candidates.len()).unwrap_or(0),
        visible_after_show
    ));
    unsafe {
        InvalidateRect(hwnd, null(), 1);
    }
    notify_service_registration(hwnd);
}

pub fn hide() {
    hide_from("default");
}

/// 只在候选窗**确实可见**时才隐藏。
///
/// 用途：`sink_on_key_down` 里服务返回「没有候选」时。非组合态下每个放行的键
/// （Ctrl / 方向键 / 退格 / 空格上屏后的那次）都会返回 `overlay = None`，
/// 如果无条件调 `hide_from`，会顺带 `unlock_anchor()` 把已锁定的宿主锚点解掉，
/// 下一个字母又要重新定位，候选窗会先跳一下再归位。
pub fn hide_if_visible(reason: &str) {
    let hwnd = OVERLAY.lock().map(|s| s.hwnd).unwrap_or(0);
    if hwnd == 0 || unsafe { IsWindowVisible(hwnd) } == 0 {
        return;
    }
    hide_from(reason);
}

/// 带来源标签的隐藏，便于在 `ime_inproc_debug.log` 里区分是谁把候选窗关掉了。
/// 这是排查「打字时候选栏一闪而过 / 根本不显示」的关键埋点：只要看到 hide
/// 紧跟在 `update_overlay ... shown=N` 之后，就能锁定是哪一个调用源在打架。
pub fn hide_from(reason: &str) {
    let hwnd = OVERLAY.lock().map(|s| s.hwnd).unwrap_or(0);
    let was_visible = if hwnd != 0 {
        unsafe { IsWindowVisible(hwnd) }
    } else {
        0
    };
    debug_log_overlay(&format!(
        "HIDE reason={} hwnd={} was_visible={}",
        reason, hwnd, was_visible
    ));
    if hwnd != 0 {
        unsafe {
            ShowWindow(hwnd, 0 /* SW_HIDE */);
        }
    }
    // 缓存里的 overlay 也必须标成不可见。
    //
    // 否则 `reposition_with_host_anchor()` 会拿这份**陈旧但 visible=true** 的
    // 内容再调一次 `update_overlay`，把窗口重新显示出来 —— 实测开始菜单里
    // 退格把拼音删光、窗口已经隐藏之后，紧跟着的放行退格触发 `sink_on_key_down`
    // 重摆一次，候选栏带着上一轮 5 个候选又冒出来，还跳到面板底部。
    if let Ok(mut state) = OVERLAY.lock() {
        state.overlay.visible = false;
    }
    // 宿主失焦 = 开始菜单被关掉。搜索框下次打开时是空的，光标回到最左，
    // 所以缓存锚点的 x 必须复位到「见过的最小 x」，否则会沿用上一次长句末尾的
    // 位置（用户实测：打长句后关掉重开，候选栏还停在屏幕右侧）。
    // y 保持不动 —— 单行输入框的纵向位置不随内容变化。
    if reason == "focus_loss" {
        if let Ok(m) = ANCHOR_MIN.lock() {
            if m.0 > 0 && m.1 > 0 {
                if let Ok(mut g) = LAST_GOOD_ANCHOR.lock() {
                    g.0 = m.0;
                    g.1 = m.1;
                    debug_log_overlay(&format!("reset cached anchor to empty-box ({},{})", m.0, m.1));
                }
            }
        }
    }
    // 组合结束，下一轮允许重新锁定锚点
    unlock_anchor();
}

/// Immersive/AppContainer 宿主不会走 TSF 按键路径（按键由全局钩子接管），
/// 但仍需在激活时建好进程内窗口并向服务注册，才能让服务把候选推过来。
/// owner 必须取 TSF 的 active view，而不是前景顶层窗口。
pub fn ensure_registered(owner_hint: Hwnd) {
    let remembered_owner = OVERLAY.lock().map(|s| s.view_owner).unwrap_or(0);
    let owner = if owner_hint != 0 {
        owner_hint
    } else if remembered_owner != 0 {
        remembered_owner
    } else {
        unsafe { GetForegroundWindow() }
    };
    let (hwnd, current_owner) = OVERLAY
        .lock()
        .map(|s| (s.hwnd, s.owner))
        .unwrap_or((0, 0));
    if hwnd != 0 && current_owner == owner {
        notify_service_registration(hwnd);
        return;
    }
    // owner 变了：ensure_window 内部会销毁旧窗并按新 owner 重建。
    let w = ensure_window(owner, 100);
    if w != 0 {
        unsafe {
            ShowWindow(w, 0 /* SW_HIDE */);
        }
        notify_service_registration(w);
    }
}

/// 把本进程内候选窗 HWND 注册给中央服务，供 Immersive 宿主走 WM_COPYDATA 推送。
///
/// REGISTER 必须去重，但**不能只按候选窗 HWND 去重**：服务被 dev_reload / 安装器
/// 重启后，服务窗口 HWND 会变，而宿主进程里的 DLL 还活着、候选窗 HWND 没变。
/// 旧代码因此不再注册，服务以为没有进程内候选窗，又画一份跨进程浮窗，
/// 与宿主进程内候选窗同时显示 —— 用户看到的就是「两个候选窗」。
static REGISTERED_HWND: AtomicIsize = AtomicIsize::new(0);
static REGISTERED_SERVICE_HWND: AtomicIsize = AtomicIsize::new(0);
/// 当前宿主没有有效插入符时，禁止显示候选窗。
/// Pulse 文件管理器的搜索面板会先弹历史列表、此时 TSF 上下文里没有光标；
/// 旧代码照样创建/定位候选窗并和面板重叠，实测会把 Pulse 拖崩。
static NO_CARET_SUPPRESS: AtomicBool = AtomicBool::new(false);

pub fn suppress_overlay_for_missing_caret() {
    NO_CARET_SUPPRESS.store(true, Ordering::Relaxed);
}

pub fn clear_missing_caret_suppression() {
    NO_CARET_SUPPRESS.store(false, Ordering::Relaxed);
}

fn notify_service_registration(hwnd: Hwnd) {
    if hwnd == 0 {
        return;
    }
    let class_name = wide("RustAiGlobalImeCandOverlayV1");
    let service_hwnd = unsafe { FindWindowW(class_name.as_ptr(), null()) };
    if service_hwnd == 0 {
        return;
    }
    // 服务收到 REGISTER 会回推 WM_COPYDATA → DLL update_overlay → 又调这里。
    // 只要「候选窗 HWND + 服务 HWND」都没变就不再发，避免 REGISTER ↔ push 重入风暴；
    // 但服务重启导致服务 HWND 变化时，必须重新注册一次。
    if REGISTERED_HWND.load(Ordering::Relaxed) == hwnd
        && REGISTERED_SERVICE_HWND.load(Ordering::Relaxed) == service_hwnd
    {
        return;
    }
    REGISTERED_HWND.store(hwnd, Ordering::Relaxed);
    REGISTERED_SERVICE_HWND.store(service_hwnd, Ordering::Relaxed);
    debug_log_overlay(&format!(
        "REGISTER hwnd={} service={} pid={}",
        hwnd,
        service_hwnd,
        std::process::id()
    ));
    unsafe {
        // 先报 UI 协议版本再注册：服务先看到版本消息，才能判断这个 DLL 是否支持
        // 透明整句面板；旧版 DLL 不会发版本消息，服务会接管显示。
        PostMessageW(
            service_hwnd,
            WM_APP_TSF_UI_VERSION,
            UI_PROTOCOL_VERSION,
            hwnd,
        );
        PostMessageW(
            service_hwnd,
            WM_APP_TSF_OVERLAY_REGISTER,
            std::process::id() as usize,
            hwnd,
        );
    }
}

/// 候选窗被销毁时通知服务注销，避免服务继续拿着失效 HWND 并误判「已有 inproc 窗口」。
fn notify_service_unregister(hwnd: Hwnd) {
    let service_hwnd = REGISTERED_SERVICE_HWND.load(Ordering::Relaxed);
    if service_hwnd == 0 || hwnd == 0 {
        return;
    }
    unsafe {
        PostMessageW(
            service_hwnd,
            WM_APP_TSF_OVERLAY_REGISTER,
            std::process::id() as usize,
            0, // l_param=0 表示注销本 PID 的候选窗
        );
    }
    REGISTERED_HWND.store(0, Ordering::Relaxed);
}

/// 兼容旧调用点：供外部查询服务 IPC 端口（避免常量重复）。
pub const fn ipc_port() -> u16 {
    TSF_IPC_PORT
}

#[cfg(test)]
mod tests {
    use super::{build_view, px, TsfCandidateOverlay};

    #[test]
    fn px_scales_linear_and_is_monotonic() {
        assert_eq!(px(16, 100), 16);
        assert_eq!(px(16, 200), 32);
        assert_eq!(px(32, 150), 48);
        assert!(px(12, 250) >= px(12, 200));
    }

    #[test]
    fn build_view_maps_service_fields() {
        let mut o = TsfCandidateOverlay::default();
        o.preedit_spans = vec![("ni".into(), true), ("hao".into(), false)];
        o.sentence = "你好".into();
        o.sentence_parts = vec![("你好".into(), false)];
        o.candidates = vec!["你好".into(), "拟好".into()];
        o.candidate_hints = vec![None, Some("ni hao".into())];
        o.candidate_ai = vec![false, true];
        o.selected = 1;
        o.has_prev_page = true;
        let v = build_view(&o, false);
        assert_eq!(v.syllables.len(), 2);
        assert!(v.syllables[0].active);
        assert_eq!(v.sentence.as_ref().unwrap().parts.len(), 1);
        assert_eq!(v.candidates.len(), 2);
        assert_eq!(v.candidates[1].num, 2);
        assert!(v.candidates[1].selected);
        assert!(v.candidates[1].ai);
        assert_eq!(v.candidates[1].hint.as_deref(), Some("ni hao"));
        assert!(v.prev_enabled);
        assert!(!v.next_enabled);
    }

    #[test]
    fn build_view_keeps_caret_and_pinned_state() {
        let mut o = TsfCandidateOverlay::default();
        o.preedit_spans = vec![("ni".into(), true), ("hao".into(), false)];
        o.preedit_caret_chars = vec![Some(1), None];
        o.preedit_pinned = vec![true, false];
        let v = build_view(&o, false);
        assert_eq!(v.syllables[0].caret_chars, Some(1));
        assert!(v.syllables[0].pinned);
        assert_eq!(v.syllables[1].caret_chars, None);
        assert!(!v.syllables[1].pinned);
    }

    #[test]
    fn old_overlay_without_caret_fields_still_renders() {
        let mut o = TsfCandidateOverlay::default();
        o.preedit_spans = vec![("ni".into(), true)];
        let v = build_view(&o, false);
        assert_eq!(v.syllables[0].caret_chars, None);
        assert!(!v.syllables[0].pinned);
    }

    #[test]
    fn hidden_preedit_drops_syllables() {
        let mut o = TsfCandidateOverlay::default();
        o.preedit_spans = vec![("ni".into(), true)];
        o.appearance.show_preedit = false;
        let v = build_view(&o, false);
        assert!(v.syllables.is_empty());
    }
}
