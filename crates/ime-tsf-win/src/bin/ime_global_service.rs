#![windows_subsystem = "windows"]
//! `ime-global-service` (`RustAI拼音输入法.exe`):
//! Windows 全局系统级 AI 拼音输入法常驻服务 + 无焦点置顶跟随候选框 + 右下角悬浮状态栏
//!
//! 核心能力：
//! 1. **全局任何软件内直接打字 (`WH_KEYBOARD_LL` + `SendInput(KEYEVENTF_UNICODE)`)**：
//!    支持在记事本、微信、Chrome/Edge 浏览器、VS Code、Cursor、Word、终端等所有 Windows 窗口中直接输入！
//! 2. **无焦点置顶悬浮候选框 (`WS_POPUP | WS_EX_TOPMOST | WS_EX_NOACTIVATE`)**：
//!    鼠标点击悬浮框上的拼音音节、候选词或翻页按钮时，**绝不抢夺当前打字窗口的焦点**，选词后直接上屏到目标窗口。
//! 3. **完整继承标准输入法交互**：
//!    - `←` / `→` 方向键或鼠标点击预编辑栏音节，光标 `|` 在拼音音节上移动，下方候选词自动联动对应音节；
//!    - 句中拼音输错时，移动光标 `|` 按 `Backspace` / `Delete` / `a-z` 原地改错，按空格直接整句上屏；
//!    - `Shift` 键或点击右下角悬浮状态条切换【中/英】模式；支持中文标点自动转换与前台应用进程场景自动识别。

use ime_ai::{
    AiPolicy, AiProvider, BuiltinModelTier, DualModeAiOrchestrator, ManagedLocalLlm,
    NovaConfig, NovaEngine, NovaGenerator, NovaModelTier, OpenAiCompatibleClient, MANAGED_LLM_BASE_URL,
};
use ime_llm::{NovaLlmScorer, NovaTreeScorer};
use ime_core::{AppScene, ImeCoreEngine, ShuangpinScheme};
use ime_lexicon::CompiledLexicon;
use ime_session::{
    resolve_paired_action, smart_chinese_punctuation, win32_vk_to_punct_ascii, PairedAction,
    PairedPunctuationStack, SmartPunctuationContext,
};
use ime_tsf_win::{
    activate_tsf_profile_for_current_user, cand_ui, ensure_appcontainer_dir_acl,
    invalidate_tsf_active_cache, is_shell_appcontainer_host, is_tsf_com_registered,
    registered_tip_dll_path, registered_tip_dll_path_x86, send_tsf_ipc,
    CandTheme, CandidateAppearance, CandidateLayout, CandidateMode, CandidateWindowViewModel, ImePersistentConfig,
    NOVA_COLOR_FIELDS, NOVA_STYLE_FIELDS,
    KeyAction, LocalModelMode, OverlayAppearance, PreeditMode, TsfCandidateOverlay, TsfIpcRequest,
    TsfIpcResponse, TsfNovaAlternative, TsfNovaBlock,
    TsfKeySession, VirtualKey, TSF_IPC_PORT, OverlayPush, WM_APP_TSF_CANCEL_COMPOSITION,
    WM_APP_TSF_OVERLAY_ANCHOR, WM_APP_TSF_OVERLAY_REGISTER, WM_APP_TSF_SHIFT_ARMED,
    WM_APP_TSF_TIP_STATE, WM_APP_TSF_UI_VERSION,
};
use ime_tsf_win::cand_ui::{
    build_nova_panel, map_word_range_to_keys, CandAltItem, CandAltView, CandCandidate, CandFonts,
    CandLayout, CandSentence, CandSyllable, CandView, NovaAltInput, NovaChipInput, SpotKind,
};
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::null;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static DOWNLOAD_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static TSF_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);
/// 当前组合所属的宿主进程 PID（由 TSF `key_down` 写入，提交/取消后清零）。
/// 用于过滤其它后台进程发来的 `deactivate` / 焦点丢失取消消息，避免误关前景候选栏。
static COMPOSITION_OWNER_PID: AtomicU32 = AtomicU32::new(0);
/// 当前 Nova 是否真正走进程内前缀树打分（false 时仍走 llama-server HTTP 回退）。
static NOVA_INPROC_ACTIVE: AtomicBool = AtomicBool::new(false);
/// 宿主进程内 TSF 候选窗注册信息（照抄星语 in-process UI 路线）。
/// 老版本 DLL 不会注册，服务继续画跨进程 topmost 浮窗，保持向后兼容。
static INPROC_CAND_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static INPROC_CAND_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// 所有仍存活的宿主进程内候选窗注册：(PID, HWND, 最近注册时间)。
/// 单个全局 HWND 会被后注册的旧窗覆盖；一旦那个进程退出，服务就以为
/// 「没有 inproc 窗口」，又画一份浮窗，和别的宿主窗口双显。
static INPROC_REGS: Mutex<Vec<(u32, isize, u64)>> = Mutex::new(Vec::new());
/// 宿主进程内 DLL 上报的 UI 协议版本：(候选窗 HWND, 版本号)。
/// 只有版本号 >= `INPROC_UI_MIN_VERSION` 的 DLL 才允许自己画候选窗（支持透明整句面板）；
/// 旧版 DLL 还驻留在长驻宿主进程里时，服务收回显示权改用自己的浮窗，避免旧样式残留。
static INPROC_UI_VERSIONS: Mutex<Vec<(isize, usize)>> = Mutex::new(Vec::new());
/// 仍加载着旧版 DLL 的宿主 PID：服务不把候选数据回传/推送给它，由服务浮窗负责绘制。
static STALE_INPROC_PIDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
const INPROC_UI_MIN_VERSION: usize = 3;
/// 宿主进程内 DLL 已上报过本次组合的真实锚点；钩子路径不得再用顶部居中覆盖它。
static INPROC_ANCHOR_VALID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 壳层宿主（开始菜单 / 搜索）等 DLL 真实锚点的起始时刻（mono_ms）。
///
/// 第一次按键时服务侧的 cand_pos 还是窗口兜底点（开始菜单实测 (558,8)），
/// 直接推给 DLL 会让候选栏先飘在屏幕顶部，等真实插入符到了再跳到搜索框。
/// 这里先等一小会儿 DLL 的 WM_APP_TSF_OVERLAY_ANCHOR；超时就照常推，
/// 保证「等不到锚点」也不会导致候选栏彻底不显示。
static WAIT_ANCHOR_SINCE: Mutex<Option<u64>> = Mutex::new(None);
/// 等真实锚点的最长时间（毫秒）。
const HOST_ANCHOR_WAIT_MS: u64 = 250;
/// 壳层宿主里 DLL 上报过的真实锚点缓存：`(exe, 面板矩形, 锚点 x, 锚点 y)`。
///
/// 开始菜单的搜索框是**空文档**，第一次输入时 DLL 的 `GetTextExt` 拿不到排版，
/// 谁都量不到真实插入符 —— 但那个搜索框的位置是固定的。只要曾经量到过一次
/// （用户按过 Ctrl / 退格，或者已经上屏过文字），下次开菜单就该直接用这个值，
/// 而不是退回「屏幕顶部居中」。
///
/// 缓存放服务里而不是 DLL 里，是为了跨 `SearchHost.exe` 进程重启也生效 ——
/// 服务是常驻的，宿主进程每次开菜单都可能被回收重建。
static SHELL_ANCHOR_CACHE: Mutex<Option<(String, [i32; 4], i32, i32)>> = Mutex::new(None);
/// 壳层面板里搜索框距面板上沿的大致高度（物理像素）。
///
/// 只在「既量不到、也没有缓存」的第一次兜底时用。旧的兜底是「屏幕顶部居中」，
/// 实测把候选栏甩到搜索框右上方老远；面板本身就是个输入框容器，
/// 贴着它的上沿往下一点远比屏幕正中合理。
const SHELL_SEARCHBOX_TOP_OFFSET: i32 = 58;
/// 上一次 WM_COPYDATA 推送时服务是否处于 composing。
/// 用于把「隐藏候选窗」的推送限制在 composing=true→false 的边沿上只发一次：
/// sync_ui_windows() 每帧都会调 push_overlay_to_inproc_ui()，若非 composing 时
/// 每帧都推 overlay=None，DLL 侧 `unwrap_or_default()` → visible=false → 每帧 hide，
/// 会把 IPC 路径（resp.overlay）刚显示的候选窗反复关掉，表现为打字时候选栏
/// 一闪就没/根本不显示，但空格仍能上屏。AppContainer 宿主上屏后仍需一次隐藏
/// 指令（它走不了 TCP IPC），所以不能直接不推，只在边沿推一次即可兼顾。
static LAST_PUSH_COMPOSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 最近一次真正发给进程内候选窗的 WM_COPYDATA 内容。
///
/// `sync_ui_windows()` 会被钩子、鼠标消息、REGISTER、ANCHOR 等多条路径触发；
/// 只要内容/锚点没变，就绝不重复 SendMessage 到宿主。开始菜单 SearchHost 的
/// 主线程会在 TSF 回调、候选窗 WndProc 和低级钩子之间反复重入，重复推送会把它
/// 拖成「输入后卡住、退格无效」。
static LAST_OVERLAY_PUSH: Mutex<Option<(isize, u32, String)>> = Mutex::new(None);

// ---------------------------------------------------------------------------
// 「单击 Shift 切换中英文」判定（由全局低级键盘/鼠标钩子统一裁决）
//
// 只有满足以下全部条件才算一次有效的单击 Shift：
//   1. 按下 Shift 时没有按住 Ctrl / Alt / Win 或任何鼠标键；
//   2. Shift 按住期间没有任何其他按键（含被系统热键吞掉的 Win+Shift+S、Ctrl+Shift、Alt+Shift 等）
//      以及鼠标点击 / 滚轮（Shift+点击选择文本、Shift+滚轮横向滚动）；
//   3. 从按下到松开不超过 SHIFT_TAP_MAX_MS（长按 Shift 后松开不算）。
// 低级钩子能看到所有物理输入（包括被系统热键截获、从未送达应用 TSF 的按键），因此比应用内判断可靠。
// ---------------------------------------------------------------------------
const SHIFT_TAP_MAX_MS: u64 = 500;
static SHIFT_DOWN_AT_MS: AtomicU64 = AtomicU64::new(0);
static SHIFT_TAP_CLEAN: AtomicBool = AtomicBool::new(false);
static SHIFT_TAP_VALID_AT_MS: AtomicU64 = AtomicU64::new(0);
static LAST_SHIFT_TOGGLED_AT_MS: AtomicU64 = AtomicU64::new(0);
/// 全局鼠标左/右键点击时间戳与本输入法自有窗口点击时间戳（点击宿主其他位置后自动清空滚动标点上文）
static LAST_GLOBAL_MOUSE_CLICK_MS: AtomicU64 = AtomicU64::new(0);
static LAST_OWN_UI_CLICK_MS: AtomicU64 = AtomicU64::new(0);
/// 最近一次由进程内 TSF DLL 在「可用文本上下文」（如游戏聊天框已打开）中上报 Shift 按下的时间与进程 PID
static TSF_SHIFT_ARMED_AT_MS: AtomicU64 = AtomicU64::new(0);
static TSF_SHIFT_ARMED_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LL_HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);
/// 状态栏是否因贴靠屏幕边缘而自动收缩为紧凑悬浮小方框
static STATUS_COLLAPSED: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------
// 右下角状态栏的显隐：只有当前前台应用正在使用本输入法时才显示
//
// TSF 在某个进程中激活 / 停用本输入法时，DLL 会上报 activate / deactivate（含进程 ID）。
// 用户用 Win+Space 或语言栏切到微软拼音、英文键盘等其他输入法时，该进程会收到 deactivate，
// 状态栏随即隐藏；切回本输入法时收到 activate，状态栏重新出现。
// ---------------------------------------------------------------------------
const STATUS_VIS_TIMER_ID: usize = 0x5EED;
static TIP_ACTIVE_BY_PID: Mutex<Option<std::collections::HashMap<u32, bool>>> = Mutex::new(None);
static TIP_LAST_ACTIVATE_MS_BY_PID: Mutex<Option<std::collections::HashMap<u32, u64>>> =
    Mutex::new(None);
static LAST_TIP_EVENT_ACTIVE: AtomicBool = AtomicBool::new(true);
static LAST_DEACTIVATED_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LAST_TRACKED_APP_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// 管理员权限目标进程（如 Taskmgr.exe）因 UIPI 阻止跨进程 SendInput 时，转交进程内 TSF DLL 轮询上屏的队列
static PENDING_ELEVATED_COMMITS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 检查指定 PID 的进程是否以管理员高完整性级别（Elevated / High Integrity）运行（带按 PID 内存缓存，避免高频重复打开进程令牌）
unsafe fn is_process_elevated(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    static ELEV_CACHE: Mutex<Option<std::collections::HashMap<u32, (bool, u64)>>> = Mutex::new(None);
    let now = mono_ms();
    if let Ok(g) = ELEV_CACHE.try_lock() {
        if let Some(m) = g.as_ref() {
            if let Some(&(elev, at)) = m.get(&pid) {
                if now.saturating_sub(at) < 10_000 {
                    return elev;
                }
            }
        }
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_ELEVATION: u32 = 20;
    let h_proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if h_proc == 0 {
        return false;
    }
    let mut h_tok: isize = 0;
    let mut elevated = false;
    if OpenProcessToken(h_proc, TOKEN_QUERY, &mut h_tok) != 0 && h_tok != 0 {
        let mut val: u32 = 0;
        let mut ret_len: u32 = 0;
        if GetTokenInformation(h_tok, TOKEN_ELEVATION, &mut val as *mut u32 as *mut u8, 4, &mut ret_len) != 0 {
            elevated = val != 0;
        }
        CloseHandle(h_tok);
    }
    CloseHandle(h_proc);
    if let Ok(mut g) = ELEV_CACHE.try_lock() {
        let m = g.get_or_insert_with(std::collections::HashMap::new);
        if m.len() > 256 {
            m.clear();
        }
        m.insert(pid, (elevated, now));
    }
    elevated
}

/// 检查指定 PID 的进程是否仍在运行
unsafe fn is_process_still_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if h == 0 {
        return false;
    }
    let mut exit_code: u32 = 0;
    let ok = GetExitCodeProcess(h, &mut exit_code) != 0 && exit_code == STILL_ACTIVE;
    CloseHandle(h);
    ok
}

/// 读取 `HKCU\Software\Microsoft\CTF\Assemblies\0x00000804\{34745C63-B2F0-4784-8B67-5E12C8701A31}` 的 `Default` 值，
/// 判断当前系统中文输入法默认激活项是否为本输入法 `{8E7A9C12-4F5B-4D8A-9E2C-1B3D5F7A9E01}`
unsafe fn is_our_tip_default_in_ctf_registry() -> Option<bool> {
    const HKEY_CURRENT_USER: isize = -2147483647isize; // 0x80000001
    const KEY_READ: u32 = 0x20019;
    let sub = to_wide(
        "Software\\Microsoft\\CTF\\Assemblies\\0x00000804\\{34745C63-B2F0-4784-8B67-5E12C8701A31}",
    );
    let mut hk: isize = 0;
    if RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_READ, &mut hk) != 0 || hk == 0 {
        return None;
    }
    let val_name = to_wide("Default");
    let mut buf = [0u16; 64];
    let mut cb: u32 = (buf.len() * 2) as u32;
    let mut reg_type: u32 = 0;
    let rc = RegQueryValueExW(
        hk,
        val_name.as_ptr(),
        std::ptr::null_mut(),
        &mut reg_type,
        buf.as_mut_ptr() as *mut u8,
        &mut cb,
    );
    RegCloseKey(hk);
    if rc != 0 || cb < 4 {
        return None;
    }
    let len = (cb as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..len])
        .trim_end_matches('\0')
        .trim()
        .to_ascii_uppercase();
    if s.is_empty() {
        return None;
    }
    Some(s == "{8E7A9C12-4F5B-4D8A-9E2C-1B3D5F7A9E01}")
}

/// 获取指定窗口的 Win32 类名（如 `"Progman"`, `"WorkerW"`, `"Shell_TrayWnd"`）
unsafe fn get_window_class_name(hwnd: isize) -> String {
    if hwnd == 0 {
        return String::new();
    }
    let mut buf = [0u16; 128];
    let len = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

/// 检测当前前台窗口是否为全屏游戏或全屏独占应用：
/// 在全屏游戏中按 `Shift`（冲刺/下蹲）时，若置顶桌面状态栏调用 `SetWindowPos(HWND_TOPMOST)`，
/// 会触发 Windows DWM 强制中断独占全屏并切回桌面。因此全屏应用下必须隐藏状态栏并放行 `Shift`。
///
/// 带短时缓存：这个判定在**每一次按键**上会被问 3~4 遍（键盘钩子、状态栏可见性、候选窗同步、
/// TSF IPC 处理），而里面的 `SHQueryUserNotificationState` 是一次 shell 调用（实测 0.5~3ms），
/// 加上 `GetWindowRect` / `GetMonitorInfo` / `GetWindowLong` 一圈，打字时就成了每键固定的卡顿来源。
///
/// 缓存窗口 120ms，并按前台窗口句柄失效：换窗口立刻重算；同一个窗口从窗口态切成独占全屏
/// 最多晚 120ms 被发现，用户感知不到（状态栏本来就慢半拍才该藏）。
unsafe fn is_foreground_fullscreen_app() -> bool {
    static FULLSCREEN_CACHE: Mutex<(isize, u64, bool)> = Mutex::new((0, 0, false));
    let fg = GetForegroundWindow();
    let now = mono_ms();
    if let Ok(g) = FULLSCREEN_CACHE.try_lock() {
        if g.0 == fg && g.1 != 0 && now.saturating_sub(g.1) < 120 {
            return g.2;
        }
    }
    let value = is_foreground_fullscreen_app_uncached();
    if let Ok(mut g) = FULLSCREEN_CACHE.try_lock() {
        *g = (fg, now, value);
    }
    value
}

unsafe fn is_foreground_fullscreen_app_uncached() -> bool {
    let mut quns: i32 = 0;
    if SHQueryUserNotificationState(&mut quns) == 0 {
        // QUNS_RUNNING_D3D_FULL_SCREEN = 3, QUNS_PRESENTATION_MODE = 4
        if quns == 3 || quns == 4 {
            return true;
        }
    }
    let fg = GetForegroundWindow();
    if fg == 0 || IsWindowVisible(fg) == 0 {
        return false;
    }
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(fg, &mut pid);
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    // 排除 Windows 桌面背景及系统壳层窗口（Progman / WorkerW 本身也铺满屏幕，绝不能误判为全屏游戏）
    let cls = get_window_class_name(fg);
    if matches!(
        cls.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "XamlExplorerHostIslandWindow"
            | "NotifyIconOverflowWindow"
            | "MultitaskingViewFrame"
            | "Windows.UI.Core.CoreWindow"
    ) {
        return false;
    }
    let exe = get_foreground_exe_name().to_ascii_lowercase();
    if matches!(
        exe.as_str(),
        "explorer.exe"
            | "searchhost.exe"
            | "startmenuexperiencehost.exe"
            | "shellexperiencehost.exe"
            | "textinputhost.exe"
            | "applicationframehost.exe"
            | "taskmgr.exe"
            | "lockapp.exe"
    ) {
        return false;
    }
    let mut fg_rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if GetWindowRect(fg, &mut fg_rc) == 0 {
        return false;
    }
    let hmon = MonitorFromWindow(fg, 2 /* MONITOR_DEFAULTTONEAREST */);
    if hmon == 0 {
        return false;
    }
    let mut mi = MONITORINFO {
        cb_size: std::mem::size_of::<MONITORINFO>() as u32,
        rc_monitor: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        rc_work: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        dw_flags: 0,
    };
    if GetMonitorInfoW(hmon, &mut mi) == 0 {
        return false;
    }
    let covers_full_monitor = fg_rc.left <= mi.rc_monitor.left
        && fg_rc.top <= mi.rc_monitor.top
        && fg_rc.right >= mi.rc_monitor.right
        && fg_rc.bottom >= mi.rc_monitor.bottom
        && (fg_rc.right - fg_rc.left) >= (mi.rc_monitor.right - mi.rc_monitor.left)
        && (fg_rc.bottom - fg_rc.top) >= (mi.rc_monitor.bottom - mi.rc_monitor.top);
    if !covers_full_monitor {
        return false;
    }
    // 普通最大化桌面窗口同时具有 WS_CAPTION (0x00C00000) 与 WS_MAXIMIZE (0x01000000)；
    // 无边框全屏 / 独占全屏游戏窗口无 WS_CAPTION 或无 WS_MAXIMIZE
    const GWL_STYLE: i32 = -16;
    const WS_CAPTION: u32 = 0x00C0_0000;
    const WS_MAXIMIZE: u32 = 0x0100_0000;
    let style = GetWindowLongW(fg, GWL_STYLE) as u32;
    (style & WS_CAPTION) == 0 || (style & WS_MAXIMIZE) == 0
}

fn note_tip_state(pid: u32, active: bool) {
    invalidate_tsf_active_cache();
    let now = mono_ms();
    if active {
        LAST_TIP_EVENT_ACTIVE.store(true, Ordering::Relaxed);
        LAST_DEACTIVATED_PID.store(0, Ordering::Relaxed);
        if pid == 0 {
            return;
        }
        LAST_TRACKED_APP_PID.store(pid, Ordering::Relaxed);
        if let Ok(mut g) = TIP_LAST_ACTIVATE_MS_BY_PID.lock() {
            let m = g.get_or_insert_with(std::collections::HashMap::new);
            if m.len() > 512 {
                m.clear();
            }
            m.insert(pid, now);
        }
        if let Ok(mut g) = TIP_ACTIVE_BY_PID.lock() {
            let map = g.get_or_insert_with(std::collections::HashMap::new);
            if map.len() > 512 {
                map.clear();
            }
            // 一旦确认本输入法处于激活状态，清理其他进程可能残留的 false 记录（避免切回 Edge 等窗口时误隐藏状态栏）
            map.retain(|_, &mut v| v);
            map.insert(pid, true);
        }
    } else {
        if pid != 0 {
            // 若该进程已经退出（关闭窗口而非切换输入法），仅移除其记录，不将全局输入法状态置为停用
            if !unsafe { is_process_still_alive(pid) } {
                if let Ok(mut g) = TIP_ACTIVE_BY_PID.lock() {
                    if let Some(map) = g.as_mut() {
                        map.remove(&pid);
                    }
                }
                return;
            }
            // 防抖：若非进程内 ACTIVE_TIP_COUNT 已真实归零，过滤旧版 DLL 在 Activate 探测瞬间释放临时 COM 对象产生的假 deactivate
            let confirmed_zero = unsafe { query_process_active_tip_count(pid) } == Some(0);
            if !confirmed_zero {
                let recent_act = TIP_LAST_ACTIVATE_MS_BY_PID
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().and_then(|m| m.get(&pid).copied()))
                    .unwrap_or(0);
                if recent_act != 0 && now.saturating_sub(recent_act) <= 250 {
                    return;
                }
            }
            if let Ok(mut g) = TIP_ACTIVE_BY_PID.lock() {
                let map = g.get_or_insert_with(std::collections::HashMap::new);
                if map.len() > 512 {
                    map.clear();
                }
                // Windows 会话级输入法切换：清理各进程之前缓存的 true，标记当前进程已停用本输入法
                map.retain(|_, &mut v| !v);
                map.insert(pid, false);
            }
        }
        LAST_TIP_EVENT_ACTIVE.store(false, Ordering::Relaxed);
        LAST_DEACTIVATED_PID.store(pid, Ordering::Relaxed);
    }
}

/// 判断当前前台应用是否正在使用本输入法（不因全屏游戏隐藏状态栏而误判为已切到其他输入法）
unsafe fn is_ime_active_for_foreground() -> bool {
    if !TSF_MODE_ACTIVE.load(Ordering::Relaxed) {
        return true; // 全局钩子模式下输入法对所有窗口生效
    }
    // 若最近一次触发 deactivate 的进程已经退出（说明是关闭软件而非切换输入法），自动恢复激活状态
    if !LAST_TIP_EVENT_ACTIVE.load(Ordering::Relaxed) {
        let deact_pid = LAST_DEACTIVATED_PID.load(Ordering::Relaxed);
        if deact_pid != 0 && !is_process_still_alive(deact_pid) {
            LAST_DEACTIVATED_PID.store(0, Ordering::Relaxed);
            LAST_TIP_EVENT_ACTIVE.store(true, Ordering::Relaxed);
            if let Ok(mut g) = TIP_ACTIVE_BY_PID.lock() {
                if let Some(map) = g.as_mut() {
                    map.remove(&deact_pid);
                }
            }
        }
    }
    let fg = GetForegroundWindow();
    if fg == 0 {
        return LAST_TIP_EVENT_ACTIVE.load(Ordering::Relaxed);
    }
    let mut pid: u32 = 0;
    let fg_tid = GetWindowThreadProcessId(fg, &mut pid);
    if pid == std::process::id() {
        return true; // 本输入法自己的设置窗口
    }
    // 若当前前台线程的键盘布局语言已切换为非中文（如 0x0409 英文键盘），立即隐藏状态栏
    if fg_tid != 0 {
        let hkl = GetKeyboardLayout(fg_tid);
        let lang_id = (hkl as usize) & 0xFFFF;
        if lang_id != 0 && lang_id != 0x0804 {
            return false;
        }
    }
    let fg_cls = get_window_class_name(fg);
    let fg_exe = get_foreground_exe_name().to_ascii_lowercase();
    // 当焦点位于 Windows 桌面、任务栏或输入法切换飞出面板时，该壳层线程自身通常无输入框焦点，
    // 优先读取最近交互的应用进程（如 SearchHost.exe / 浏览器 / 编辑器）内 TSF TIP 的实时激活计数与全局事件标记
    if matches!(
        fg_cls.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "XamlExplorerHostIslandWindow"
            | "NotifyIconOverflowWindow"
    ) || fg_exe == "textinputhost.exe"
    {
        let last_pid = LAST_TRACKED_APP_PID.load(Ordering::Relaxed);
        if last_pid != 0 && last_pid != pid {
            if !is_process_still_alive(last_pid) {
                LAST_TRACKED_APP_PID.store(0, Ordering::Relaxed);
            } else {
                let ipc_explicit_false = TIP_ACTIVE_BY_PID
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().and_then(|m| m.get(&last_pid).copied()))
                    == Some(false);
                if ipc_explicit_false {
                    LAST_TIP_EVENT_ACTIVE.store(false, Ordering::Relaxed);
                    return false;
                }
                if let Some(cnt) = query_process_active_tip_count(last_pid) {
                    let active = cnt > 0;
                    LAST_TIP_EVENT_ACTIVE.store(active, Ordering::Relaxed);
                    return active;
                }
            }
        }
        if let Some(cnt) = query_process_active_tip_count(pid) {
            if cnt > 0 {
                let ipc_explicit_false = TIP_ACTIVE_BY_PID
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().and_then(|m| m.get(&pid).copied()))
                    == Some(false);
                if !ipc_explicit_false {
                    LAST_TIP_EVENT_ACTIVE.store(true, Ordering::Relaxed);
                    return true;
                }
            }
        }
        return LAST_TIP_EVENT_ACTIVE.load(Ordering::Relaxed);
    }

    if pid != 0 {
        LAST_TRACKED_APP_PID.store(pid, Ordering::Relaxed);
    }

    // 直接通过 ReadProcessMemory 读取前台进程（含 SearchHost.exe 等 AppContainer 进程）内
    // ime_tsf_win.dll 的 ACTIVE_TIP_COUNT：
    // - Some(cnt <= 0)：本输入法在该进程中已停用（例如在 Windows 搜索框或桌面软件中切到了微软拼音），立即隐藏状态栏并放行按键；
    // - Some(cnt > 0)：本输入法在该进程中处于激活状态（除非同进程多线程通过 IPC 刚上报了显式 deactivate）。
    if let Some(cnt) = query_process_active_tip_count(pid) {
        if cnt <= 0 {
            LAST_TIP_EVENT_ACTIVE.store(false, Ordering::Relaxed);
            if let Ok(mut g) = TIP_ACTIVE_BY_PID.lock() {
                if let Some(map) = g.as_mut() {
                    map.remove(&pid);
                }
            }
            return false;
        }
        let ipc_explicit_false = TIP_ACTIVE_BY_PID
            .lock()
            .ok()
            .and_then(|g| g.as_ref().and_then(|m| m.get(&pid).copied()))
            == Some(false);
        if ipc_explicit_false && !is_shell_appcontainer_host(&fg_exe) {
            return false;
        }
        LAST_TIP_EVENT_ACTIVE.store(true, Ordering::Relaxed);
        return true;
    }

    if let Some(active) = TIP_ACTIVE_BY_PID
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.get(&pid).copied()))
    {
        return active;
    }
    // 前台进程中根本没有加载本输入法的 TSF 组件（例如切换到了其他输入法、32 位程序缺少 32 位组件、
    // 或被安全软件阻止注入），说明本输入法在该窗口中不可能处于激活状态，隐藏状态栏
    if !is_shell_appcontainer_host(&fg_exe) {
        if let Some(false) = process_has_our_tsf_dll(pid) {
            return false;
        }
    }
    if let Some(false) = is_our_tip_default_in_ctf_registry() {
        return false;
    }
    LAST_TIP_EVENT_ACTIVE.load(Ordering::Relaxed)
}

/// 计算当前是否应显示右下角悬浮状态栏（全屏游戏 / 独占全屏下始终隐藏，避免置顶弹窗干扰画面）
unsafe fn status_bar_should_show() -> bool {
    !is_foreground_fullscreen_app() && is_ime_active_for_foreground()
}

unsafe fn update_status_bar_visibility(hwnd_status: isize) {
    let ime_active = is_ime_active_for_foreground();
    let want_status = ime_active && !is_foreground_fullscreen_app();
    let visible = IsWindowVisible(hwnd_status) != 0;
    if want_status != visible {
        ShowWindow(hwnd_status, if want_status { SW_SHOWNOACTIVATE } else { SW_HIDE });
    }
    if !ime_active {
        // 已切换到其他输入法（如微软拼音 / 英文键盘）：清空可能残留的预编辑状态并收起候选窗；
        // 若只是处于全屏游戏（ime_active 仍为 true），则仅隐藏状态栏，绝不破坏游戏聊天框中的正在拼写状态！
        let mut hwnd_cand = 0isize;
        if let Ok(mut guard) = GLOBAL_STATE.try_lock() {
            if let Some(st) = guard.as_mut() {
                cancel_composition_state(st);
                reset_candidate_anchor(st);
                hwnd_cand = st.hwnd_cand;
            }
        }
        if hwnd_cand != 0 && IsWindowVisible(hwnd_cand) != 0 {
            ShowWindow(hwnd_cand, SW_HIDE);
        }
    }
}

fn is_tsf_shift_armed_for_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let at = TSF_SHIFT_ARMED_AT_MS.load(Ordering::Relaxed);
    let armed_pid = TSF_SHIFT_ARMED_PID.load(Ordering::Relaxed);
    at != 0 && armed_pid == pid && mono_ms().saturating_sub(at) <= SHIFT_TAP_MAX_MS + 150
}

fn mono_ms() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}

fn now_wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 由低级键盘钩子在每个物理按键事件上调用，更新 Shift 单击判定状态
unsafe fn track_shift_tap(vk: u32, is_down: bool) {
    let is_shift = matches!(vk, 0x10 | 0xA0 | 0xA1);
    if is_shift {
        if is_down {
            // 忽略按住不放时的自动重复按下事件
            if SHIFT_DOWN_AT_MS.load(Ordering::Relaxed) == 0 {
                let held = |k: i32| (GetAsyncKeyState(k) as u16 & 0x8000) != 0;
                let other_mod = held(0x11) || held(0x12) || held(0x5B) || held(0x5C);
                let mouse_btn = held(0x01) || held(0x02) || held(0x04);
                SHIFT_DOWN_AT_MS.store(mono_ms(), Ordering::Relaxed);
                SHIFT_TAP_CLEAN.store(!other_mod && !mouse_btn, Ordering::Relaxed);
                SHIFT_TAP_VALID_AT_MS.store(0, Ordering::Relaxed);
                // 每次物理 Shift 全新按下时清零旧的 TSF 武装标记；若本次按键确实落入已启用 IME 的上下文
                // （如游戏内聊天框），随后的 TSF OnTestKeyDown 会立即重新发送 WM_APP_TSF_SHIFT_ARMED
                TSF_SHIFT_ARMED_AT_MS.store(0, Ordering::Relaxed);
            }
        } else {
            let down_at = SHIFT_DOWN_AT_MS.swap(0, Ordering::Relaxed);
            let now = mono_ms();
            let valid = down_at != 0
                && SHIFT_TAP_CLEAN.swap(false, Ordering::Relaxed)
                && now.saturating_sub(down_at) <= SHIFT_TAP_MAX_MS;
            SHIFT_TAP_VALID_AT_MS.store(if valid { now } else { 0 }, Ordering::Relaxed);
        }
    } else if is_down {
        SHIFT_TAP_CLEAN.store(false, Ordering::Relaxed);
        TSF_SHIFT_ARMED_AT_MS.store(0, Ordering::Relaxed);
    }
}

/// 取走（消费）最近一次 Shift 松开的判定结果。若低级钩子未能安装，则退回到调用方自身的判断。
fn take_valid_shift_tap() -> bool {
    if !LL_HOOKS_INSTALLED.load(Ordering::Relaxed) {
        return true;
    }
    let at = SHIFT_TAP_VALID_AT_MS.swap(0, Ordering::Relaxed);
    at != 0 && mono_ms().saturating_sub(at) <= 800
}

/// 全局低级鼠标钩子：Shift 按住期间出现任何点击或滚轮，都说明是组合操作，取消本次 Shift 单击
unsafe extern "system" fn low_level_mouse_proc(n_code: i32, w_param: usize, l_param: isize) -> isize {
    if n_code >= 0 {
        let msg = w_param as u32;
        if matches!(msg, 0x0201 | 0x0204) {
            LAST_GLOBAL_MOUSE_CLICK_MS.store(mono_ms(), Ordering::Relaxed);
        }
        // 剪贴板 / 常用语面板：鼠标悬停时滚轮滚动列表；点击面板外任意位置收起面板
        let panel_hwnd = PANEL_HWND.load(Ordering::Relaxed);
        if panel_hwnd != 0 && IsWindowVisible(panel_hwnd) != 0 && l_param != 0 {
            let pt = cursor_pos_service_coords();
            let inside = PANEL_STATE
                .lock()
                .ok()
                .map(|st| {
                    let (px, py) = st.pos;
                    pt.x >= px && pt.x < px + PANEL_W && pt.y >= py && pt.y < py + PANEL_H
                })
                .unwrap_or(false);
            if inside {
                if msg == 0x020A /* WM_MOUSEWHEEL */ {
                    // 编辑态没有列表可滚，滚轮直接吃掉
                    if PANEL_STATE
                        .lock()
                        .ok()
                        .map(|st| st.editing.is_some())
                        .unwrap_or(false)
                    {
                        return 1;
                    }
                    let info = &*(l_param as *const MSLLHOOKSTRUCT);
                    let delta = ((info.mouse_data >> 16) as i16) as i32;
                    if delta != 0 {
                        let step = if delta > 0 { -2i32 } else { 2i32 };
                        let mut changed = false;
                        if let Ok(mut st) = PANEL_STATE.lock() {
                            let max_scroll = panel_max_scroll_rows(&st) as i32;
                            let next = (st.scroll_rows as i32 + step).clamp(0, max_scroll);
                            if next as usize != st.scroll_rows {
                                st.scroll_rows = next as usize;
                                st.hover = PanelHit::None;
                                changed = true;
                            }
                        }
                        if changed {
                            InvalidateRect(panel_hwnd, null(), 0);
                        }
                    }
                    return 1;
                }
            } else if matches!(msg, 0x0201 | 0x0204) {
                // 编辑常用语时点面板外不自动收起，避免误点丢失正在输入的内容；
                // 其余情况点在面板外收起（点在状态栏上交给状态栏自己切换，否则会先收起又被点开）
                let editing = PANEL_STATE
                    .lock()
                    .ok()
                    .map(|st| st.editing.is_some())
                    .unwrap_or(false);
                let over_status = GLOBAL_STATE
                    .try_lock()
                    .ok()
                    .and_then(|g| {
                        g.as_ref().map(|st| {
                            let (sw, sh) = current_status_size();
                            let h = st.hwnd_status;
                            h != 0
                                && IsWindowVisible(h) != 0
                                && pt.x >= st.status_pos.0
                                && pt.x < st.status_pos.0 + sw
                                && pt.y >= st.status_pos.1
                                && pt.y < st.status_pos.1 + sh
                        })
                    })
                    .unwrap_or(false);
                if !editing && !over_status {
                    PostMessageW(panel_hwnd, WM_APP_HIDE_PANEL, 0, 0);
                }
            }
        }
        if matches!(msg, 0x0201 | 0x0204 | 0x0207 | 0x020A | 0x020B | 0x020E)
            && SHIFT_DOWN_AT_MS.load(Ordering::Relaxed) != 0
        {
            SHIFT_TAP_CLEAN.store(false, Ordering::Relaxed);
        }
    }
    CallNextHookEx(0, n_code, w_param, l_param)
}

#[repr(C)]
struct ICONINFO {
    f_icon: i32,
    x_hotspot: u32,
    y_hotspot: u32,
    hbm_mask: isize,
    hbm_color: isize,
}

#[repr(C)]
struct BITMAPINFOHEADER {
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
#[derive(Copy, Clone)]
struct POINT {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// WM_COPYDATA 负载头，用于把候选数据从桌面服务推给宿主进程内 TSF DLL。
#[repr(C)]
struct COPYDATASTRUCT {
    dw_data: usize,
    cb_data: u32,
    lp_data: *mut std::ffi::c_void,
}

impl RECT {
    #[inline]
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }
}

#[repr(C)]
struct WNDCLASSEXW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: unsafe extern "system" fn(isize, u32, usize, isize) -> isize,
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

#[repr(C)]
struct MSG {
    hwnd: isize,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt: POINT,
}

#[repr(C)]
struct PAINTSTRUCT {
    hdc: isize,
    f_erase: i32,
    rc_paint: RECT,
    f_restore: i32,
    f_inc_update: i32,
    rgb_reserved: [u8; 32],
}

#[repr(C)]
struct KBDLLHOOKSTRUCT {
    vk_code: u32,
    scan_code: u32,
    flags: u32,
    time: u32,
    dw_extra_info: usize,
}

#[repr(C)]
struct INPUT {
    input_type: u32,
    _pad0: u32,
    w_vk: u16,
    w_scan: u16,
    dw_flags: u32,
    time: u32,
    _pad1: u32,
    dw_extra_info: usize,
    _pad_union: u64,
}
const _: () = assert!(std::mem::size_of::<INPUT>() == 40);

#[repr(C)]
struct GUITHREADINFO {
    cb_size: u32,
    flags: u32,
    hwnd_active: isize,
    hwnd_focus: isize,
    hwnd_capture: isize,
    hwnd_menu_owner: isize,
    hwnd_move_size: isize,
    hwnd_caret: isize,
    rc_caret: RECT,
}
const _: () = assert!(std::mem::size_of::<GUITHREADINFO>() == 72);

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lp_module_name: *const u16) -> isize;
    fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> isize;
    fn QueryFullProcessImageNameW(
        h_process: isize,
        dw_flags: u32,
        lp_exe_name: *mut u16,
        lpdw_size: *mut u32,
    ) -> i32;
    fn CloseHandle(h_object: isize) -> i32;
    fn CreateMutexW(
        lp_mutex_attributes: *const u8,
        b_initial_owner: i32,
        lp_name: *const u16,
    ) -> isize;
    fn GetLastError() -> u32;
}

#[repr(C)]
struct MONITORINFO {
    cb_size: u32,
    rc_monitor: RECT,
    rc_work: RECT,
    dw_flags: u32,
}
const _: () = assert!(std::mem::size_of::<MONITORINFO>() == 40);

/// `EnumDisplaySettingsW` 返回的物理显示模式；DPI 未感知进程用它可以拿到真实分辨率。
#[repr(C)]
struct DevModeW {
    dm_device_name: [u16; 32],
    dm_spec_version: u16,
    dm_driver_version: u16,
    dm_size: u16,
    dm_driver_extra: u16,
    dm_fields: u32,
    dm_display_union: [u8; 16],
    dm_color: i16,
    dm_duplex: i16,
    dm_y_resolution: i16,
    dm_tt_option: i16,
    dm_collate: i16,
    dm_form_name: [u16; 32],
    dm_log_pixels: u16,
    dm_bits_per_pel: u32,
    dm_pels_width: u32,
    dm_pels_height: u32,
    dm_display_flags: u32,
    dm_display_frequency: u32,
    dm_icm_method: u32,
    dm_icm_intent: u32,
    dm_media_type: u32,
    dm_dither_type: u32,
    dm_reserved1: u32,
    dm_reserved2: u32,
    dm_panning_width: u32,
    dm_panning_height: u32,
}
const _: () = assert!(std::mem::size_of::<DevModeW>() == 220);

#[link(name = "shell32")]
extern "system" {
    fn SHQueryUserNotificationState(pquns: *mut i32) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn GetClassNameW(h_wnd: isize, lp_class_name: *mut u16, n_max_count: i32) -> i32;
    fn EnumDisplaySettingsW(
        device_name: *const u16,
        mode_num: u32,
        dev_mode: *mut DevModeW,
    ) -> i32;
    fn MonitorFromWindow(hwnd: isize, dw_flags: u32) -> isize;
    fn MonitorFromPoint(pt: POINT, dw_flags: u32) -> isize;
    fn GetMonitorInfoW(h_monitor: isize, lpmi: *mut MONITORINFO) -> i32;
    fn RegisterClassExW(lpwcx: *const WNDCLASSEXW) -> u16;
    fn CreateWindowExW(
        dw_ex_style: u32,
        lp_class_name: *const u16,
        lp_window_name: *const u16,
        dw_style: u32,
        x: i32,
        y: i32,
        n_width: i32,
        n_height: i32,
        h_wnd_parent: isize,
        h_menu: isize,
        h_instance: isize,
        lp_param: *const u8,
    ) -> isize;
    fn ShowWindow(h_wnd: isize, n_cmd_show: i32) -> i32;
    fn GetParent(h_wnd: isize) -> isize;
    fn IsChild(h_wnd_parent: isize, h_wnd: isize) -> i32;
    fn UpdateWindow(h_wnd: isize) -> i32;
    fn DestroyWindow(h_wnd: isize) -> i32;
    fn GetDlgItem(h_dlg: isize, n_id_control: i32) -> isize;
    fn MessageBoxW(h_wnd: isize, lp_text: *const u16, lp_caption: *const u16, u_type: u32) -> i32;
    /// 系统提示音：单 Delete 没删到个人记忆时响一下，让用户知道按键没被吃掉却没生效
    fn MessageBeep(u_type: u32) -> i32;
    fn SetWindowPos(
        h_wnd: isize,
        h_wnd_insert_after: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        u_flags: u32,
    ) -> i32;
    fn LoadCursorW(h_instance: isize, lp_cursor_name: *const u16) -> isize;
    fn LoadImageW(
        h_inst: isize,
        name: *const u16,
        image_type: u32,
        cx: i32,
        cy: i32,
        fu_load: u32,
    ) -> isize;
    fn SetCursor(h_cursor: isize) -> isize;
    fn GetMessageW(
        lp_msg: *mut MSG,
        h_wnd: isize,
        w_msg_filter_min: u32,
        w_msg_filter_max: u32,
    ) -> i32;
    fn TranslateMessage(lp_msg: *const MSG) -> i32;
    fn DispatchMessageW(lp_msg: *const MSG) -> isize;
    fn DefWindowProcW(h_wnd: isize, msg: u32, w_param: usize, l_param: isize) -> isize;
    fn PostQuitMessage(n_exit_code: i32);
    fn BeginPaint(h_wnd: isize, lp_paint: *mut PAINTSTRUCT) -> isize;
    fn EndPaint(h_wnd: isize, lp_paint: *const PAINTSTRUCT) -> i32;
    fn InvalidateRect(h_wnd: isize, lp_rect: *const RECT, b_erase: i32) -> i32;
    fn FillRect(h_dc: isize, lprc: *const RECT, hbr: isize) -> i32;
    fn GetAsyncKeyState(v_key: i32) -> i16;
    fn GetKeyState(n_virt_key: i32) -> i16;
    fn SetWindowsHookExW(
        id_hook: i32,
        lpfn: unsafe extern "system" fn(i32, usize, isize) -> isize,
        hmod: isize,
        dw_thread_id: u32,
    ) -> isize;
    fn UnhookWindowsHookEx(hhk: isize) -> i32;
    fn CallNextHookEx(hhk: isize, n_code: i32, w_param: usize, l_param: isize) -> isize;
    fn SendInput(c_inputs: u32, p_inputs: *const INPUT, cb_size: i32) -> u32;
    fn GetForegroundWindow() -> isize;
    fn GetWindowThreadProcessId(h_wnd: isize, lpdw_process_id: *mut u32) -> u32;
    fn GetGUIThreadInfo(id_thread: u32, pgui: *mut GUITHREADINFO) -> i32;
    fn GetWindowLongW(hwnd: isize, n_index: i32) -> i32;
    fn GetWindowRect(h_wnd: isize, lp_rect: *mut RECT) -> i32;
    fn IsWindowVisible(h_wnd: isize) -> i32;
    fn IsWindowEnabled(h_wnd: isize) -> i32;
    fn EnableWindow(h_wnd: isize, enable: i32) -> i32;
    fn SetTimer(h_wnd: isize, id_event: usize, elapse_ms: u32, timer_func: *const u8) -> usize;
    fn ClientToScreen(h_wnd: isize, lp_point: *mut POINT) -> i32;
    fn GetCursorPos(lp_point: *mut POINT) -> i32;
    fn GetSystemMetrics(n_index: i32) -> i32;
    fn OpenDesktopW(
        lpsz_desktop: *const u16,
        dw_flags: u32,
        f_inherit: i32,
        dw_desired_access: u32,
    ) -> isize;
    fn SetThreadDesktop(h_desktop: isize) -> i32;
    fn PostMessageW(h_wnd: isize, msg: u32, w_param: usize, l_param: isize) -> i32;
    fn SendMessageW(h_wnd: isize, msg: u32, w_param: usize, l_param: isize) -> isize;
    fn SendMessageTimeoutW(
        h_wnd: isize,
        msg: u32,
        w_param: usize,
        l_param: isize,
        fu_flags: u32,
        u_timeout: u32,
        lpdw_result: *mut usize,
    ) -> isize;
    fn IsWindow(h_wnd: isize) -> i32;
    fn SetWindowTextW(h_wnd: isize, lp_string: *const u16) -> i32;
    fn GetWindowTextW(h_wnd: isize, lp_string: *mut u16, n_max_count: i32) -> i32;
    fn GetWindowTextLengthW(h_wnd: isize) -> i32;
    fn SetForegroundWindow(h_wnd: isize) -> i32;
    fn BringWindowToTop(h_wnd: isize) -> i32;
    fn CreateIconIndirect(piconinfo: *const ICONINFO) -> isize;
    fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> isize;
    fn SystemParametersInfoW(
        ui_action: u32,
        ui_param: u32,
        pv_param: *mut RECT,
        f_win_ini: u32,
    ) -> i32;
    fn SetCapture(h_wnd: isize) -> isize;
    fn ReleaseCapture() -> i32;
    fn KillTimer(h_wnd: isize, id_event: usize) -> i32;
    fn GetKeyboardLayout(id_thread: u32) -> isize;
    fn ChangeWindowMessageFilterEx(
        hwnd: isize,
        message: u32,
        action: u32,
        p_change_filter_struct: *mut u8,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> isize;
    fn GetProcAddress(h_module: isize, lp_proc_name: *const u8) -> *const usize;
    fn GetExitCodeProcess(h_process: isize, lp_exit_code: *mut u32) -> i32;
    fn ReadProcessMemory(
        h_process: isize,
        lp_base_address: *const u8,
        lp_buffer: *mut u8,
        n_size: usize,
        lp_number_of_bytes_read: *mut usize,
    ) -> i32;
    fn GlobalLock(h_mem: isize) -> *mut std::ffi::c_void;
    fn GlobalUnlock(h_mem: isize) -> i32;
    fn GetLogicalProcessorInformationEx(
        relationship_type: u32,
        buffer: *mut std::ffi::c_void,
        returned_length: *mut u32,
    ) -> i32;
}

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
    fn OpenProcessToken(process_handle: isize, desired_access: u32, token_handle: *mut isize) -> i32;
    fn GetTokenInformation(
        token_handle: isize,
        token_information_class: u32,
        token_information: *mut u8,
        token_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateSolidBrush(color: u32) -> isize;
    fn DeleteObject(ho: isize) -> i32;
    fn SetBkMode(hdc: isize, mode: i32) -> i32;
    fn SetTextColor(hdc: isize, color: u32) -> u32;
    #[allow(dead_code)]
    fn TextOutW(hdc: isize, x: i32, y: i32, lp_string: *const u16, c: i32) -> i32;
    fn CreateFontW(
        c_height: i32,
        c_width: i32,
        c_escapement: i32,
        c_orientation: i32,
        c_weight: i32,
        b_italic: u32,
        b_underline: u32,
        b_strike_out: u32,
        i_char_set: u32,
        i_out_precision: u32,
        i_clip_precision: u32,
        i_quality: u32,
        i_pitch_and_family: u32,
        psz_face_name: *const u16,
    ) -> isize;
    fn SelectObject(hdc: isize, h: isize) -> isize;
    fn CreateCompatibleDC(hdc: isize) -> isize;
    fn CreateCompatibleBitmap(hdc: isize, cx: i32, cy: i32) -> isize;
    fn DeleteDC(hdc: isize) -> i32;
    fn BitBlt(
        hdc: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        hdc_src: isize,
        x1: i32,
        y1: i32,
        rop: u32,
    ) -> i32;
    fn CreateDIBSection(
        hdc: isize,
        pbmi: *const BITMAPINFOHEADER,
        usage: u32,
        ppv_bits: *mut *mut u32,
        h_section: isize,
        offset: u32,
    ) -> isize;
    fn CreateBitmap(
        n_width: i32,
        n_height: i32,
        n_planes: u32,
        n_bit_count: u32,
        lp_bits: *const u8,
    ) -> isize;
    fn GdiFlush() -> i32;
    fn GetStockObject(i: i32) -> isize;
}

const WH_KEYBOARD_LL: i32 = 13;
const LLKHF_INJECTED: u32 = 0x00000010;
const WM_CREATE: u32 = 0x0001;
const WM_SETTINGCHANGE: u32 = 0x001A;
const WM_THEMECHANGED: u32 = 0x031A;
const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_PAINT: u32 = 0x000F;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_MOUSEACTIVATE: u32 = 0x0021;
const MA_NOACTIVATE: isize = 3;
const WM_SETFONT: u32 = 0x0030;
const WM_SETICON: u32 = 0x0080;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_COMMAND: u32 = 0x0111;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_APP_AI_READY: u32 = 0x8000 + 42;
const WM_APP_TSF_SYNC: u32 = 0x8000 + 43;
const WM_COPYDATA: u32 = 0x004A;
const WM_APP_OPEN_SETTINGS: u32 = 0x8000 + 45;

const WS_POPUP: u32 = 0x80000000;
const WS_CHILD: u32 = 0x40000000;
#[allow(dead_code)]
const WS_VISIBLE: u32 = 0x10000000;
const WS_CAPTION: u32 = 0x00C00000;
const WS_SYSMENU: u32 = 0x00080000;
const WS_TABSTOP: u32 = 0x00010000;
const WS_EX_TOPMOST: u32 = 0x00000008;
const WS_EX_TOOLWINDOW: u32 = 0x00000080;
const WS_EX_NOACTIVATE: u32 = 0x08000000;
const WS_EX_APPWINDOW: u32 = 0x00040000;

const ES_AUTOHSCROLL: u32 = 0x0080;
const ES_PASSWORD: u32 = 0x0020;

const SW_HIDE: i32 = 0;
const SW_SHOW: i32 = 5;
const SW_SHOWNOACTIVATE: i32 = 4;
const HWND_TOPMOST: isize = -1;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
const SM_CXSCREEN: i32 = 0;
const SM_CYSCREEN: i32 = 1;
const SM_XVIRTUALSCREEN: i32 = 76;
const SM_YVIRTUALSCREEN: i32 = 77;
const SM_CXVIRTUALSCREEN: i32 = 78;
const SM_CYVIRTUALSCREEN: i32 = 79;
const MONITOR_DEFAULTTONULL: u32 = 0;
const ENUM_CURRENT_SETTINGS: u32 = 0xFFFF_FFFF;
const TRANSPARENT: i32 = 1;
const SRCCOPY: u32 = 0x00CC0020;

/// 候选框标准高度（拼音行 + 整句行 + 横排候选行）；宽度随内容自适应，见 [`CAND_CUR_W`]
const CAND_H: i32 = 104;
/// 候选框的最小 / 默认宽度（实际宽度由 [`compute_cand_layout`] 根据内容计算）
const CAND_W: i32 = 420;
const STATUS_W_TSF: i32 = 196;
const STATUS_W_HOOK: i32 = 228;
const STATUS_H: i32 = 34;
const STATUS_ORB_SIZE: i32 = 34;
/// 状态栏贴边后延时自动收缩的定时器
const STATUS_AUTOHIDE_TIMER_ID: usize = 0x5EEF;
const STATUS_AUTOHIDE_DELAY_MS: u32 = 2500;

static CAND_CUR_W: AtomicI32 = AtomicI32::new(CAND_W);
/// 候选浮窗当前是否以「整句面板」透明分层窗呈现（逐像素 alpha，无白色整窗底）。
static CAND_LAYERED: AtomicBool = AtomicBool::new(false);
static CAND_CUR_H: AtomicI32 = AtomicI32::new(CAND_H);
/// 收缩为小方块时停靠的边：0 = 无，1 = 左，2 = 右，3 = 上
static STATUS_DOCK_SIDE: AtomicI32 = AtomicI32::new(0);
static STATUS_DRAG_START_X: AtomicI32 = AtomicI32::new(0);
static STATUS_DRAG_START_Y: AtomicI32 = AtomicI32::new(0);
/// DWM 原生圆角是否生效（Win11）；未生效时（Win10）由程序自绘 1px 边框
static DWM_ROUND_OK: AtomicBool = AtomicBool::new(false);

#[inline]
fn cand_cur_size() -> (i32, i32) {
    (
        CAND_CUR_W.load(Ordering::Relaxed),
        CAND_CUR_H.load(Ordering::Relaxed),
    )
}

#[inline]
fn current_status_width() -> i32 {
    if TSF_MODE_ACTIVE.load(Ordering::Relaxed) {
        STATUS_W_TSF
    } else {
        STATUS_W_HOOK
    }
}

#[inline]
fn current_status_size() -> (i32, i32) {
    if STATUS_COLLAPSED.load(Ordering::Relaxed) {
        (STATUS_ORB_SIZE, STATUS_ORB_SIZE)
    } else {
        (current_status_width(), STATUS_H)
    }
}

// ---------------------------------------------------------------------------
// 系统浅色 / 暗色主题与配色表
//
// 程序设置窗、右下角悬浮状态栏、剪贴板/常用语面板、用户词与整句样式编辑器
// 统一从 `pal()` 取色，跟随 Windows「选择应用模式」（AppsUseLightTheme）。
// 候选栏自身的用户自定义主题（ime_theme.json）不受影响。
// ---------------------------------------------------------------------------
#[derive(Clone, Copy)]
struct ThemePalette {
    // 悬浮状态栏 / 剪贴板面板 / 候选窗纯色描边
    ui_bg: u32,
    ui_text: u32,
    ui_text2: u32,
    ui_muted: u32,
    ui_accent: u32,
    ui_hover: u32,
    ui_border: u32,
    // 设置窗口 / 子对话框（Fluent 风格）
    c_bg: u32,
    c_sidebar: u32,
    c_card: u32,
    c_border: u32,
    c_input_border: u32,
    c_text: u32,
    c_text2: u32,
    c_muted: u32,
    c_disabled: u32,
    c_disabled_bg: u32,
    c_accent: u32,
    c_accent_dark: u32,
    c_accent_soft: u32,
    c_toggle_off: u32,
    c_green: u32,
    c_green_soft: u32,
    c_hover: u32,
    c_pressed: u32,
    // 零散强调色：危险操作、状态绿点、滚动条、按钮前景
    c_danger: u32,
    c_danger_soft: u32,
    c_green_dot: u32,
    c_scroll_track: u32,
    c_scroll_thumb: u32,
    c_on_accent: u32,
}

const LIGHT_PALETTE: ThemePalette = ThemePalette {
    ui_bg: rgb(255, 255, 255),
    ui_text: rgb(26, 26, 26),
    ui_text2: rgb(96, 96, 96),
    ui_muted: rgb(150, 150, 150),
    ui_accent: rgb(0, 103, 192),
    ui_hover: rgb(243, 243, 243),
    ui_border: rgb(214, 214, 214),

    c_bg: rgb(245, 246, 248),
    c_sidebar: rgb(237, 239, 243),
    c_card: rgb(255, 255, 255),
    c_border: rgb(227, 230, 235),
    c_input_border: rgb(206, 211, 218),
    c_text: rgb(28, 32, 38),
    c_text2: rgb(92, 100, 112),
    c_muted: rgb(138, 145, 156),
    c_disabled: rgb(178, 184, 193),
    c_disabled_bg: rgb(246, 247, 249),
    c_accent: rgb(37, 99, 235),
    c_accent_dark: rgb(29, 78, 216),
    c_accent_soft: rgb(234, 241, 254),
    c_toggle_off: rgb(198, 203, 211),
    c_green: rgb(22, 150, 75),
    c_green_soft: rgb(224, 246, 233),
    c_hover: rgb(226, 229, 235),
    c_pressed: rgb(240, 242, 245),

    c_danger: rgb(196, 43, 28),
    c_danger_soft: rgb(253, 231, 233),
    c_green_dot: rgb(16, 163, 74),
    c_scroll_track: rgb(235, 238, 242),
    c_scroll_thumb: rgb(190, 196, 206),
    c_on_accent: rgb(255, 255, 255),
};

const DARK_PALETTE: ThemePalette = ThemePalette {
    ui_bg: rgb(32, 32, 32),
    ui_text: rgb(240, 240, 240),
    ui_text2: rgb(176, 176, 176),
    ui_muted: rgb(132, 132, 132),
    ui_accent: rgb(96, 175, 255),
    ui_hover: rgb(52, 52, 52),
    ui_border: rgb(66, 66, 66),

    c_bg: rgb(32, 32, 32),
    c_sidebar: rgb(39, 39, 39),
    c_card: rgb(45, 45, 45),
    c_border: rgb(62, 62, 62),
    c_input_border: rgb(82, 82, 82),
    c_text: rgb(240, 240, 240),
    c_text2: rgb(180, 180, 180),
    c_muted: rgb(140, 140, 140),
    c_disabled: rgb(108, 108, 108),
    c_disabled_bg: rgb(42, 42, 42),
    c_accent: rgb(76, 145, 240),
    c_accent_dark: rgb(45, 108, 206),
    c_accent_soft: rgb(30, 50, 82),
    c_toggle_off: rgb(95, 95, 95),
    c_green: rgb(74, 200, 120),
    c_green_soft: rgb(28, 66, 45),
    c_hover: rgb(62, 62, 62),
    c_pressed: rgb(54, 54, 54),

    c_danger: rgb(255, 120, 110),
    c_danger_soft: rgb(84, 38, 38),
    c_green_dot: rgb(74, 200, 120),
    c_scroll_track: rgb(52, 52, 52),
    c_scroll_thumb: rgb(96, 96, 96),
    c_on_accent: rgb(255, 255, 255),
};

/// -1 = 未初始化，0 = 浅色，1 = 暗色
static SYS_DARK_MODE: std::sync::atomic::AtomicI8 = std::sync::atomic::AtomicI8::new(-1);

unsafe fn read_apps_use_light_theme() -> Option<bool> {
    const HKEY_CURRENT_USER: isize = -2147483647isize; // 0x80000001
    const KEY_READ: u32 = 0x20019;
    const REG_DWORD: u32 = 4;
    let sub = to_wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let mut hk: isize = 0;
    if RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_READ, &mut hk) != 0 || hk == 0 {
        return None;
    }
    let name = to_wide("AppsUseLightTheme");
    let mut data: u32 = 0;
    let mut cb = std::mem::size_of::<u32>() as u32;
    let mut ty: u32 = 0;
    let rc = RegQueryValueExW(
        hk,
        name.as_ptr(),
        std::ptr::null_mut(),
        &mut ty,
        &mut data as *mut u32 as *mut u8,
        &mut cb,
    );
    RegCloseKey(hk);
    if rc != 0 || ty != REG_DWORD {
        return None;
    }
    Some(data != 0)
}

fn system_dark_mode() -> bool {
    use std::sync::atomic::Ordering;
    let cached = SYS_DARK_MODE.load(Ordering::Relaxed);
    if cached >= 0 {
        return cached == 1;
    }
    let dark = unsafe { read_apps_use_light_theme() }
        .map(|light| !light)
        .unwrap_or(false);
    SYS_DARK_MODE.store(if dark { 1 } else { 0 }, Ordering::Relaxed);
    dark
}

fn pal() -> &'static ThemePalette {
    if system_dark_mode() {
        &DARK_PALETTE
    } else {
        &LIGHT_PALETTE
    }
}

/// 给顶层窗口设置 Win11 原生标题栏深/浅色（DWMWA_USE_IMMERSIVE_DARK_MODE = 20）
unsafe fn apply_dwm_dark_mode(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let dll = to_wide("dwmapi.dll");
    let h_mod = LoadLibraryW(dll.as_ptr());
    if h_mod == 0 {
        return;
    }
    let p = GetProcAddress(h_mod, b"DwmSetWindowAttribute\0".as_ptr());
    if !p.is_null() {
        type DwmSetAttrFn = unsafe extern "system" fn(isize, u32, *const u32, u32) -> i32;
        let func: DwmSetAttrFn = std::mem::transmute(p);
        let dark: u32 = system_dark_mode() as u32;
        let _ = func(
            hwnd,
            20, /* DWMWA_USE_IMMERSIVE_DARK_MODE */
            &dark,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// 系统主题切换时刷新缓存、画刷、标题栏并重绘本输入法所有窗口；返回是否真的变化。
unsafe fn refresh_system_theme() -> bool {
    use std::sync::atomic::Ordering;
    let new_dark = read_apps_use_light_theme()
        .map(|light| !light)
        .unwrap_or(false);
    let new_val: i8 = if new_dark { 1 } else { 0 };
    if SYS_DARK_MODE.swap(new_val, Ordering::Relaxed) == new_val {
        return false;
    }
    // 设置窗 / 子控件复用的编辑框底色画刷
    let old_br = if let Ok(mut g) = SETTINGS_RES.lock() {
        let old = g.br_white;
        g.br_white = CreateSolidBrush(pal().c_card);
        old
    } else {
        0
    };
    if old_br != 0 {
        DeleteObject(old_br);
    }
    let (mut hwnd_cand, mut hwnd_status, mut hwnd_settings) = (0, 0, 0);
    if let Ok(g) = GLOBAL_STATE.lock() {
        if let Some(st) = g.as_ref() {
            hwnd_cand = st.hwnd_cand;
            hwnd_status = st.hwnd_status;
            hwnd_settings = st.hwnd_settings;
        }
    }
    apply_dwm_dark_mode(hwnd_settings);
    // 同步更新候选窗 / 状态栏 / 剪贴板面板的 DWM 细描边颜色
    for h in [hwnd_cand, hwnd_status, PANEL_HWND.load(Ordering::Relaxed)] {
        if h != 0 {
            enable_win11_round_corners(h);
        }
    }
    for h in [
        hwnd_cand,
        hwnd_status,
        hwnd_settings,
        SETTINGS_CONTENT_HWND.load(Ordering::Relaxed),
        PANEL_HWND.load(Ordering::Relaxed),
        NOVA_EDITOR_HWND.load(Ordering::Relaxed),
        USER_WORDS_HWND.load(Ordering::Relaxed),
    ] {
        if h != 0 && IsWindow(h) != 0 {
            InvalidateRect(h, null(), 1);
        }
    }
    true
}

#[inline]
#[allow(non_snake_case)]
fn UI_BG() -> u32 { pal().ui_bg }
#[inline]
#[allow(non_snake_case)]
fn UI_TEXT() -> u32 { pal().ui_text }
#[inline]
#[allow(non_snake_case)]
fn UI_TEXT2() -> u32 { pal().ui_text2 }
#[inline]
#[allow(non_snake_case)]
fn UI_MUTED() -> u32 { pal().ui_muted }
#[inline]
#[allow(non_snake_case)]
fn UI_ACCENT() -> u32 { pal().ui_accent }
#[inline]
#[allow(non_snake_case)]
fn UI_HOVER() -> u32 { pal().ui_hover }
#[inline]
#[allow(non_snake_case)]
fn UI_BORDER() -> u32 { pal().ui_border }
#[inline]
#[allow(non_snake_case)]
fn C_BG() -> u32 { pal().c_bg }
#[inline]
#[allow(non_snake_case)]
fn C_SIDEBAR() -> u32 { pal().c_sidebar }
#[inline]
#[allow(non_snake_case)]
fn C_CARD() -> u32 { pal().c_card }
#[inline]
#[allow(non_snake_case)]
fn C_BORDER() -> u32 { pal().c_border }
#[inline]
#[allow(non_snake_case)]
fn C_INPUT_BORDER() -> u32 { pal().c_input_border }
#[inline]
#[allow(non_snake_case)]
fn C_TEXT() -> u32 { pal().c_text }
#[inline]
#[allow(non_snake_case)]
fn C_TEXT2() -> u32 { pal().c_text2 }
#[inline]
#[allow(non_snake_case)]
fn C_MUTED() -> u32 { pal().c_muted }
#[inline]
#[allow(non_snake_case)]
fn C_DISABLED() -> u32 { pal().c_disabled }
#[inline]
#[allow(non_snake_case)]
fn C_DISABLED_BG() -> u32 { pal().c_disabled_bg }
#[inline]
#[allow(non_snake_case)]
fn C_ACCENT() -> u32 { pal().c_accent }
#[inline]
#[allow(non_snake_case)]
fn C_ACCENT_DARK() -> u32 { pal().c_accent_dark }
#[inline]
#[allow(non_snake_case)]
fn C_ACCENT_SOFT() -> u32 { pal().c_accent_soft }
#[inline]
#[allow(non_snake_case)]
fn C_TOGGLE_OFF() -> u32 { pal().c_toggle_off }
#[inline]
#[allow(non_snake_case)]
fn C_GREEN() -> u32 { pal().c_green }
#[inline]
#[allow(non_snake_case)]
fn C_GREEN_SOFT() -> u32 { pal().c_green_soft }
#[inline]
#[allow(non_snake_case)]
fn C_HOVER() -> u32 { pal().c_hover }
#[inline]
#[allow(non_snake_case)]
fn C_PRESSED() -> u32 { pal().c_pressed }
#[inline]
#[allow(non_snake_case)]
fn C_DANGER() -> u32 { pal().c_danger }
#[inline]
#[allow(non_snake_case)]
fn C_DANGER_SOFT() -> u32 { pal().c_danger_soft }
#[inline]
#[allow(non_snake_case)]
fn C_GREEN_DOT() -> u32 { pal().c_green_dot }
#[inline]
#[allow(non_snake_case)]
fn C_SCROLL_TRACK() -> u32 { pal().c_scroll_track }
#[inline]
#[allow(non_snake_case)]
fn C_SCROLL_THUMB() -> u32 { pal().c_scroll_thumb }
#[inline]
#[allow(non_snake_case)]
fn C_ON_ACCENT() -> u32 { pal().c_on_accent }

#[derive(Clone, Copy)]
struct UiFonts {
    pinyin: isize,
    small: isize,
    small_b: isize,
    num: isize,
    cand: isize,
    icon: isize,
    arrow: isize,
    status: isize,
    status_b: isize,
    nova_body: isize,
    nova_letter: isize,
    nova_label: isize,
    nova_share: isize,
}

/// 候选栏外观（来自配置文件，绘制与布局都读它）
static CAND_APP: Mutex<Option<CandidateAppearance>> = Mutex::new(None);
/// 候选词/拼音字体随外观设置重建；只有字体族或两个字号变了才重建
static UI_FONTS_DYN: Mutex<Option<(FontKey, UiFonts)>> = Mutex::new(None);
/// 候选窗所在显示器的 DPI（96 = 100%）。候选窗按 PER_MONITOR_AWARE_V2 创建、按物理像素
/// 渲染：整句面板走 `UpdateLayeredWindow` 提交位图，若窗口仍是 DPI 未感知的，系统会把
/// 1x 位图整体拉伸（200% 下是最近邻 2 倍放大），文字发虚并带锯齿。
static CAND_DPI: AtomicUsize = AtomicUsize::new(96);
/// 候选窗专用字体（按候选窗 DPI 建物理像素字号）；与状态栏/设置窗的逻辑字体分开缓存
static CAND_FONTS_DYN: Mutex<Option<(FontKey, i32, CandFonts)>> = Mutex::new(None);

/// 候选窗的 DPI 百分比（96 DPI = 100）。
fn cand_scale() -> i32 {
    let dpi = CAND_DPI.load(Ordering::Relaxed) as i32;
    if dpi >= 48 {
        (dpi * 100 / 96).max(100)
    } else {
        100
    }
}

/// 物理像素尺寸 → 服务内部逻辑坐标尺寸（用于工作区避让、上下方向判定等逻辑坐标运算）。
fn cand_phys_size_to_logical(w: i32, h: i32) -> (i32, i32) {
    let s = cand_scale();
    if s <= 100 {
        return (w, h);
    }
    (
        ((w as i64 * 100 + s as i64 - 1) / s as i64) as i32,
        ((h as i64 * 100 + s as i64 - 1) / s as i64) as i32,
    )
}

/// 服务内部逻辑坐标 → 候选窗物理像素坐标（仅用于窗口定位）。
fn cand_logical_to_physical(x: i32, y: i32) -> (i32, i32) {
    let s = cand_scale();
    if s <= 100 {
        return (x, y);
    }
    (
        (x as f64 * s as f64 / 100.0).round() as i32,
        (y as f64 * s as f64 / 100.0).round() as i32,
    )
}

/// 当前候选窗物理尺寸换算回逻辑坐标尺寸。
fn cand_logical_size() -> (i32, i32) {
    let (w, h) = cand_cur_size();
    cand_phys_size_to_logical(w, h)
}

/// 候选窗物理像素字体：字号随 `cand_scale()` 放大，与布局/绘制同一比例。
fn cand_fonts() -> CandFonts {
    let app = cand_app();
    let key = font_key(&app);
    let scale = cand_scale();
    if let Ok(guard) = CAND_FONTS_DYN.lock() {
        if let Some((cached, cached_scale, fonts)) = guard.as_ref() {
            if *cached == key && *cached_scale == scale {
                return *fonts;
            }
        }
    }
    let appearance = overlay_appearance_from(&app, false, CandidateMode::Sentence);
    let fonts = unsafe { CandFonts::build(&appearance, scale) };
    if let Ok(mut guard) = CAND_FONTS_DYN.lock() {
        if let Some((_, _, old)) = guard.take() {
            unsafe { old.delete() };
        }
        *guard = Some((key, scale, fonts));
    }
    fonts
}

#[derive(Clone, PartialEq, Eq)]
struct FontKey {
    family: String,
    cand: i32,
    pinyin: i32,
    /// 整句面板正文逻辑字号：主题 `font/size` 改动后必须重建字体
    nova: i32,
}

/// 当前生效的候选栏外观（未加载时用默认值）
fn cand_app() -> CandidateAppearance {
    CAND_APP
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_default()
}

/// 把用户设置的候选栏外观转给宿主进程内的候选窗，让它和服务浮窗字号/行高一致。
/// `vertical` 来自「候选排列」设置，决定横排/竖列两种绘制与布局。
fn overlay_appearance_from(
    app: &CandidateAppearance,
    vertical: bool,
    candidate_mode: CandidateMode,
) -> OverlayAppearance {
    OverlayAppearance {
        font_size: app.font_size,
        preedit_font_size: app.preedit_font_size,
        row_height: app.row_height,
        corner_radius: app.corner_radius,
        show_preedit: app.show_preedit,
        vertical,
        font_family: app.font_family.clone(),
        row_spacing: app.row_spacing,
        theme: cand_theme(),
        candidate_mode,
    }
}

/// 候选窗主题：读取配置目录下的 `ime_theme.json`（可选），没有就用默认 token。
/// 按文件修改时间缓存，用户编辑主题文件后下一次重绘自动生效。
fn nova_theme_path() -> PathBuf {
    ImePersistentConfig::default_config_path().with_file_name("ime_theme.json")
}

static CAND_THEME_CACHE: Mutex<Option<(String, u64, CandTheme)>> = Mutex::new(None);

/// 主题文件被设置界面改写后清掉缓存，下一次读取重新解析。
fn invalidate_cand_theme_cache() {
    if let Ok(mut g) = CAND_THEME_CACHE.lock() {
        *g = None;
    }
}

fn cand_theme() -> CandTheme {
    let path = nova_theme_path();
    let meta = std::fs::metadata(&path).ok();
    let sig = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let pstr = path.to_string_lossy().to_string();
    if let Ok(g) = CAND_THEME_CACHE.lock() {
        if let Some((p, s, t)) = g.as_ref() {
            if *p == pstr && *s == sig {
                return t.clone();
            }
        }
    }
    let theme = std::fs::read_to_string(&path)
        .ok()
        .and_then(|txt| CandTheme::from_json(&txt).ok())
        .unwrap_or_default();
    if let Ok(mut g) = CAND_THEME_CACHE.lock() {
        *g = Some((pstr, sig, theme.clone()));
    }
    theme
}

/// 把整句面板主题写入 `ime_theme.json`，并让字体缓存与候选窗立刻按新样式重建。
/// 返回是否写盘成功（写盘失败时内存中的主题仍会生效）。
fn apply_cand_theme(mut theme: CandTheme) -> bool {
    theme.sanitize_nova_style();
    let path = nova_theme_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let ok = std::fs::write(&path, theme.to_json()).is_ok();
    invalidate_cand_theme_cache();
    // 整句面板字号可能变了：旧字体句柄全部释放，下次绘制按新主题重建
    if let Ok(mut g) = CAND_FONTS_DYN.lock() {
        if let Some((_, _, old)) = g.take() {
            unsafe { old.delete() };
        }
    }
    if let Ok(mut g) = UI_FONTS_DYN.lock() {
        if let Some((_, old)) = g.take() {
            unsafe { delete_ui_fonts(&old) };
        }
    }
    ok
}

/// 删除 `ime_theme.json`，整句面板回到内置默认样式。
fn reset_cand_theme_file() -> bool {
    let path = nova_theme_path();
    let ok = match std::fs::remove_file(&path) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    };
    invalidate_cand_theme_cache();
    if let Ok(mut g) = CAND_FONTS_DYN.lock() {
        if let Some((_, _, old)) = g.take() {
            unsafe { old.delete() };
        }
    }
    if let Ok(mut g) = UI_FONTS_DYN.lock() {
        if let Some((_, old)) = g.take() {
            unsafe { delete_ui_fonts(&old) };
        }
    }
    ok
}

/// 每条候选的注音提示（与 `candidates` 同下标）。
fn overlay_candidate_hints(vm: &CandidateWindowViewModel) -> Vec<Option<String>> {
    vm.visible_candidates
        .iter()
        .map(|c| c.pronunciation_hint.clone())
        .collect()
}

/// 每条候选是否带模型标记（Qwen 重排 / Nova 生成均算）。
fn overlay_candidate_ai(vm: &CandidateWindowViewModel) -> Vec<bool> {
    vm.visible_candidates
        .iter()
        .map(|c| candidate_is_model_generated(&c.tag))
        .collect()
}

/// 星语式词块语义随候选数据一起推给宿主内候选窗，保证两处颜色一致。
fn overlay_candidate_blocks(vm: &CandidateWindowViewModel) -> Vec<Vec<TsfNovaBlock>> {
    vm.candidate_blocks
        .iter()
        .map(|blocks| {
            blocks
                .iter()
                .map(|b| TsfNovaBlock {
                    text: b.text.clone(),
                    start: b.start,
                    end: b.end,
                    confidence: b.confidence,
                    alternatives: b
                        .alternatives
                        .iter()
                        .map(|a| TsfNovaAlternative {
                            text: a.text.clone(),
                            confidence: a.confidence,
                            from: a.from,
                        })
                        .collect(),
                    pinned: b.pinned,
                    focused: b.focused,
                    corrected: b.corrected,
                    uncertain: b.uncertain,
                })
                .collect()
        })
        .collect()
}

/// 当前页是否还有上一页 / 下一页。
fn overlay_page_flags(vm: &CandidateWindowViewModel) -> (bool, bool) {
    // 整句模式：面板翻页翻的是备选列（nova_alt_page / nova_alt_pages），不是经典候选页。
    if vm.nova_alt_pages > 0 {
        return (vm.nova_alt_page > 0, vm.nova_alt_page + 1 < vm.nova_alt_pages);
    }
    let has_prev = vm.page_index > 0;
    let has_next = (vm.page_index + 1) * vm.page_size.max(1) < vm.total_candidates;
    (has_prev, has_next)
}

/// 整句预览分段：(片段文本, 是否为手动锁定的词)。服务浮窗第 2 行用绿色标出锁定片段。
fn overlay_sentence_parts(vm: &CandidateWindowViewModel) -> Vec<(String, bool)> {
    vm.full_sentence_parts.clone()
}

/// 预编辑区逐音节显示串 + 是否活跃音节。DLL 据此给活跃音节画下划线，
/// 与服务浮窗第一行的拼音高亮保持一致；`preedit_mode` 决定显示按键还是拼音。
fn overlay_preedit_spans(
    vm: &CandidateWindowViewModel,
    app: &CandidateAppearance,
) -> Vec<(String, bool)> {
    if !app.show_preedit {
        return Vec::new();
    }
    let show_pinyin = app.preedit_mode == PreeditMode::Pinyin;
    vm.syllable_spans
        .iter()
        .enumerate()
        .map(|(i, s)| {
            (
                s.display_text_in(&vm.raw_input, show_pinyin).to_string(),
                vm.active_syllable_index == Some(i),
            )
        })
        .collect()
}

/// 换一份外观设置；字体键变了会让字体缓存失效，由 `ui_fonts` 下次重建
fn set_cand_appearance(app: &CandidateAppearance) {
    let mut app = app.clone();
    app.clamp();
    if let Ok(mut g) = CAND_APP.lock() {
        *g = Some(app);
    }
}

fn font_key(app: &CandidateAppearance) -> FontKey {
    FontKey {
        family: app.font_family.clone(),
        cand: app.font_size,
        pinyin: app.preedit_font_size,
        nova: crate::cand_ui::nova_body_logical_for(app.font_size, &cand_theme()),
    }
}

fn ui_fonts() -> UiFonts {
    let app = cand_app();
    let key = font_key(&app);
    if let Ok(guard) = UI_FONTS_DYN.lock() {
        if let Some((cached, fonts)) = guard.as_ref() {
            if *cached == key {
                return *fonts;
            }
        }
    }
    let fonts = unsafe { build_ui_fonts(&app) };
    if let Ok(mut guard) = UI_FONTS_DYN.lock() {
        // 旧字体句柄先释放，避免改字号改字体时一直累积 GDI 对象
        if let Some((_, old)) = guard.take() {
            unsafe { delete_ui_fonts(&old) };
        }
        *guard = Some((key, fonts));
    }
    fonts
}

unsafe fn delete_ui_fonts(f: &UiFonts) {
    for h in [
        f.pinyin, f.small, f.small_b, f.num, f.cand, f.icon, f.arrow, f.status, f.status_b,
        f.nova_body, f.nova_letter, f.nova_label, f.nova_share,
    ] {
        if h != 0 {
            DeleteObject(h);
        }
    }
}

/// 按外观设置创建一整套字体：候选词用 `font_size`，拼音行用 `preedit_font_size`，
/// 其余（序号、提示、图标、状态栏）保持固定尺寸，只跟随字体族。
/// 整句面板的 nova_* 四档字号按星语主题规则从 `font_size` 换算（见 `cand_ui::nova_font_sizes`）。
unsafe fn build_ui_fonts(app: &CandidateAppearance) -> UiFonts {
    let family = if app.font_family.trim().is_empty() {
        "Microsoft YaHei UI".to_string()
    } else {
        app.font_family.clone()
    };
    let ui = to_wide(&family);
    let mono = to_wide(crate::cand_ui::NOVA_MONO_FAMILY);
    let icon = to_wide("Segoe MDL2 Assets");
    let sym = to_wide("Segoe UI Symbol");
    let mk = |h: i32, w: i32, face: &Vec<u16>| {
        CreateFontW(h, 0, 0, 0, w, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr())
    };
    let (nb, nl, nlab, nsh) =
        crate::cand_ui::nova_font_sizes_for(app.font_size, &cand_theme());
    UiFonts {
        pinyin: mk(-app.preedit_font_size, 400, &ui),
        small: mk(-12, 400, &ui),
        small_b: mk(-12, 700, &ui),
        num: mk(-13, 400, &ui),
        cand: mk(-app.font_size, 400, &ui),
        icon: mk(-12, 400, &icon),
        arrow: mk(-10, 400, &sym),
        status: mk(-14, 400, &ui),
        status_b: mk(-16, 700, &ui),
        nova_body: mk(-nb, 400, &ui),
        nova_letter: mk(-nl, 400, &mono),
        nova_label: mk(-nlab, 400, &mono),
        nova_share: mk(-nsh, 400, &mono),
    }
}

/// 用临时内存 DC 测量文本像素宽度（与绘制使用同一字体，保证热区与绘制严格一致）
struct TextMeasurer {
    dc: isize,
    old: isize,
}

impl TextMeasurer {
    unsafe fn new() -> Self {
        let dc = CreateCompatibleDC(0);
        let old = SelectObject(dc, ui_fonts().pinyin);
        Self { dc, old }
    }
    unsafe fn width(&self, font: isize, s: &str) -> i32 {
        // 必须和共享绘制器用同一套 GDI 度量（DrawTextW + DT_CALCRECT），
        // 否则 GetTextExtentPoint32W 的几像素差会让 DT_END_ELLIPSIS 提前生效。
        crate::cand_ui::measure_text(self.dc, font, s)
    }
}

impl Drop for TextMeasurer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteDC(self.dc);
        }
    }
}

/// 获取排除任务栏后的桌面工作区矩形 (`SPI_GETWORKAREA`)
unsafe fn get_work_area() -> RECT {
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if SystemParametersInfoW(0x0030 /* SPI_GETWORKAREA */, 0, &mut rc, 0) != 0
        && rc.right > rc.left + 200
        && rc.bottom > rc.top + 200
    {
        rc
    } else {
        let sw = GetSystemMetrics(SM_CXSCREEN).max(1024);
        let sh = GetSystemMetrics(SM_CYSCREEN).max(768);
        RECT {
            left: 0,
            top: 0,
            right: sw,
            bottom: sh - 48,
        }
    }
}

/// 获取指定坐标所在显示器（若越界则取最近显示器）排除任务栏后的桌面工作区矩形，兼容多显示器环境
unsafe fn get_work_area_for_point(x: i32, y: i32) -> RECT {
    let hmon = MonitorFromPoint(POINT { x, y }, 2 /* MONITOR_DEFAULTTONEAREST */);
    if hmon != 0 {
        let mut mi = MONITORINFO {
            cb_size: std::mem::size_of::<MONITORINFO>() as u32,
            rc_monitor: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            rc_work: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            dw_flags: 0,
        };
        if GetMonitorInfoW(hmon, &mut mi) != 0
            && mi.rc_work.right > mi.rc_work.left + 200
            && mi.rc_work.bottom > mi.rc_work.top + 200
        {
            return mi.rc_work;
        }
    }
    get_work_area()
}

// ---------------------------------------------------------------------------
// 设置窗的 DPI 缩放
//
// 整个进程仍然是 DPI 未感知的：候选框和状态栏沿用原来的坐标体系，一行不动。
// 只有设置窗在创建的那一刻把线程临时切到 PER_MONITOR_AWARE_V2，让它按物理像素渲染 ——
// 否则 Windows 会把这张 96 DPI 的位图整体拉伸，文字、1px 边框、圆角一起被插值放大，
// 那就是「马赛克」的来源。
//
// 缩放只作用在设置窗的绘制上：坐标经 sc() 换算；字体在 WM_CREATE 时就按物理像素建好，
// 所以 s_text 只需要缩放矩形、不需要再缩放字体。绘制结束后缩放复位，
// 共用的绘图函数因此不会误伤候选框与状态栏。
// ---------------------------------------------------------------------------

/// 设置窗所在显示器的 DPI（96 = 100% 缩放）
static SETTINGS_DPI: AtomicUsize = AtomicUsize::new(96);

thread_local! {
    /// 当前绘制上下文的缩放系数。只有设置窗绘制期间是 DPI/96，其余时间保持 1.0
    static UI_SCALE: std::cell::Cell<f64> = const { std::cell::Cell::new(1.0) };
}

fn ui_scale() -> f64 {
    UI_SCALE.with(|c| c.get())
}

fn set_ui_scale(v: f64) {
    UI_SCALE.with(|c| c.set(v));
}

/// 设置窗逻辑坐标 → 物理像素
fn sc(v: i32) -> i32 {
    let s = ui_scale();
    if s == 1.0 {
        v
    } else {
        (v as f64 * s).round() as i32
    }
}

/// 设置窗的缩放系数。鼠标命中测试用：不受当前绘制上下文影响
fn settings_scale() -> f64 {
    SETTINGS_DPI.load(Ordering::Relaxed) as f64 / 96.0
}

/// 按设置窗 DPI 换算，不看当前绘制上下文。
/// 创建子控件、建字体时用这个 —— 那些时刻线程局部量可能还没被设成设置窗的比例。
fn sc_settings(v: i32) -> i32 {
    let s = settings_scale();
    if s == 1.0 {
        v
    } else {
        (v as f64 * s).round() as i32
    }
}

/// 物理像素 → 设置窗逻辑坐标（鼠标消息里给的是物理像素）
fn to_logical(v: i32) -> i32 {
    let s = settings_scale();
    if s == 1.0 {
        v
    } else {
        (v as f64 / s).round() as i32
    }
}

const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: isize = -4;
const DPI_AWARENESS_CONTEXT_UNAWARE: isize = -1;

/// 以 DPI 未感知上下文读取光标屏幕坐标（服务内部逻辑坐标）。
/// 候选窗本身按 PER_MONITOR_AWARE_V2 创建，窗口过程执行时线程上下文可能被系统切成
/// 物理像素，而 `st.cand_pos` 仍是逻辑坐标；拖动候选窗时必须统一按逻辑坐标计算。
unsafe fn cursor_pos_service_coords() -> POINT {
    let prev = set_thread_dpi_context(DPI_AWARENESS_CONTEXT_UNAWARE);
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    if prev != 0 {
        set_thread_dpi_context(prev);
    }
    pt
}

/// 临时切换当前线程的 DPI 感知上下文，返回原来的值（0 = 系统太旧，不支持，调用方忽略即可）
unsafe fn set_thread_dpi_context(ctx: isize) -> isize {
    let dll = to_wide("user32.dll");
    let h = LoadLibraryW(dll.as_ptr());
    if h == 0 {
        return 0;
    }
    match gp_sym::<unsafe extern "system" fn(isize) -> isize>(h, "SetThreadDpiAwarenessContext") {
        Some(f) => f(ctx),
        None => 0,
    }
}

/// 系统（主显示器）的 DPI。设置窗还没创建时用它先把尺寸算出来
unsafe fn get_dpi_for_system() -> u32 {
    let dll = to_wide("user32.dll");
    let h = LoadLibraryW(dll.as_ptr());
    if h == 0 {
        return 96;
    }
    match gp_sym::<unsafe extern "system" fn() -> u32>(h, "GetDpiForSystem") {
        Some(f) => {
            let d = f();
            if d >= 48 {
                d
            } else {
                96
            }
        }
        None => 96,
    }
}

/// DPI 未感知进程通过 `GetSystemMetrics` 只能看到虚拟化后的坐标（如 1536×960），
/// 而 TSF/DPI 感知宿主上报的是物理像素（实测主屏 3072×1920，坐标 `(1290,1564)`）。
/// `EnumDisplaySettingsW` 不受 DPI 虚拟化影响，可用于还原这组缩放比例。
unsafe fn primary_physical_size() -> Option<(i32, i32)> {
    let mut dm: DevModeW = std::mem::zeroed();
    dm.dm_size = std::mem::size_of::<DevModeW>() as u16;
    if EnumDisplaySettingsW(null(), ENUM_CURRENT_SETTINGS, &mut dm) == 0 {
        return None;
    }
    let w = dm.dm_pels_width as i32;
    let h = dm.dm_pels_height as i32;
    if w > 0 && h > 0 {
        Some((w, h))
    } else {
        None
    }
}

/// 把 TSF 上报的物理像素坐标换算成中央服务当前使用的坐标空间。
///
/// TSF 的 `GetTextExt` / 插入符坐标始终是**物理像素**（即使宿主进程是 DPI 未感知的，
/// Windows 11 记事本实测也是物理坐标），而本服务清单声明为 DPI unaware + gdiScaling，
/// 窗口坐标是逻辑像素。旧实现只在坐标“超出逻辑屏幕”时才换算：200% 缩放下，
/// 位于屏幕左上方（逻辑宽高以内）的光标不会触发换算，候选窗被直接放到物理坐标上，
/// 再被 DWM 放大一次，表现为候选栏跑到光标右下方很远的地方（两倍坐标）。
///
/// 因此只要物理屏幕大于逻辑屏幕（缩放 > 100%）就统一换算；100% 缩放下比值为 1，
/// 结果是原值。非主屏/负坐标由调用方的显示器校验兜底。
unsafe fn tsf_point_to_service_coords(x: i32, y: i32) -> (i32, i32) {
    let vw = GetSystemMetrics(SM_CXSCREEN);
    let vh = GetSystemMetrics(SM_CYSCREEN);
    let Some((pw, ph)) = primary_physical_size() else {
        return (x, y);
    };
    scale_physical_point(x, y, vw, vh, pw, ph)
}

/// 纯函数：把物理像素坐标按「逻辑屏 / 物理屏」比例换算到 DPI 未感知服务的逻辑坐标。
fn scale_physical_point(x: i32, y: i32, vw: i32, vh: i32, pw: i32, ph: i32) -> (i32, i32) {
    if vw <= 0 || vh <= 0 || pw <= 0 || ph <= 0 {
        return (x, y);
    }
    let sx = vw as f64 / pw as f64;
    let sy = vh as f64 / ph as f64;
    // 只接受合理的 DPI 缩放（例如 200% 对应 0.5），防止异常显示模式误伤。
    if !(0.25..=1.0).contains(&sx) || !(0.25..=1.0).contains(&sy) {
        return (x, y);
    }
    (
        (x as f64 * sx).round() as i32,
        (y as f64 * sy).round() as i32,
    )
}

/// DLL 尚未拿到有效坐标时使用的哨兵组合。
///
/// 必须是「组合」而不是「单个分量」：Chrome 地址栏实测报过 `(500,64)`，
/// 旧代码把 `x == 500` 整列坐标都当无效，触发 re-resolve 后候选栏横向漂移。
fn is_sentinel_caret_point(x: i32, y: i32) -> bool {
    (x == 0 && y == 0) || (x == 500 && y == 500)
}

/// 校验坐标是否落在某块真实显示器的可见区域内。
/// 越界坐标绝不能交给 [`clamp_to_work_area`]，否则候选框会被钳到工作区右下角。
unsafe fn is_plausible_tsf_caret_point(x: i32, y: i32) -> bool {
    if is_sentinel_caret_point(x, y) {
        return false;
    }

    // 首选：坐标必须落在某块真实显示器的可见区域内（支持负坐标的多显示器布局）
    let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL);
    if hmon != 0 {
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cb_size = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut mi) != 0
            && mi.rc_monitor.right > mi.rc_monitor.left
            && mi.rc_monitor.bottom > mi.rc_monitor.top
        {
            return x >= mi.rc_monitor.left
                && x < mi.rc_monitor.right
                && y >= mi.rc_monitor.top
                && y < mi.rc_monitor.bottom;
        }
    }

    // 兜底：显示器 API 异常时，用整个虚拟桌面范围再做一次宽松校验
    let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
    let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
    let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
    let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
    x >= vx && y >= vy && x < vx.saturating_add(vw) && y < vy.saturating_add(vh)
}

/// 将窗口坐标限制在目标显示器排除任务栏后的桌面工作区内（绝不压到任务栏或拖出屏幕边框）
unsafe fn clamp_to_work_area(x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    let wa = get_work_area_for_point(x + w / 2, y + h / 2);
    let min_x = wa.left + 2;
    let max_x = (wa.right - w - 2).max(min_x);
    let min_y = wa.top + 2;
    let max_y = (wa.bottom - h - 2).max(min_y);
    (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
}

/// 候选窗跟随光标时先尝试下方，放不下就翻到上方；只有两侧都放不下时才退回 clamp。
/// 这条路径服务于还没切到进程内候选窗的宿主，也避免服务侧浮窗压住屏幕底部的输入框。
/// `sentence=true`（整句面板）照搬星语 `wantsUpward`：光标在屏幕下方三分之一
/// 或下方放不下时翻到光标上方，面板向上生长（字母行贴着光标，备选列在最上面）。
/// 返回 `(x, y, upward)`。
unsafe fn candidate_window_pos_ex(
    anchor_x: i32,
    anchor_y: i32,
    w: i32,
    h: i32,
    sentence: bool,
) -> (i32, i32, bool) {
    let wa = get_work_area_for_point(anchor_x, anchor_y);
    let below_y = anchor_y + 8;
    let above_y = anchor_y - h - 8;
    let (y, upward) = if sentence {
        let wa_h = (wa.bottom - wa.top).max(1);
        let lower_part = anchor_y - wa.top > wa_h * 2 / 3;
        let upward = lower_part || below_y + h > wa.bottom;
        (if upward { above_y } else { below_y }, upward)
    } else if below_y + h <= wa.bottom {
        (below_y, false)
    } else if above_y >= wa.top {
        (above_y, true)
    } else {
        (below_y, false)
    };
    let x = anchor_x.clamp(wa.left + 2, (wa.right - w - 2).max(wa.left + 2));
    (
        x,
        y.clamp(wa.top + 2, (wa.bottom - h - 2).max(wa.top + 2)),
        upward,
    )
}

/// 取消组合后把候选锚点放回安全位置。开始菜单/搜索拿不到宿主锚点时，
/// 用工作区顶部居中，绝不能变成 (0,0) → clamp 到屏幕左上角 (2,2)。
fn reset_candidate_anchor(st: &mut GlobalImeState) {
    let fg = unsafe { get_foreground_exe_name() };
    if is_shell_appcontainer_host(&fg) {
        let wa = unsafe { get_work_area() };
        st.cand_pos = ((wa.left + wa.right - CAND_W) / 2, wa.top + 8);
    } else {
        st.cand_pos = (0, 0) /* ordinary host sentinel */;
    }
}

/// 启用 Windows 11 原生硬件抗锯齿圆角与立体投影
unsafe fn enable_win11_round_corners(hwnd: isize) {
    if hwnd != 0 {
        let dll = to_wide("dwmapi.dll");
        let h_mod = LoadLibraryW(dll.as_ptr());
        if h_mod != 0 {
            let p = GetProcAddress(h_mod, b"DwmSetWindowAttribute\0".as_ptr());
            if !p.is_null() {
                type DwmSetAttrFn = unsafe extern "system" fn(isize, u32, *const u32, u32) -> i32;
                let func: DwmSetAttrFn = std::mem::transmute(p);
                let pref: u32 = 2; // DWMWCP_ROUND
                let hr = func(
                    hwnd,
                    33, /* DWMWA_WINDOW_CORNER_PREFERENCE */
                    &pref,
                    std::mem::size_of::<u32>() as u32,
                );
                if hr == 0 {
                    DWM_ROUND_OK.store(true, Ordering::Relaxed);
                    // 细浅灰描边，与 Win11 系统弹出层一致
                    let border: u32 = UI_BORDER();
                    let _ = func(
                        hwnd,
                        34, /* DWMWA_BORDER_COLOR */
                        &border,
                        std::mem::size_of::<u32>() as u32,
                    );
                }
            }
        }
    }
}

const ID_CHK_AI_ENABLED: isize = 1001;
const ID_EDT_API_BASE: isize = 1003;
const ID_EDT_MODEL: isize = 1004;
const ID_BTN_PROBE_LOCAL: isize = 1006;
const ID_BTN_TEST_CONN: isize = 1007;
const ID_BTN_PRESET_QWEN15B: isize = 1010;
const ID_BTN_PRESET_QWEN05B: isize = 1011;
const ID_BTN_LOCAL_OFF: isize = 1012;
const ID_BTN_LOCAL_QWEN: isize = 1013;
const ID_BTN_LOCAL_GPT2: isize = 1014;
const ID_BTN_PRESET_NOVA_GPT2: isize = 1015;
const ID_BTN_IMPORT_NOVA_GPT2: isize = 1016;
const ID_BTN_PRESET_NOVA_LARGE: isize = 1017;
const ID_BTN_PRESET_NOVA_ULTRA: isize = 1018;
const ID_BTN_PRESET_NOVA_V1: isize = 1019;
const ID_CHK_Z_ZH: isize = 1020;
const ID_CHK_AN_ANG: isize = 1021;
const ID_CHK_TYPO: isize = 1022;
const ID_CHK_N_L: isize = 1023;
const ID_CHK_F_H: isize = 1024;
/// 成对符号自动补全（中文标点模式输入单边引号/括号补出一对、光标居中，选中文本时包裹选区）
const ID_CHK_PAIRED_SYMBOLS: isize = 1027;
/// 输入方案分段按钮：全拼 / 双拼（选双拼后下方方案栏可选）
const ID_BTN_SCHEME_FULL: isize = 1025;
const ID_BTN_SCHEME_SP: isize = 1026;
/// 双拼方案列表项起始 ID：第 i 项 = `ID_BTN_SCHEME_BASE + i`，顺序与 `ShuangpinScheme::ALL` 一致
const ID_BTN_SCHEME_BASE: isize = 1100;
/// 双拼方案按钮个数：跟着 `ShuangpinScheme::ALL` 走，新增方案不用再改这里和下面几处 range
const SCHEME_BTN_COUNT: usize = ShuangpinScheme::ALL.len();
/// 「候选与界面」页的子页签：排列 / 字体 / 窗口 / 预编辑 / 接入
const ID_BTN_CANDTAB_BASE: isize = 1120;
const CAND_TAB_COUNT: usize = 6;
const CAND_TAB_LAYOUT: usize = 0;
const CAND_TAB_FONT: usize = 1;
const CAND_TAB_WINDOW: usize = 2;
const CAND_TAB_PREEDIT: usize = 3;
const CAND_TAB_NOVA: usize = 4;
const CAND_TAB_ACCESS: usize = 5;
const CAND_TAB_NAMES: [&str; CAND_TAB_COUNT] = [
    "模式与排列",
    "字体与大小",
    "窗口样式",
    "预编辑",
    "整句样式",
    "接入方式",
];
/// 候选词可选字体（显示名, 字体族名）
const CAND_FONT_FAMILIES: [(&str, &str); 4] = [
    ("微软雅黑", "Microsoft YaHei UI"),
    ("等线", "DengXian"),
    ("宋体", "SimSun"),
    ("黑体", "SimHei"),
];
/// 候选与界面：排列
const ID_BTN_LAYOUT_H: isize = 1140;
const ID_BTN_LAYOUT_V: isize = 1141;
const ID_BTN_PAGE_SIZE_DEC: isize = 1142;
const ID_BTN_PAGE_SIZE_INC: isize = 1143;
const ID_STATIC_PAGE_SIZE: isize = 1144;
/// 候选与界面：字体
const ID_BTN_FONT_BASE: isize = 1150;
const ID_BTN_FONT_SIZE_DEC: isize = 1160;
const ID_BTN_FONT_SIZE_INC: isize = 1161;
const ID_STATIC_FONT_SIZE: isize = 1162;
/// 候选与界面：窗口样式（不透明度 / 圆角 / 行高 / 行距）
const ID_BTN_OPACITY_DEC: isize = 1170;
const ID_BTN_OPACITY_INC: isize = 1171;
const ID_STATIC_OPACITY: isize = 1172;
const ID_BTN_RADIUS_DEC: isize = 1173;
const ID_BTN_RADIUS_INC: isize = 1174;
const ID_STATIC_RADIUS: isize = 1175;
const ID_BTN_ROW_H_DEC: isize = 1176;
const ID_BTN_ROW_H_INC: isize = 1177;
const ID_STATIC_ROW_H: isize = 1178;
const ID_BTN_ROW_GAP_DEC: isize = 1179;
const ID_BTN_ROW_GAP_INC: isize = 1180;
const ID_STATIC_ROW_GAP: isize = 1181;
/// 候选与界面：预编辑
const ID_BTN_PREEDIT_SIZE_DEC: isize = 1190;
const ID_BTN_PREEDIT_SIZE_INC: isize = 1191;
const ID_STATIC_PREEDIT_SIZE: isize = 1192;
const ID_CHK_SHOW_PREEDIT: isize = 1193;
const ID_BTN_PREEDIT_RAW: isize = 1194;
const ID_BTN_PREEDIT_PINYIN: isize = 1195;
/// 候选与界面：候选栏显示模式（传统模式 / 整句输入模式）
const ID_BTN_MODE_TRAD: isize = 1196;
const ID_BTN_MODE_SENT: isize = 1197;
const ID_LBL_STATUS: isize = 1030;
const ID_BTN_CLEAR_MEM: isize = 1040;
const ID_BTN_SAVE: isize = 1041;
const ID_BTN_CLOSE: isize = 1042;
const ID_BTN_REG_TSF: isize = 1050;
const ID_BTN_UNREG_TSF: isize = 1051;
const ID_BTN_OPEN_LEX_DIR: isize = 1060;
const ID_BTN_OPEN_DATA_DIR: isize = 1061;
const ID_BTN_RESET_ALL: isize = 1062;
/// 「候选与界面 → 整句样式」页的按钮
const ID_BTN_OPEN_NOVA_EDITOR: isize = 1063;
const ID_BTN_RESET_NOVA_THEME: isize = 1064;
/// 「整句样式」页：显示 / 隐藏词块和备选格右侧的模型概率。
const ID_CHK_NOVA_SHOW_SHARE: isize = 1065;
// ---- WebDAV 同步页控件 ID（独立区间，避开 1000-1422 已有控件） ----
const ID_EDT_SYNC_URL: isize = 1500;
const ID_EDT_SYNC_USER: isize = 1501;
const ID_EDT_SYNC_PASS: isize = 1502;
const ID_EDT_SYNC_ENCRYPTION_PASSPHRASE: isize = 1510;
const ID_CHK_SYNC_SETTINGS: isize = 1503;
const ID_CHK_SYNC_PHRASES: isize = 1504;
const ID_CHK_SYNC_CLIPBOARD: isize = 1505;
const ID_CHK_SYNC_USER_WORDS: isize = 1506;
const ID_BTN_SYNC_TEST: isize = 1507;
const ID_BTN_SYNC_NOW: isize = 1508;
const ID_CHK_SYNC_AUTO: isize = 1509;
/// WebDAV 密码 / 加密口令的「显示 / 隐藏」切换按钮
const ID_BTN_SYNC_SHOW_PASS: isize = 1511;
const ID_BTN_SYNC_SHOW_ENC: isize = 1512;

// ---- 整句面板样式编辑器（独立窗口）控件 ID ----
/// 形状/字号参数 `idx` 的步进器：减 = 1300+idx*3，加 = +1，数值文本 = +2
const ID_NOVA_STYLE_BASE: isize = 1300;
/// 颜色色块按钮 = 1340+idx，十六进制文本 = 1380+idx
const ID_NOVA_COLOR_BASE: isize = 1340;
const ID_NOVA_HEX_BASE: isize = 1380;
const ID_BTN_NOVA_RESET: isize = 1420;
const ID_BTN_NOVA_CANCEL: isize = 1421;
const ID_BTN_NOVA_SAVE: isize = 1422;

// ---- 用户词管理（独立窗口）控件 ID ----
/// 设置「词库」页里打开用户词管理窗口的入口按钮
const ID_BTN_OPEN_USER_WORDS: isize = 2300;
const ID_LIST_USER_WORDS: isize = 2310;
const ID_EDT_USER_WORD_SEARCH: isize = 2311;
const ID_STATIC_USER_WORD_COUNT: isize = 2312;
const ID_STATIC_USER_WORD_STATUS: isize = 2313;
const ID_BTN_USER_WORD_DELETE: isize = 2314;
const ID_BTN_USER_WORD_CLOSE: isize = 2315;
const ID_EDT_USER_WORD_CODE: isize = 2316;
const ID_EDT_USER_WORD_TEXT: isize = 2317;
const ID_BTN_USER_WORD_ADD: isize = 2318;

/// 「候选与界面」页里成组出现的控件句柄（按子页签切换显隐）
#[derive(Default, Clone, Copy)]
struct CandCtrls {
    tabs: [isize; CAND_TAB_COUNT],
    layout_h: isize,
    layout_v: isize,
    page_size_dec: isize,
    page_size_inc: isize,
    page_size_val: isize,
    fonts: [isize; 4],
    font_size_dec: isize,
    font_size_inc: isize,
    font_size_val: isize,
    opacity_dec: isize,
    opacity_inc: isize,
    opacity_val: isize,
    radius_dec: isize,
    radius_inc: isize,
    radius_val: isize,
    row_h_dec: isize,
    row_h_inc: isize,
    row_h_val: isize,
    row_gap_dec: isize,
    row_gap_inc: isize,
    row_gap_val: isize,
    preedit_size_dec: isize,
    preedit_size_inc: isize,
    preedit_size_val: isize,
    show_preedit: isize,
    preedit_raw: isize,
    preedit_pinyin: isize,
    nova_show_share: isize,
}

#[derive(Default, Clone, Copy)]
struct SettingsControls {
    btn_local_off: isize,
    btn_local_qwen: isize,
    btn_local_gpt2: isize,
    edt_api_base: isize,
    edt_model: isize,
    chk_z_zh: isize,
    chk_an_ang: isize,
    chk_typo: isize,
    chk_n_l: isize,
    chk_f_h: isize,
    chk_paired_symbols: isize,
    btn_scheme_full: isize,
    btn_scheme_sp: isize,
    /// 双拼方案按钮，顺序同 `ShuangpinScheme::ALL`
    btn_schemes: [isize; SCHEME_BTN_COUNT],
    cand: CandCtrls,
    btn_mode_trad: isize,
    btn_mode_sent: isize,
    lbl_status: isize,
    btn_reg_tsf: isize,
    btn_unreg_tsf: isize,
    // ---- WebDAV 同步页 ----
    edt_sync_url: isize,
    edt_sync_user: isize,
    edt_sync_pass: isize,
    edt_sync_encryption_passphrase: isize,
    chk_sync_settings: isize,
    chk_sync_phrases: isize,
    chk_sync_clipboard: isize,
    chk_sync_user_words: isize,
    chk_sync_auto: isize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandHitZone {
    None,
    DragHeader,
    PinyinSyllable(usize),
    PinyinEndZone,
    PrevSyllableBtn,
    NextSyllableBtn,
    PrevPageBtn,
    NextPageBtn,
    CommitFullSentenceBtn,
    ClearPinyinBtn,
    CandidateRow(usize),
    /// 星语词块热区 `(候选下标, 词块下标)`。
    NovaBlock(usize, usize),
    NovaAlt(usize),
    /// 星语整句面板：字母行第 N 格。
    NovaLetter(usize),
    /// 星语整句面板：第 N 个词块。
    NovaChip(usize),
    /// 星语整句面板：焦点块下第 N 个备选格。
    NovaChoice(usize),
    AcceptGhostBtn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusHitZone {
    None,
    DragArea,
    ToggleLangBtn,
    TogglePunctBtn,
    OpenSettingsBtn,
    ClipboardBtn,
    ExitBtn,
}

#[derive(Clone, Copy)]
struct CandHotspot {
    rect: RECT,
    zone: CandHitZone,
}

/// 用户点开某个星语词块后的快速替换列状态。
#[derive(Clone, Debug)]
struct NovaAltMenu {
    visible_idx: usize,
    start: usize,
    end: usize,
    title: String,
    /// (备选文本, 置信度, 备选起始音节)：选中后只固定 `from..from+字数` 这一段。
    alts: Vec<(String, f32, usize)>,
}

struct GlobalImeState {
    session: TsfKeySession,
    /// 与 `session.core` 共享同一份词库映射；设置页切换 GPT-2 模式时用它重建生成器。
    lexicon: CompiledLexicon,
    persistent_cfg: ImePersistentConfig,
    chinese_punct_mode: bool,
    shift_tap_armed: bool,
    tsf_mode_active: bool,
    eaten_vks: [bool; 256],
    hwnd_cand: isize,
    hwnd_status: isize,
    hwnd_settings: isize,
    settings_ctrls: SettingsControls,
    cand_hover: CandHitZone,
    nova_alt_menu: Option<NovaAltMenu>,
    status_hover: StatusHitZone,
    cand_pos: (i32, i32),
    /// 整句面板是否向上生长（光标在屏幕下方/下面放不下时翻到光标上方）。
    cand_upward: bool,
    /// 最近一次有效的光标锚点（物理像素），用于按新候选高度重新决定整句面板方向。
    last_caret: Option<(i32, i32)>,
    status_pos: (i32, i32),
    dragging_status: Option<(i32, i32)>,
    status_drag_moved: bool,
    dragging_cand: Option<(i32, i32)>,
    last_fg_exe: String,
    /// 待由主线程注入上屏的文本及上屏后的光标位移量（成对符号补全后回退居中需要）。
    pending_tsf_commits: Vec<(String, i32)>,
    /// 滚动标点上下文（最近上屏/直通文本），供智能标点判断全角/半角、引号与括号配对
    punct_context: SmartPunctuationContext,
    /// 自动补出右半的栈（成对符号跨过用，带前台窗口焦点标识）
    paired_stack: PairedPunctuationStack,
    /// 最近一次已处理的全局鼠标点击时间戳，用户点击宿主其他位置后清空标点上下文避免跨位置误配
    last_seen_mouse_click_ms: u64,
}

impl GlobalImeState {
    /// 若用户用鼠标点击了宿主应用的其他位置（非候选框/状态栏/设置窗），清空滚动标点上下文避免跨位置误配
    fn sync_punct_context_after_mouse(&mut self) {
        let global_ms = LAST_GLOBAL_MOUSE_CLICK_MS.load(Ordering::Relaxed);
        if global_ms != 0 && global_ms != self.last_seen_mouse_click_ms {
            self.last_seen_mouse_click_ms = global_ms;
            let own_ms = LAST_OWN_UI_CLICK_MS.load(Ordering::Relaxed);
            if global_ms.abs_diff(own_ms) > 100 {
                self.punct_context.clear();
                // 鼠标点到宿主其他位置会移动光标，自动补出的右半可能已不在原位
                self.paired_stack.clear();
            }
        }
    }

    fn record_passthrough_vk(&mut self, vk: u32, shift: bool, ctrl: bool, alt: bool, caps_on: bool) {
        self.sync_punct_context_after_mouse();
        self.punct_context
            .record_win32_passthrough(vk, shift, ctrl, alt, caps_on);
    }

    fn record_committed_text(&mut self, text: &str) {
        self.sync_punct_context_after_mouse();
        self.punct_context.push_text(text);
    }

    fn use_chinese_punct_now(&self) -> bool {
        self.chinese_punct_mode && self.session.active_scene != AppScene::CodeEditor
    }

    fn paired_symbols_enabled(&self) -> bool {
        self.persistent_cfg.paired_symbols
            && self.chinese_punct_mode
            && self.session.active_scene != AppScene::CodeEditor
    }
}

/// 成对标点决策结果，供 TSF IPC 与低级键盘钩子两条上屏路径共用。
struct PairedOutcome {
    /// 应上屏的文本；`StepOver` 时为空
    text: String,
    /// 上屏后光标相对移动量（-1 居中 / +1 跨过 / 0 不动）
    caret_delta: i32,
    /// 只移动光标、不写文本（跨过自动补出的右半）
    caret_move_only: bool,
}

/// 对一次中文标点按键跑成对符号决策。`editor` 用前台窗口句柄标识宿主，
/// 焦点切换后栈自动失效；`after` 为光标右侧文本（`None` 表示钩子模式拿不到）。
fn decide_paired_for_key(
    st: &mut GlobalImeState,
    key: char,
    resolved: &str,
    selected_text: &str,
    after: Option<&str>,
) -> PairedOutcome {
    let editor = unsafe { GetForegroundWindow() as u64 };
    let enabled = st.paired_symbols_enabled();
    let action = resolve_paired_action(
        key,
        resolved,
        selected_text,
        after,
        editor,
        enabled,
        &mut st.paired_stack,
    );
    match action {
        PairedAction::Plain(text) => PairedOutcome {
            text,
            caret_delta: 0,
            caret_move_only: false,
        },
        PairedAction::WrapSelection(text) => PairedOutcome {
            text,
            caret_delta: 0,
            caret_move_only: false,
        },
        PairedAction::AutoPair(text) => PairedOutcome {
            text,
            caret_delta: -1,
            caret_move_only: false,
        },
        PairedAction::StepOver => PairedOutcome {
            text: String::new(),
            caret_delta: 1,
            caret_move_only: true,
        },
    }
}

/// 真正取消当前组合。焦点丢失/进程切换/停用都必须走这里，而不是手工 clear 三个字段——
/// 后者会留下锁定词块、翻页位置、幽灵文本，并在下一次组合里以「旧输入残留 / 候选栏漂移」的形式出现。
fn cancel_composition_state(st: &mut GlobalImeState) {
    st.nova_alt_menu = None;
    if st.session.is_composing()
        || !st.session.current_candidates.is_empty()
        || st.session.pending_ghost_text.is_some()
    {
        st.session.cancel_composition();
        st.eaten_vks = [false; 256];
        // 与 iOS ime-ffi::reset 对齐：输入结束后把清树排到 worker 队尾，
        // 防止 tree_lm 节点跨句累积吃满 cap，在下一句中途 truncate 导致打分失败。
        if let Some(nova) = st.session.nova.as_ref() {
            nova.reset_tree_async();
        }
    }
    COMPOSITION_OWNER_PID.store(0, Ordering::Relaxed);
}

static GLOBAL_STATE: Mutex<Option<GlobalImeState>> = Mutex::new(None);

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

#[inline]
const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

#[allow(dead_code)]
unsafe fn draw_text(hdc: isize, x: i32, y: i32, text: &str, color: u32) {
    SetTextColor(hdc, color);
    let wide: Vec<u16> = OsStr::new(text).encode_wide().collect();
    TextOutW(hdc, x, y, wide.as_ptr(), wide.len() as i32);
}

unsafe fn fill_rect_color(hdc: isize, left: i32, top: i32, right: i32, bottom: i32, color: u32) {
    let dx = SETTINGS_PAINT_DX.load(Ordering::Relaxed);
    let dy = SETTINGS_PAINT_DY.load(Ordering::Relaxed);
    let rc = RECT {
        left: sc(left + dx),
        top: sc(top + dy),
        right: sc(right + dx),
        bottom: sc(bottom + dy),
    };
    let brush = CreateSolidBrush(color);
    FillRect(hdc, &rc, brush);
    DeleteObject(brush);
}

/// 按当前 UI 缩放填充一个矩形。`rc` 传逻辑坐标（仅设置窗使用）
unsafe fn fill_rect_struct(hdc: isize, rc: &RECT, color: u32) {
    let rc = RECT {
        left: sc(rc.left),
        top: sc(rc.top),
        right: sc(rc.right),
        bottom: sc(rc.bottom),
    };
    let brush = CreateSolidBrush(color);
    FillRect(hdc, &rc, brush);
    DeleteObject(brush);
}

#[allow(dead_code)]
fn truncate_left_chars(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else {
        let tail: String = chars[chars.len() - max_chars..].iter().collect();
        format!("...{}", tail)
    }
}

/// 将选定文本通过 `SendInput(KEYEVENTF_UNICODE)` 直接注入当前活动窗口（兼容记事本、微信、浏览器、VS Code 等所有应用）
unsafe fn send_unicode_text(text: &str) {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    if utf16.is_empty() {
        return;
    }
    let mut inputs = Vec::with_capacity(utf16.len() * 2);
    for &unit in &utf16 {
        inputs.push(INPUT {
            input_type: 1,
            _pad0: 0,
            w_vk: 0,
            w_scan: unit,
            dw_flags: 0x0004, // KEYEVENTF_UNICODE
            time: 0,
            _pad1: 0,
            dw_extra_info: 0,
            _pad_union: 0,
        });
        inputs.push(INPUT {
            input_type: 1,
            _pad0: 0,
            w_vk: 0,
            w_scan: unit,
            dw_flags: 0x0004 | 0x0002, // KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
            time: 0,
            _pad1: 0,
            dw_extra_info: 0,
            _pad_union: 0,
        });
    }
    let sent = SendInput(
        inputs.len() as u32,
        inputs.as_ptr(),
        std::mem::size_of::<INPUT>() as i32,
    );
    // 若当前前台窗口为管理员高权限窗口（如 Taskmgr.exe），跨进程 SendInput 会被 Windows UIPI 拦截并返回 0，
    // 此时将待上屏文本压入高权限回传队列，由目标进程内的 ime_tsf_win.dll 以自身高权限执行上屏！
    if sent == 0 {
        if let Ok(mut q) = PENDING_ELEVATED_COMMITS.lock() {
            q.push(text.to_string());
        }
    }
}

/// 注入一次虚拟键单击（用于钩子模式下成对符号的光标居中 / 跨过右半）。
/// 注入事件带 `LLKHF_INJECTED`，本输入法的低级钩子会直接放行，不会被当成一次新按键。
///
/// 成对符号里 `(`、`"`、`*` 等本身要按住 Shift 才能输入：按键被吃掉时用户手里的 Shift
/// 还没松开，直接注入 VK_LEFT 会被宿主当成 Shift+←（把刚补出的右半符号选中）。所以注入
/// 方向键前后临时松开/按回当前按下的修饰键，保证这次方向键不带任何修饰。
fn vk_tap_key_event(vk: u16, key_up: bool) -> INPUT {
    INPUT {
        input_type: 1,
        _pad0: 0,
        w_vk: vk,
        w_scan: 0,
        dw_flags: if key_up { 0x0002 } else { 0 },
        time: 0,
        _pad1: 0,
        dw_extra_info: 0,
        _pad_union: 0,
    }
}

/// 构造一次「不带修饰键」的虚拟键点击输入序列（纯函数，便于单测）：
/// 先松开 `held` 里的修饰键 → 单击 `vk` → 按相反顺序把修饰键按回。
fn build_vk_tap_inputs(vk: u16, held: &[u16]) -> Vec<INPUT> {
    let mut inputs: Vec<INPUT> = Vec::with_capacity(held.len() * 2 + 2);
    for &m in held {
        inputs.push(vk_tap_key_event(m, true));
    }
    inputs.push(vk_tap_key_event(vk, false));
    inputs.push(vk_tap_key_event(vk, true));
    for &m in held.iter().rev() {
        inputs.push(vk_tap_key_event(m, false));
    }
    inputs
}

unsafe fn send_vk_tap(vk: u16) {
    // 当前按下的左右修饰键（Shift / Ctrl / Alt）。只释放真实按下的那几颗，注入完按原顺序按回，
    // 避免 OS 的修饰键状态与用户物理按键脱节（否则接着按 Shift+符号 会失效）。
    let modifiers: [u16; 6] = [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5];
    let held: Vec<u16> = modifiers
        .iter()
        .copied()
        .filter(|&m| (GetAsyncKeyState(m as i32) as u16 & 0x8000) != 0)
        .collect();
    let inputs = build_vk_tap_inputs(vk, &held);
    SendInput(
        inputs.len() as u32,
        inputs.as_ptr(),
        std::mem::size_of::<INPUT>() as i32,
    );
}

/// 跨进程模块与 `ACTIVE_TIP_COUNT` 符号地址缓存：
/// `pid -> (mod_base_addr, active_tip_rva, has_our_tsf_dll, cached_at_ms)`
/// 所有涉及 `CreateToolhelp32Snapshot(TH32CS_SNAPMODULE)` 的模块枚举均在独立后台线程异步执行，
/// 彻底杜绝目标进程正持有 PEB LoaderLock（如睡眠唤醒、正在加载大型 DLL 或挂起）时阻塞本输入法 UI 主线程与键盘钩子（AppHangB1）！
static MOD_CACHE: Mutex<Option<std::collections::HashMap<u32, (usize, u32, Option<bool>, u64)>>> =
    Mutex::new(None);

fn enqueue_process_inspection(pid: u32) {
    if pid == 0 {
        return;
    }
    static INSPECT_TX: std::sync::OnceLock<std::sync::mpsc::SyncSender<u32>> =
        std::sync::OnceLock::new();
    let tx = INSPECT_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<u32>(64);
        std::thread::spawn(move || {
            while let Ok(target_pid) = rx.recv() {
                let now = mono_ms();
                let recently_checked = MOD_CACHE
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().and_then(|m| m.get(&target_pid).copied()))
                    .is_some_and(|(base, rva, _, at)| {
                        if base != 0 && rva != 0 {
                            now.saturating_sub(at) < 5_000
                        } else {
                            now.saturating_sub(at) < 1_000
                        }
                    });
                if !recently_checked {
                    unsafe {
                        inspect_process_tsf_module_blocking(target_pid);
                    }
                }
            }
        });
        tx
    });
    let _ = tx.try_send(pid);
}

/// 在后台工作线程中枚举 `pid` 的模块并解析 `ime_tsf_win.dll` 基址与 `ACTIVE_TIP_COUNT` RVA（绝不在 UI 主线程调用）
unsafe fn inspect_process_tsf_module_blocking(pid: u32) -> Option<(usize, u32)> {
    if pid == 0 {
        return None;
    }
    #[repr(C)]
    struct MODULEENTRY32W {
        dw_size: u32,
        th32_module_id: u32,
        th32_process_id: u32,
        glblcnt_usage: u32,
        proccnt_usage: u32,
        mod_base_addr: *mut u8,
        mod_base_size: u32,
        h_module: isize,
        sz_module: [u16; 256],
        sz_exe_path: [u16; 260],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> isize;
        fn Module32FirstW(h: isize, me: *mut MODULEENTRY32W) -> i32;
        fn Module32NextW(h: isize, me: *mut MODULEENTRY32W) -> i32;
    }
    const TH32CS_SNAPMODULE: u32 = 0x8;
    const TH32CS_SNAPMODULE32: u32 = 0x10;
    const PROCESS_VM_READ: u32 = 0x0010;
    const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    let now = mono_ms();
    let snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid);
    if snap == -1 || snap == 0 {
        if let Ok(mut g) = MOD_CACHE.lock() {
            let m = g.get_or_insert_with(std::collections::HashMap::new);
            if m.len() > 256 {
                m.clear();
            }
            m.insert(pid, (0, 0, None, now));
        }
        return None;
    }
    let mut me: MODULEENTRY32W = std::mem::zeroed();
    me.dw_size = std::mem::size_of::<MODULEENTRY32W>() as u32;
    let mut found_base: usize = 0;
    let mut ok = Module32FirstW(snap, &mut me);
    while ok != 0 {
        let len = me
            .sz_module
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(me.sz_module.len());
        let name = String::from_utf16_lossy(&me.sz_module[..len]).to_ascii_lowercase();
        if name.starts_with("ime_tsf_win") {
            found_base = me.mod_base_addr as usize;
            break;
        }
        ok = Module32NextW(snap, &mut me);
    }
    CloseHandle(snap);

    if found_base == 0 {
        if let Ok(mut g) = MOD_CACHE.lock() {
            let m = g.get_or_insert_with(std::collections::HashMap::new);
            if m.len() > 256 {
                m.clear();
            }
            m.insert(pid, (0, 0, Some(false), now));
        }
        return None;
    }

    let mut h_proc = OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid);
    if h_proc == 0 {
        h_proc = OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    }
    let mut resolved_rva = 0u32;
    if h_proc != 0 {
        if let Some(rva) = resolve_active_tip_rva_in_process(h_proc, found_base) {
            resolved_rva = rva;
        }
        CloseHandle(h_proc);
    }
    if let Ok(mut g) = MOD_CACHE.lock() {
        let m = g.get_or_insert_with(std::collections::HashMap::new);
        if m.len() > 256 {
            m.clear();
        }
        m.insert(pid, (found_base, resolved_rva, Some(true), now));
    }
    (resolved_rva != 0).then_some((found_base, resolved_rva))
}

/// 检查进程是否已加载本输入法的 TSF 组件（`ime_tsf_win.dll` / `ime_tsf_win_x86.dll`）。
/// 非阻塞查询：直接读取 `MOD_CACHE`，未命中或过期时异步投递给后台检测线程，绝不阻塞 UI 主线程。
unsafe fn process_has_our_tsf_dll(pid: u32) -> Option<bool> {
    if pid == 0 {
        return None;
    }
    let now = mono_ms();
    let cached = MOD_CACHE
        .try_lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.get(&pid).copied()));
    if let Some((_base, _rva, has_dll, cached_at)) = cached {
        if has_dll != Some(true) && now.saturating_sub(cached_at) >= 1500 {
            enqueue_process_inspection(pid);
        }
        return has_dll;
    }
    enqueue_process_inspection(pid);
    None
}

/// 在目标进程内的 `ime_tsf_win.dll` / `ime_tsf_win_x86.dll` PE 导出表中定位 `ACTIVE_TIP_COUNT` 的 RVA：
/// 1) 优先查找新版 DLL 直接导出的符号 `"RUST_AI_IME_ACTIVE_TIP_COUNT"`；
/// 2) 兼容已驻留内存的旧版 x64 DLL：解析导出函数 `"DllCanUnloadNow"` 首条指令 `8B 0D <disp32>` 计算 `DLL_REF_COUNT` RVA，并加上 16 字节偏移定位 `ACTIVE_TIP_COUNT`。
unsafe fn resolve_active_tip_rva_in_process(h_proc: isize, base: usize) -> Option<u32> {
    let mut dos = [0u8; 0x40];
    let mut br = 0usize;
    if ReadProcessMemory(h_proc, base as *const u8, dos.as_mut_ptr(), dos.len(), &mut br) == 0
        || br < 0x40
    {
        return None;
    }
    if u16::from_le_bytes([dos[0], dos[1]]) != 0x5A4D {
        return None;
    }
    let e_lfanew = u32::from_le_bytes([dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F]]) as usize;
    if e_lfanew == 0 || e_lfanew > 0x1000 {
        return None;
    }
    let mut nt = [0u8; 0x120];
    if ReadProcessMemory(
        h_proc,
        (base + e_lfanew) as *const u8,
        nt.as_mut_ptr(),
        nt.len(),
        &mut br,
    ) == 0
        || br < 0x100
    {
        return None;
    }
    if &nt[0..4] != b"PE\0\0" {
        return None;
    }
    let opt_off = 24usize;
    let magic = u16::from_le_bytes([nt[opt_off], nt[opt_off + 1]]);
    let exp_dir_off = match magic {
        0x20B => opt_off + 112, // PE32+ (64-bit)
        0x10B => opt_off + 96,  // PE32 (32-bit)
        _ => return None,
    };
    let exp_rva = u32::from_le_bytes([
        nt[exp_dir_off],
        nt[exp_dir_off + 1],
        nt[exp_dir_off + 2],
        nt[exp_dir_off + 3],
    ]) as usize;
    if exp_rva == 0 {
        return None;
    }
    let mut exp = [0u8; 40];
    if ReadProcessMemory(
        h_proc,
        (base + exp_rva) as *const u8,
        exp.as_mut_ptr(),
        exp.len(),
        &mut br,
    ) == 0
        || br < 40
    {
        return None;
    }
    let num_names = u32::from_le_bytes([exp[24], exp[25], exp[26], exp[27]]) as usize;
    let addr_funcs = u32::from_le_bytes([exp[28], exp[29], exp[30], exp[31]]) as usize;
    let addr_names = u32::from_le_bytes([exp[32], exp[33], exp[34], exp[35]]) as usize;
    let addr_ords = u32::from_le_bytes([exp[36], exp[37], exp[38], exp[39]]) as usize;
    if num_names == 0 || num_names > 256 {
        return None;
    }
    let mut dll_can_unload_rva: u32 = 0;
    for i in 0..num_names {
        let mut name_rva_buf = [0u8; 4];
        if ReadProcessMemory(
            h_proc,
            (base + addr_names + i * 4) as *const u8,
            name_rva_buf.as_mut_ptr(),
            4,
            &mut br,
        ) == 0
            || br < 4
        {
            continue;
        }
        let name_rva = u32::from_le_bytes(name_rva_buf) as usize;
        let mut ord_buf = [0u8; 2];
        if ReadProcessMemory(
            h_proc,
            (base + addr_ords + i * 2) as *const u8,
            ord_buf.as_mut_ptr(),
            2,
            &mut br,
        ) == 0
            || br < 2
        {
            continue;
        }
        let ord = u16::from_le_bytes(ord_buf) as usize;
        let mut sym_rva_buf = [0u8; 4];
        if ReadProcessMemory(
            h_proc,
            (base + addr_funcs + ord * 4) as *const u8,
            sym_rva_buf.as_mut_ptr(),
            4,
            &mut br,
        ) == 0
            || br < 4
        {
            continue;
        }
        let sym_rva = u32::from_le_bytes(sym_rva_buf);
        let mut s_buf = [0u8; 48];
        if ReadProcessMemory(
            h_proc,
            (base + name_rva) as *const u8,
            s_buf.as_mut_ptr(),
            s_buf.len(),
            &mut br,
        ) == 0
            || br == 0
        {
            continue;
        }
        let slen = s_buf.iter().position(|&b| b == 0).unwrap_or(br);
        let sym_name = &s_buf[..slen];
        if sym_name == b"RUST_AI_IME_ACTIVE_TIP_COUNT" {
            return Some(sym_rva);
        }
        if sym_name == b"DllCanUnloadNow" {
            dll_can_unload_rva = sym_rva;
        }
    }
    if magic == 0x20B && dll_can_unload_rva != 0 {
        let mut code = [0u8; 16];
        if ReadProcessMemory(
            h_proc,
            (base + dll_can_unload_rva as usize) as *const u8,
            code.as_mut_ptr(),
            code.len(),
            &mut br,
        ) != 0
            && br >= 6
            && code[0] == 0x8B
            && (code[1] == 0x0D || code[1] == 0x05)
        {
            let disp = i32::from_le_bytes([code[2], code[3], code[4], code[5]]) as i64;
            let ref_rva = (dll_can_unload_rva as i64 + 6 + disp) as u32;
            return Some(ref_rva + 16);
        }
    }
    None
}

/// 直接读取指定进程内 `ime_tsf_win.dll` 的 `ACTIVE_TIP_COUNT`（`> 0` 表示本输入法在该进程处于激活态，`0` 表示已停用）。
/// 对 `SearchHost.exe` 等 AppContainer 受限进程同样支持微秒级直读，且未命中缓存时仅投递后台异步解析，绝不在 UI 主线程调用 `CreateToolhelp32Snapshot`。
unsafe fn query_process_active_tip_count(pid: u32) -> Option<i32> {
    if pid == 0 {
        return None;
    }
    let now = mono_ms();
    let cached = MOD_CACHE
        .try_lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.get(&pid).copied()));

    const PROCESS_VM_READ: u32 = 0x0010;
    const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    if let Some((base, rva, _has_dll, cached_at)) = cached {
        if base == 0 || rva == 0 {
            if now.saturating_sub(cached_at) >= 1200 {
                enqueue_process_inspection(pid);
            }
            return None;
        }
        let mut h_proc = OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid);
        if h_proc == 0 {
            h_proc = OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        }
        if h_proc != 0 {
            let mut val_buf = [0u8; 4];
            let mut br = 0usize;
            let ok = ReadProcessMemory(
                h_proc,
                (base + rva as usize) as *const u8,
                val_buf.as_mut_ptr(),
                4,
                &mut br,
            );
            CloseHandle(h_proc);
            if ok != 0 && br == 4 {
                return Some(i32::from_le_bytes(val_buf));
            }
        }
        if let Ok(mut g) = MOD_CACHE.try_lock() {
            if let Some(m) = g.as_mut() {
                m.remove(&pid);
            }
        }
        enqueue_process_inspection(pid);
        return None;
    }

    enqueue_process_inspection(pid);
    None
}

/// 服务启动时在后台线程探测当前会话中已加载 `ime_tsf_win.dll` 的宿主进程（如前台进程、`SearchHost.exe`、`explorer.exe`）
/// 是否存在处于激活态的 TIP，以准确初始化 `LAST_TIP_EVENT_ACTIVE`。
unsafe fn detect_initial_tip_active() {
    std::thread::spawn(|| unsafe {
        #[repr(C)]
        struct PROCESSENTRY32W {
            dw_size: u32,
            cnt_usage: u32,
            th32_process_id: u32,
            th32_default_heap_id: usize,
            th32_module_id: u32,
            cnt_threads: u32,
            th32_parent_process_id: u32,
            pc_pri_class_base: i32,
            dw_flags: u32,
            sz_exe_file: [u16; 260],
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> isize;
            fn Process32FirstW(h: isize, pe: *mut PROCESSENTRY32W) -> i32;
            fn Process32NextW(h: isize, pe: *mut PROCESSENTRY32W) -> i32;
        }
        let fg = GetForegroundWindow();
        if fg != 0 {
            let mut fg_pid: u32 = 0;
            GetWindowThreadProcessId(fg, &mut fg_pid);
            if fg_pid != 0 && fg_pid != std::process::id() {
                let _ = inspect_process_tsf_module_blocking(fg_pid);
                if let Some(cnt) = query_process_active_tip_count(fg_pid) {
                    LAST_TRACKED_APP_PID.store(fg_pid, Ordering::Relaxed);
                    LAST_TIP_EVENT_ACTIVE.store(cnt > 0, Ordering::Relaxed);
                    if cnt > 0 {
                        return;
                    }
                }
            }
        }
        let snap = CreateToolhelp32Snapshot(0x2 /* TH32CS_SNAPPROCESS */, 0);
        if snap == -1 || snap == 0 {
            return;
        }
        let mut pe: PROCESSENTRY32W = std::mem::zeroed();
        pe.dw_size = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut saw_any_loaded = false;
        let mut saw_any_active = false;
        let mut ok = Process32FirstW(snap, &mut pe);
        while ok != 0 {
            let len = pe
                .sz_exe_file
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(pe.sz_exe_file.len());
            let exe = String::from_utf16_lossy(&pe.sz_exe_file[..len]).to_ascii_lowercase();
            if matches!(
                exe.as_str(),
                "searchhost.exe"
                    | "explorer.exe"
                    | "msedge.exe"
                    | "chrome.exe"
                    | "notepad.exe"
                    | "code.exe"
                    | "antigravity.exe"
                    | "wechat.exe"
            ) {
                let _ = inspect_process_tsf_module_blocking(pe.th32_process_id);
                if let Some(cnt) = query_process_active_tip_count(pe.th32_process_id) {
                    saw_any_loaded = true;
                    if cnt > 0 {
                        saw_any_active = true;
                        LAST_TRACKED_APP_PID.store(pe.th32_process_id, Ordering::Relaxed);
                        break;
                    }
                }
            }
            ok = Process32NextW(snap, &mut pe);
        }
        CloseHandle(snap);
        if saw_any_active {
            LAST_TIP_EVENT_ACTIVE.store(true, Ordering::Relaxed);
        } else if saw_any_loaded {
            LAST_TIP_EVENT_ACTIVE.store(false, Ordering::Relaxed);
        }
    });
}

/// 获取当前焦点窗口的可执行文件名（如 `notepad.exe`, `Code.exe`, `WeChat.exe`），带 (HWND, PID) 短时缓存
unsafe fn get_foreground_exe_name() -> String {
    let hwnd = GetForegroundWindow();
    if hwnd == 0 {
        return String::new();
    }
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == 0 {
        return String::new();
    }
    static FG_EXE_CACHE: Mutex<(isize, u32, String, u64)> = Mutex::new((0, 0, String::new(), 0));
    let now = mono_ms();
    if let Ok(g) = FG_EXE_CACHE.try_lock() {
        if g.0 == hwnd && g.1 == pid && now.saturating_sub(g.3) < 800 && !g.2.is_empty() {
            return g.2.clone();
        }
    }
    let h_proc = OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
    if h_proc == 0 {
        return String::new();
    }
    let mut buf = [0u16; 512];
    let mut size = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(h_proc, 0, buf.as_mut_ptr(), &mut size);
    CloseHandle(h_proc);
    if ok == 0 || size == 0 {
        return String::new();
    }
    let full_path = String::from_utf16_lossy(&buf[..size as usize]);
    let exe_name = full_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_string();
    if let Ok(mut g) = FG_EXE_CACHE.try_lock() {
        *g = (hwnd, pid, exe_name.clone(), now);
    }
    exe_name
}

/// 按 PID 查询可执行文件名（取不到时返回空串）。
unsafe fn exe_name_for_pid(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    let h_proc = OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
    if h_proc == 0 {
        return String::new();
    }
    let mut buf = [0u16; 512];
    let mut size = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(h_proc, 0, buf.as_mut_ptr(), &mut size);
    CloseHandle(h_proc);
    if ok == 0 || size == 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..size as usize])
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_string()
}

/// 当前焦点是否是 Win32 密码输入框（`ES_PASSWORD`）。是则输入法完全放行，不拦截、不记忆。
/// 注：浏览器/Electron 等自绘控件无法通过此方式识别。
unsafe fn focus_is_password_field() -> bool {
    let hwnd_fg = GetForegroundWindow();
    if hwnd_fg == 0 {
        return false;
    }
    let mut pid: u32 = 0;
    let tid = GetWindowThreadProcessId(hwnd_fg, &mut pid);
    if tid == 0 {
        return false;
    }
    let mut gti: GUITHREADINFO = std::mem::zeroed();
    gti.cb_size = std::mem::size_of::<GUITHREADINFO>() as u32;
    if GetGUIThreadInfo(tid, &mut gti) == 0 || gti.hwnd_focus == 0 {
        return false;
    }
    const GWL_STYLE: i32 = -16;
    const ES_PASSWORD: i32 = 0x0020;
    (GetWindowLongW(gti.hwnd_focus, GWL_STYLE) & ES_PASSWORD) != 0
}

/// 当用户在 Win11 开始菜单 (`StartMenuExperienceHost.exe`) 未点击搜索框就直接敲击字母键时，
/// 注入 `Win + S` 使系统立即无缝切换到 `SearchHost.exe` 搜索输入框，同时保留首字母在拼音预编辑串中
unsafe fn activate_windows_search_box_from_start_menu() {
    let inputs = [
        INPUT {
            input_type: 1,
            _pad0: 0,
            w_vk: 0x5B, // VK_LWIN
            w_scan: 0,
            dw_flags: 0,
            time: 0,
            _pad1: 0,
            dw_extra_info: 0,
            _pad_union: 0,
        },
        INPUT {
            input_type: 1,
            _pad0: 0,
            w_vk: 0x53, // 'S'
            w_scan: 0,
            dw_flags: 0,
            time: 0,
            _pad1: 0,
            dw_extra_info: 0,
            _pad_union: 0,
        },
        INPUT {
            input_type: 1,
            _pad0: 0,
            w_vk: 0x53, // 'S'
            w_scan: 0,
            dw_flags: 0x0002, // KEYEVENTF_KEYUP
            time: 0,
            _pad1: 0,
            dw_extra_info: 0,
            _pad_union: 0,
        },
        INPUT {
            input_type: 1,
            _pad0: 0,
            w_vk: 0x5B, // VK_LWIN
            w_scan: 0,
            dw_flags: 0x0002, // KEYEVENTF_KEYUP
            time: 0,
            _pad1: 0,
            dw_extra_info: 0,
            _pad_union: 0,
        },
    ];
    SendInput(
        inputs.len() as u32,
        inputs.as_ptr(),
        std::mem::size_of::<INPUT>() as i32,
    );
}

/// 诊断用：设置 RUST_AI_IME_DEBUG_CARET=1 时把 TSF 上报的光标坐标写入 %TEMP%\ime_caret_debug.log
#[allow(dead_code)]
fn debug_log_caret(msg: &str) {
    if std::env::var_os("RUST_AI_IME_DEBUG_CARET").is_none() {
        return;
    }
    if let Some(tmp) = std::env::var_os("TEMP") {
        let path = std::path::PathBuf::from(tmp).join("ime_caret_debug.log");
        // 诊断日志封顶 4MB：每键 8~10 次 open/append 的同步 I/O 叠上大文件会拖慢按键响应，
        // 超时后表现为字母漏进宿主文档；开启诊断也不应把正常打字拖垮。
        if std::fs::metadata(&path).map(|m| m.len() > 4 * 1024 * 1024).unwrap_or(false) {
            return;
        }
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() % 100000)
                .unwrap_or(0);
            let _ = writeln!(f, "[{}] {}", ts, msg);
        }
    }
}

/// 探测当前焦点窗口的输入插入符坐标（若目标应用未暴露 Win32 Caret 则回退至鼠标附近安全位置）
unsafe fn resolve_caret_screen_pos(default_pos: (i32, i32)) -> (i32, i32) {
    let hwnd_fg = GetForegroundWindow();
    let fg_exe = get_foreground_exe_name();

    // 先在所有宿主上试一次 Win32 插入符。壳层宿主以前被直接跳过，直接落到
    // 下面的「顶部居中」兜底，结果候选栏永远出现在屏幕顶部（实测 (558,8)，
    // y 恰好等于 wa.top + 8）。很多壳层宿主其实是有 hwnd_caret 的，值得先问一次。
    if hwnd_fg != 0 {
        let mut pid: u32 = 0;
        let tid = GetWindowThreadProcessId(hwnd_fg, &mut pid);
        if tid != 0 {
            let mut gti: GUITHREADINFO = std::mem::zeroed();
            gti.cb_size = std::mem::size_of::<GUITHREADINFO>() as u32;
            if GetGUIThreadInfo(tid, &mut gti) != 0 && gti.hwnd_caret != 0 {
                if gti.rc_caret.right > 0 || gti.rc_caret.bottom > 0 {
                    let mut pt = POINT {
                        x: gti.rc_caret.left,
                        y: gti.rc_caret.bottom,
                    };
                    if ClientToScreen(gti.hwnd_caret, &mut pt) != 0 && pt.x > 5 && pt.y > 5 {
                        return clamp_to_work_area(pt.x, pt.y + 8, CAND_W, CAND_H);
                    }
                }
            }
        }
    }

    if hwnd_fg != 0 && is_shell_appcontainer_host(&fg_exe) {
        // Win11 的开始菜单 (`StartMenuExperienceHost.exe`) 与搜索 (`SearchHost.exe`) 跑在 DWM 的
        // Immersive 带（`ZBID_IMMERSIVE_MODE`）里，**高于所有普通 topmost 窗口**。
        // 这意味着只要候选窗和面板区域重叠，无论 `SetWindowPos(HWND_TOPMOST)` 怎么设都一定被盖住 ——
        // 唯一可行的办法是让窗口避开面板。
        //
        // 旧实现在这里直接返回「屏幕顶部居中」，那是按「面板占满下半屏」的假设写的；
        // 实际上 Win11 搜索框本身就是一个贴着屏幕上沿的小窗口，把候选栏放到屏幕顶部
        // 等于放到搜索框上方老远，用户看到的就是「候选栏飘在屏幕顶部」。
        // 现在优先贴住这个窗口的下沿：窗口不高（就是个输入框）时放它下面，
        // 窗口是整屏面板时才退回顶部居中。
        let mut wr: RECT = std::mem::zeroed();
        let has_wr = GetWindowRect(hwnd_fg, &mut wr) != 0
            && wr.right > wr.left
            && wr.bottom > wr.top;
        debug_log_caret(&format!(
            "resolve shell rect hwnd={} rect=({},{},{},{}) has={}",
            hwnd_fg, wr.left, wr.top, wr.right, wr.bottom, has_wr
        ));
        let wa = get_work_area();
        if has_wr {
            // 1) 有缓存且面板没挪过 → 直接用上次量到的真实锚点。
            //    这是最准的，搜索框在面板里的相对位置不会变。
            if let Ok(cache) = SHELL_ANCHOR_CACHE.lock() {
                if let Some((cached_exe, cached_rect, cx, cy)) = cache.as_ref() {
                    let same_exe = cached_exe.eq_ignore_ascii_case(&fg_exe);
                    let same_rect = (cached_rect[0] - wr.left).abs() <= 8
                        && (cached_rect[1] - wr.top).abs() <= 8
                        && (cached_rect[2] - wr.right).abs() <= 8
                        && (cached_rect[3] - wr.bottom).abs() <= 8;
                    if same_exe && same_rect && *cx > 0 && *cy > 0 {
                        debug_log_caret(&format!(
                            "resolve shell cached anchor ({},{}) exe={}",
                            cx, cy, fg_exe
                        ));
                        return clamp_to_work_area(*cx, *cy, CAND_W, CAND_H);
                    }
                }
            }
            // 2) 没有缓存：贴着面板上沿往下一点（搜索框大致位置）。
            //    旧的「屏幕顶部居中」实测把候选栏甩到搜索框右上方，已废弃。
            let x = wr.left + 24;
            let y = wr.top + SHELL_SEARCHBOX_TOP_OFFSET;
            debug_log_caret(&format!(
                "resolve shell guess ({},{}) rect=({},{},{},{})",
                x, y, wr.left, wr.top, wr.right, wr.bottom
            ));
            return clamp_to_work_area(x, y, CAND_W, CAND_H);
        }
        let x = wa.left + ((wa.right - wa.left) - CAND_W) / 2;
        return clamp_to_work_area(x, wa.top + 8, CAND_W, CAND_H);
    }

    // Win32 插入符已在函数开头统一试过，这里直接进入鼠标位置兜底。
    let mut m_pt = POINT { x: 0, y: 0 };
    if GetCursorPos(&mut m_pt) != 0 && m_pt.x > 5 && m_pt.y > 5 {
        return clamp_to_work_area(m_pt.x - 60, m_pt.y + 28, CAND_W, CAND_H);
    }

    clamp_to_work_area(default_pos.0, default_pos.1, CAND_W, CAND_H)
}

/// 单 Delete 删除候选栏高亮候选的个人记忆。
///
/// **为什么不用 Shift+Delete**：按下 Shift 会让 `shift_tap_armed` 置位，抬起时走「单击 Shift
/// 切换中英 / 上屏编码」的逻辑 —— 这个组合在 Windows 上根本到不了删除分支，用户看到的是
/// 拼音先被上屏了。而单 Delete 在「光标停在编码末尾」时原本就是空转（右侧没有字母可删，
/// 结果只是重发一次视图），正好拿来做删词。
///
/// 边界：
/// - 光标在编码中间（用户按过 ← 移光标）→ 返回 false，保持删字母的老行为
/// - 高亮在「整句」行、或当前没有候选 → 返回 false，什么都不做（那不是可删的词）
/// - 系统词库自带的词没有个人记忆可删 → 响一声，别让用户以为按键失灵
///
/// 返回 true 表示按键已被消费，调用方必须吃掉这次 Delete。
fn try_delete_candidate_memory(
    st: &mut GlobalImeState,
    vk: u32,
    shift: bool,
    ctrl: bool,
    alt: bool,
) -> bool {
    // Shift+Delete 在文本编辑里是「剪切」，不能抢
    if vk != 0x2E || shift || ctrl || alt {
        return false;
    }
    if !st.session.is_composing() || st.session.cursor_pos < st.session.input_buffer.len() {
        return false;
    }
    if st.session.full_sentence_selected || st.session.current_candidates.is_empty() {
        return false;
    }
    let idx = st.session.selected_candidate_index;
    let (removed, _) = st.session.forget_visible_candidate(idx);
    if !removed {
        // 系统词库自带的词没有个人记忆可删：响一下，别让用户以为按键失灵
        unsafe { MessageBeep(0x0000_0030) };
    }
    true
}

/// 上下文感知中文标点解析（数字小数 `3.14`、时间 `12:00`、主机端口 `localhost:8080`、
/// 文件路径 `C://Users//` / `src/main.rs`、URL 查询串与括号引号自动配对）
fn resolve_smart_punct(
    vk: u32,
    shift: bool,
    composing: bool,
    chinese_punct_mode: bool,
    context_before: &str,
) -> Option<&'static str> {
    let ascii = win32_vk_to_punct_ascii(vk, shift, composing)?;
    Some(smart_chinese_punctuation(ascii, chinese_punct_mode, context_before))
}

/// 最近一次计算出的候选框热区（由 `sync_ui_windows` 计算，`WM_PAINT` 与鼠标命中测试共用）
static CAND_LAYOUT: Mutex<Vec<CandHotspot>> = Mutex::new(Vec::new());

/// 预编辑区光标落在哪个音节、光标左侧有多少字符。
///
/// 这份数据同时供服务浮窗 `build_cand_view` 和进程内候选窗（`TsfCandidateOverlay`
/// 的 `preedit_caret_chars`）使用，避免两边各算一套导致左右方向键改拼音时
/// 「服务浮窗有光标、宿主内候选窗没有光标」。
fn overlay_preedit_caret_chars(vm: &CandidateWindowViewModel) -> Vec<Option<usize>> {
    let total_syls = vm.syllable_spans.len();
    if total_syls == 0 {
        return Vec::new();
    }
    let caret_syl_idx = vm
        .active_syllable_index
        .filter(|&i| {
            vm.syllable_spans
                .get(i)
                .is_some_and(|s| vm.cursor_byte_pos >= s.start && vm.cursor_byte_pos <= s.end)
        })
        .or_else(|| {
            if vm.cursor_byte_pos == 0 {
                Some(0)
            } else {
                vm.syllable_spans
                    .iter()
                    .position(|s| vm.cursor_byte_pos <= s.end)
                    .or_else(|| total_syls.checked_sub(1))
            }
        });
    vm.syllable_spans
        .iter()
        .enumerate()
        .map(|(idx, syl)| {
            if caret_syl_idx != Some(idx) {
                return None;
            }
            let text = syl.code_key.as_str();
            let rel = vm.cursor_byte_pos.saturating_sub(syl.start).min(text.len());
            let prefix = if text.is_char_boundary(rel) {
                &text[..rel]
            } else {
                text
            };
            Some(prefix.chars().count())
        })
        .collect()
}

/// 哪些音节已被手动锁定（与 `preedit_spans` 同下标）。
fn overlay_preedit_pinned(st: &GlobalImeState, vm: &CandidateWindowViewModel) -> Vec<bool> {
    vm.syllable_spans
        .iter()
        .map(|syl| {
            st.session
                .pinned_segments
                .iter()
                .any(|(&s, &(e, _))| syl.start >= s && syl.end <= e)
        })
        .collect()
}

/// 当前应展示整句面板的词块组下标（选中候选，为空退回首选）。
fn nova_panel_cand_idx(vm: &CandidateWindowViewModel) -> Option<usize> {
    if vm
        .candidate_blocks
        .get(vm.selected_candidate_index)
        .is_some_and(|b| !b.is_empty())
    {
        Some(vm.selected_candidate_index)
    } else if vm.candidate_blocks.first().is_some_and(|b| !b.is_empty()) {
        Some(0)
    } else {
        None
    }
}

/// 从音节按键串算出整句面板的字母行、光标字符位置，以及每个词块的按键字符区间。
fn nova_panel_geometry(
    vm: &CandidateWindowViewModel,
    preedit_mode: PreeditMode,
    shuangpin: ShuangpinScheme,
) -> (String, usize, Vec<usize>, Vec<(usize, usize)>) {
    // 双拼下 `code_key` / `pinyin` 都是展开后的全拼；只有「原始按键」模式才需要从
    // `raw_input` 按 span 区间切出用户实际敲的键（如 `dj vl`），否则整句面板字母行
    // 会无视设置一直显示全拼。全拼与 T9 保持原行为（T9 的 `code_key` 是拼音字母）。
    let show_raw_keys = shuangpin != ShuangpinScheme::None && preedit_mode == PreeditMode::RawKeys;
    let mut letters = String::new();
    let mut syllable_key_lens: Vec<usize> = Vec::with_capacity(vm.syllable_spans.len());
    for span in &vm.syllable_spans {
        // 只取原始按键字母：`code_key` 可能带分隔符 `'`（或个别候选按词拼接），
        // 分隔符若混进字母行会让每格宽度、音节起点和词块按键区间整体错位。
        let piece = if show_raw_keys {
            span.display_text_in(&vm.raw_input, false).to_string()
        } else {
            span.code_key.clone()
        };
        let key: String = piece.chars().filter(|c| c.is_ascii_alphabetic()).collect();
        let n = key.chars().count();
        letters.push_str(&key);
        syllable_key_lens.push(n);
    }
    let cursor_char = vm
        .syllable_spans
        .iter()
        .enumerate()
        .find(|(i, s)| vm.cursor_byte_pos <= s.end || *i + 1 == vm.syllable_spans.len())
        .map(|(i, s)| {
            let base = syllable_key_lens.iter().take(i).sum::<usize>();
            let span_len = s.end.saturating_sub(s.start).max(1);
            let rel = vm.cursor_byte_pos.saturating_sub(s.start).min(span_len);
            let key_len = syllable_key_lens.get(i).copied().unwrap_or(0);
            base + (rel * key_len / span_len)
        })
        .unwrap_or(letters.chars().count());
    let key_ranges = nova_panel_cand_idx(vm)
        .map(|ci| {
            vm.candidate_blocks[ci]
                .iter()
                .map(|b| map_word_range_to_keys(&syllable_key_lens, b.start, b.end))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    (letters, cursor_char, syllable_key_lens, key_ranges)
}

/// 从视图模型构建星语整句面板（独立显示模式）。
/// 仅当选中的候选带 Nova 词块时返回 `Some`；否则 `None`，候选栏走原来的普通列表。
fn build_nova_panel_from_vm(
    vm: &CandidateWindowViewModel,
    focus_range: Option<(usize, usize)>,
    preedit_mode: PreeditMode,
    shuangpin: ShuangpinScheme,
) -> Option<ime_tsf_win::cand_ui::NovaPanelView> {
    let ci = nova_panel_cand_idx(vm)?;
    let blocks = vm.candidate_blocks.get(ci)?;
    let (letters, cursor_char, key_lens, key_ranges) =
        nova_panel_geometry(vm, preedit_mode, shuangpin);
    // 「整句样式 → 显示概率」关掉后，词块和备选格都不画 share，也不再为它留宽度/行高。
    let show_share = cand_theme().show_share;
    let inputs: Vec<NovaChipInput> = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let (ks, ke) = key_ranges.get(i).copied().unwrap_or((0, 0));
            let focused = focus_range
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
                    .map(|a| NovaAltInput {
                        text: a.text.clone(),
                        share: a.confidence,
                        from: a.from.unwrap_or(b.start),
                    })
                    .collect(),
            }
        })
        .collect();
    Some(build_nova_panel(&letters, cursor_char, &inputs, &key_lens))
}

/// 整句面板下数字键的处理结果。
enum NovaPanelDigitOutcome {
    /// 当前不是整句面板 / 没有词块：交回原有数字键流程。
    NotHandled,
    /// 已处理并吞掉数字键（选中备选或面板上没有这个编号），无文本上屏。
    Handled,
    /// 备选覆盖整段输入，直接上屏该备选。
    Commit(String),
}

/// 整句输入模式下按数字键：照搬星语 `nova_tree_keys.lua` 的 `find_choice` / `choose`，
/// 数字对应面板上显示的备选编号（按概率排序），而不是旧候选列表的同序号候选：
/// 备选覆盖整段输入时直接上屏，否则把它锁成该词块；面板上没有的编号直接吞掉。
fn apply_nova_panel_digit(st: &mut GlobalImeState, digit: usize) -> NovaPanelDigitOutcome {
    if st.persistent_cfg.candidate_mode != CandidateMode::Sentence {
        return NovaPanelDigitOutcome::NotHandled;
    }
    let vm = st.session.build_view_model();
    let focus_range = st.nova_alt_menu.as_ref().map(|m| (m.start, m.end));
    let app_cfg = &st.persistent_cfg.candidate_appearance;
    let Some(panel) = build_nova_panel_from_vm(
        &vm,
        focus_range,
        app_cfg.preedit_mode,
        st.persistent_cfg.shuangpin,
    ) else {
        return NovaPanelDigitOutcome::NotHandled;
    };
    let Some(chip_idx) = panel.choices_chip else {
        return NovaPanelDigitOutcome::Handled;
    };
    let Some(choice) = digit
        .checked_sub(1)
        .and_then(|i| panel.choices.get(i))
    else {
        return NovaPanelDigitOutcome::Handled;
    };
    let Some(cand_idx) = nova_panel_cand_idx(&vm) else {
        return NovaPanelDigitOutcome::Handled;
    };
    let Some(block) = vm
        .candidate_blocks
        .get(cand_idx)
        .and_then(|blocks| blocks.get(chip_idx))
    else {
        return NovaPanelDigitOutcome::Handled;
    };
    let text = choice.text.clone();
    let from = choice.from;
    match st
        .session
        .pick_nova_choice(cand_idx, block.start, block.end, from, &text)
    {
        KeyAction::EatAndCommit { committed_text, .. } => NovaPanelDigitOutcome::Commit(committed_text),
        _ => NovaPanelDigitOutcome::Handled,
    }
}

/// 把服务侧视图模型 + 会话状态填成共享渲染器的 `CandView`。
/// 布局与绘制都用它，保证服务浮窗和宿主内候选窗的样式来自同一份数据模型。
fn build_cand_view(
    st: &GlobalImeState,
    vm: &CandidateWindowViewModel,
    ghost: Option<&str>,
    hover: CandHitZone,
    vertical: bool,
) -> CandView {
    let app_cfg = &st.persistent_cfg.candidate_appearance;
    let appearance = overlay_appearance_from(
        app_cfg,
        vertical,
        st.persistent_cfg.candidate_mode,
    );
    let show_pinyin = app_cfg.preedit_mode == PreeditMode::Pinyin;

    let mut syllables = Vec::new();
    if app_cfg.show_preedit {
        let caret_chars = overlay_preedit_caret_chars(vm);
        let pinned = overlay_preedit_pinned(st, vm);
        for (idx, syl) in vm.syllable_spans.iter().enumerate() {
            let syl_text = syl.display_text_in(&vm.raw_input, show_pinyin);
            syllables.push(CandSyllable {
                text: syl_text.to_string(),
                active: vm.active_syllable_index == Some(idx),
                pinned: pinned.get(idx).copied().unwrap_or(false),
                hover: hover == CandHitZone::PinyinSyllable(idx),
                caret_chars: caret_chars.get(idx).copied().flatten(),
            });
        }
    }

    let sentence = if !vm.full_sentence_parts.is_empty() {
        Some(CandSentence {
            parts: vm.full_sentence_parts.clone(),
            selected: vm.full_sentence_selected,
            hover: hover == CandHitZone::CommitFullSentenceBtn,
            active_syllable: vm.active_syllable_index.is_some(),
        })
    } else {
        None
    };

    let candidates = vm
        .visible_candidates
        .iter()
        .enumerate()
        .map(|(idx, cand)| CandCandidate {
            num: idx as i32 + 1,
            text: cand.text.clone(),
            hint: cand.pronunciation_hint.clone(),
            selected: !vm.full_sentence_selected && idx == vm.selected_candidate_index,
            hover: hover == CandHitZone::CandidateRow(idx),
            ai: candidate_is_model_generated(&cand.tag),
            // 普通候选列表保持原样：词块只在独立的星语整句面板里着色。
            blocks: Vec::new(),
        })
        .collect();

    // 星语整句面板是独立的候选栏模式：只有设置里选了「整句输入模式」才接管候选窗；
    // 传统模式下整句面板永远不出现，原有候选列表保持原样。
    let focus_range = st
        .nova_alt_menu
        .as_ref()
        .map(|m| (m.start, m.end));
    let nova_panel = if st.persistent_cfg.candidate_mode == CandidateMode::Sentence {
        build_nova_panel_from_vm(
            vm,
            focus_range,
            app_cfg.preedit_mode,
            st.persistent_cfg.shuangpin,
        )
    } else {
        None
    };

    let alt = st.nova_alt_menu.as_ref().map(|menu| CandAltView {
        title: menu.title.clone(),
        items: menu
            .alts
            .iter()
            .map(|(text, share, _)| CandAltItem {
                text: text.clone(),
                share: *share,
            })
            .collect(),
    });

    let tool_hover = match hover {
        CandHitZone::PrevSyllableBtn => Some(SpotKind::PrevSyllable),
        CandHitZone::NextSyllableBtn => Some(SpotKind::NextSyllable),
        CandHitZone::ClearPinyinBtn => Some(SpotKind::ClearPinyin),
        _ => None,
    };

    CandView {
        appearance,
        syllables,
        sentence,
        candidates,
        ghost: ghost.map(|g| g.to_string()),
        ghost_hover: hover == CandHitZone::AcceptGhostBtn,
        alt,
        nova_panel,
        upward: st.cand_upward
            && st.persistent_cfg.candidate_mode == CandidateMode::Sentence,
        tool_hover,
        prev_enabled: vm.page_index > 0,
        next_enabled: (vm.page_index + 1) * vm.page_size.max(1) < vm.total_candidates,
        prev_hover: hover == CandHitZone::PrevPageBtn,
        next_hover: hover == CandHitZone::NextPageBtn,
    }
}

/// 用共享布局算法计算服务浮窗尺寸与热区。
/// 候选窗按 PER_MONITOR_AWARE_V2 创建、按物理像素渲染，因此这里用真实 DPI 比例和
/// 物理像素字体布局（与宿主内候选窗完全一致），避免 1x 位图被系统拉伸成马赛克。
unsafe fn layout_cand_view(view: &CandView) -> CandLayout {
    let cf = cand_fonts();
    let m = TextMeasurer::new();
    let wa = get_work_area();
    let s = cand_scale();
    let max_w = ((wa.right - wa.left) * s / 100) - cand_ui::px(24, s);
    cand_ui::layout_cand(view, s, max_w, &|kind, text| m.width(cf.font(kind), text))
}

/// 根据视图计算候选框尺寸与全部可点击热区。
unsafe fn compute_cand_layout(view: &CandView) -> (i32, i32, Vec<CandHotspot>) {
    let l = layout_cand_view(view);
    let to_zone = |k: SpotKind| -> CandHitZone {
        match k {
            SpotKind::PinyinSyllable(i) => CandHitZone::PinyinSyllable(i),
            SpotKind::PinyinEnd => CandHitZone::PinyinEndZone,
            SpotKind::PrevSyllable => CandHitZone::PrevSyllableBtn,
            SpotKind::NextSyllable => CandHitZone::NextSyllableBtn,
            SpotKind::ClearPinyin => CandHitZone::ClearPinyinBtn,
            SpotKind::Sentence => CandHitZone::CommitFullSentenceBtn,
            SpotKind::Candidate(i) => CandHitZone::CandidateRow(i),
            SpotKind::NovaBlock(c, b) => CandHitZone::NovaBlock(c, b),
            SpotKind::NovaLetter(i) => CandHitZone::NovaLetter(i),
            SpotKind::NovaChip(i) => CandHitZone::NovaChip(i),
            SpotKind::NovaChoice(i) => CandHitZone::NovaChoice(i),
            SpotKind::NovaAlt(i) if i != usize::MAX => CandHitZone::NovaAlt(i),
            // 备选列空白处也当作「关闭」处理。
            SpotKind::NovaAlt(_) => CandHitZone::None,
            SpotKind::PrevPage => CandHitZone::PrevPageBtn,
            SpotKind::NextPage => CandHitZone::NextPageBtn,
            SpotKind::AcceptGhost => CandHitZone::AcceptGhostBtn,
        }
    };
    let spots = l
        .spots
        .iter()
        .map(|sp| CandHotspot {
            rect: RECT {
                left: sp.rect.left,
                top: sp.rect.top,
                right: sp.rect.right,
                bottom: sp.rect.bottom,
            },
            zone: to_zone(sp.kind),
        })
        .collect();
    (l.w, l.h, spots)
}

/// 命中测试：落在热区外但仍在窗口内的空白区域均可用于拖动候选框
fn hit_test_cand(x: i32, y: i32) -> (CandHitZone, Option<RECT>) {
    if let Ok(spots) = CAND_LAYOUT.lock() {
        for sp in spots.iter() {
            if sp.rect.contains(x, y) {
                return (sp.zone, Some(sp.rect));
            }
        }
    }
    let (w, h) = cand_cur_size();
    if (0..w).contains(&x) && (0..h).contains(&y) {
        (CandHitZone::DragHeader, None)
    } else {
        (CandHitZone::None, None)
    }
}

// 状态栏布局（展开态，高 34）：[⋮⋮ 拖动] [中] [，。] [⚙ 设置] [📋 剪贴板/常用语] [✕ 退出(仅钩子模式)]
const S_GRIP_R: i32 = 20;
const S_LANG: (i32, i32) = (20, 56);
const S_PUNCT: (i32, i32) = (56, 92);
const S_SET: (i32, i32) = (92, 156);
const S_CLIP: (i32, i32) = (156, 192);
const S_EXIT: (i32, i32) = (192, 224);

fn hit_test_status(x: i32, y: i32) -> StatusHitZone {
    if STATUS_COLLAPSED.load(Ordering::Relaxed) {
        if (0..=STATUS_ORB_SIZE).contains(&x) && (0..=STATUS_ORB_SIZE).contains(&y) {
            return StatusHitZone::DragArea;
        }
        return StatusHitZone::None;
    }
    if !(0..=STATUS_H).contains(&y) || x < 0 || x > current_status_width() {
        return StatusHitZone::None;
    }
    let tsf_on = TSF_MODE_ACTIVE.load(Ordering::Relaxed);
    let inside = |r: (i32, i32)| x >= r.0 && x < r.1;
    if x < S_GRIP_R {
        StatusHitZone::DragArea
    } else if inside(S_LANG) {
        StatusHitZone::ToggleLangBtn
    } else if inside(S_PUNCT) {
        StatusHitZone::TogglePunctBtn
    } else if inside(S_SET) {
        StatusHitZone::OpenSettingsBtn
    } else if inside(S_CLIP) {
        StatusHitZone::ClipboardBtn
    } else if !tsf_on && inside(S_EXIT) {
        StatusHitZone::ExitBtn
    } else {
        StatusHitZone::DragArea
    }
}

/// 判断展开态状态栏是否紧贴当前显示器工作区的某条边：0 = 否，1 = 左，2 = 右，3 = 上
unsafe fn status_edge_side(pos: (i32, i32)) -> i32 {
    let w = current_status_width();
    let wa = get_work_area_for_point(pos.0 + w / 2, pos.1 + STATUS_H / 2);
    if pos.0 <= wa.left + 6 {
        1
    } else if pos.0 + w >= wa.right - 6 {
        2
    } else if pos.1 <= wa.top + 6 {
        3
    } else {
        0
    }
}

/// 若状态栏停在屏幕边缘，则启动「延时自动收缩」定时器；否则取消
unsafe fn arm_status_autohide(hwnd: isize, pos: (i32, i32)) {
    if hwnd == 0 {
        return;
    }
    if !STATUS_COLLAPSED.load(Ordering::Relaxed) && status_edge_side(pos) != 0 {
        SetTimer(hwnd, STATUS_AUTOHIDE_TIMER_ID, STATUS_AUTOHIDE_DELAY_MS, null());
    } else {
        KillTimer(hwnd, STATUS_AUTOHIDE_TIMER_ID);
    }
}

/// 收缩为贴边小方块，返回小方块位置
unsafe fn collapse_status_to_orb(pos: (i32, i32), side: i32) -> (i32, i32) {
    let w = current_status_width();
    let wa = get_work_area_for_point(pos.0 + w / 2, pos.1 + STATUS_H / 2);
    let orb = STATUS_ORB_SIZE;
    let y_mid = pos.1 + (STATUS_H - orb) / 2;
    let p = match side {
        1 => (wa.left + 2, y_mid),
        2 => (wa.right - orb - 2, y_mid),
        _ => (pos.0 + (w - orb) / 2, wa.top + 2),
    };
    STATUS_DOCK_SIDE.store(side, Ordering::Relaxed);
    STATUS_COLLAPSED.store(true, Ordering::Relaxed);
    clamp_to_work_area(p.0, p.1, orb, orb)
}

/// 从贴边小方块展开为完整状态栏（保持贴靠在原来那条边上），返回展开后的位置
unsafe fn expand_status_from_orb(orb_pos: (i32, i32)) -> (i32, i32) {
    let orb = STATUS_ORB_SIZE;
    let wa = get_work_area_for_point(orb_pos.0 + orb / 2, orb_pos.1 + orb / 2);
    let w = current_status_width();
    let y = orb_pos.1 - (STATUS_H - orb) / 2;
    let p = match STATUS_DOCK_SIDE.load(Ordering::Relaxed) {
        1 => (wa.left + 2, y),
        2 => (wa.right - w - 2, y),
        3 => (orb_pos.0 + orb / 2 - w / 2, wa.top + 2),
        _ => orb_pos,
    };
    STATUS_COLLAPSED.store(false, Ordering::Relaxed);
    STATUS_DOCK_SIDE.store(0, Ordering::Relaxed);
    clamp_to_work_area(p.0, p.1, w, STATUS_H)
}

static LAST_STATUS_BOUNDS: Mutex<(i32, i32, i32, i32)> = Mutex::new((0, 0, 0, 0));

/// 当前前台窗口 PID。用于在多宿主注册表里挑出「用户正在打字的那个」。
unsafe fn foreground_pid() -> u32 {
    let fg = GetForegroundWindow();
    if fg == 0 {
        return 0;
    }
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(fg, &mut pid);
    pid
}

/// 从注册表里选出当前应使用的进程内候选窗：
/// 1. 前台进程自己的注册优先；
/// 2. 否则用最近注册且 HWND 仍有效的那个；
/// 3. 都失效则清空，让服务浮窗接管。
unsafe fn select_inproc_registration() {
    let fg_pid = foreground_pid();
    let mut chosen: Option<(u32, isize)> = None;
    if let Ok(mut regs) = INPROC_REGS.lock() {
        regs.retain(|(_, hwnd, _)| *hwnd != 0 && IsWindow(*hwnd) != 0);
        if let Some((pid, hwnd, _)) = regs.iter().rev().find(|(pid, _, _)| *pid == fg_pid) {
            chosen = Some((*pid, *hwnd));
        } else if let Some((pid, hwnd, _)) = regs.last() {
            chosen = Some((*pid, *hwnd));
        }
        if regs.len() > 16 {
            let drop_n = regs.len() - 16;
            regs.drain(0..drop_n);
        }
    }
    match chosen {
        Some((pid, hwnd)) => {
            INPROC_CAND_PID.store(pid, Ordering::Relaxed);
            INPROC_CAND_HWND.store(hwnd, Ordering::Relaxed);
        }
        None => {
            INPROC_CAND_PID.store(0, Ordering::Relaxed);
            INPROC_CAND_HWND.store(0, Ordering::Relaxed);
        }
    }
}

unsafe fn sync_ui_windows() {
    select_inproc_registration();
    let mut show_cand = false;
    let mut sentence_panel = false;
    let mut cand_pos = (0, 0);
    let mut cand_size = cand_cur_size();
    let mut status_pos = (0, 0);
    let mut hwnd_cand = 0;
    let mut hwnd_status = 0;
    let fullscreen = is_foreground_fullscreen_app();

    if let Ok(mut guard) = GLOBAL_STATE.lock() {
        if let Some(st) = guard.as_mut() {
            // 全屏 / 无边框游戏下保持悬浮状态栏隐藏，但绝不清空正在输入中的拼音，
            // 当玩家在游戏内打开聊天框打字时正常显示候选窗
            show_cand = !st.session.input_buffer.is_empty()
                || (!fullscreen && st.session.pending_ghost_text.is_some());
            if show_cand {
                let vm = st.session.build_view_model();
                let ghost = if st.session.input_buffer.is_empty() {
                    st.session.pending_ghost_text.clone()
                } else {
                    None
                };
                let vertical =
                    st.persistent_cfg.candidate_layout == CandidateLayout::Vertical;
                let view = build_cand_view(st, &vm, ghost.as_deref(), CandHitZone::None, vertical);
                sentence_panel = view.nova_panel.is_some();
                let (mut w, mut h, mut spots) = compute_cand_layout(&view);
                // 整句面板高度随内容变化：用真实的新尺寸重新判定上下方向与位置，
                // 否则屏幕底部会沿用上一键的旧高度继续向下生长而被截断。
                if sentence_panel {
                    if let Some((ax, ay)) = st.last_caret {
                        let (mut lw, mut lh) = cand_phys_size_to_logical(w, h);
                        let (_px, _py, upward) = candidate_window_pos_ex(ax, ay, lw, lh, true);
                        if upward != st.cand_upward {
                            st.cand_upward = upward;
                            let view2 = build_cand_view(
                                st,
                                &vm,
                                ghost.as_deref(),
                                CandHitZone::None,
                                vertical,
                            );
                            let (w2, h2, spots2) = compute_cand_layout(&view2);
                            w = w2;
                            h = h2;
                            spots = spots2;
                            let l2 = cand_phys_size_to_logical(w, h);
                            lw = l2.0;
                            lh = l2.1;
                        }
                        let (px2, py2, _) = candidate_window_pos_ex(ax, ay, lw, lh, true);
                        st.cand_pos = (px2, py2);
                    }
                }
                if let Ok(mut g) = CAND_LAYOUT.lock() {
                    *g = spots;
                }
                CAND_CUR_W.store(w, Ordering::Relaxed);
                CAND_CUR_H.store(h, Ordering::Relaxed);
                cand_size = (w, h);
            }
            let (sw, sh) = current_status_size();
            st.status_pos = clamp_to_work_area(st.status_pos.0, st.status_pos.1, sw, sh);
            let (cand_lw, cand_lh) = cand_phys_size_to_logical(cand_size.0, cand_size.1);
            st.cand_pos =
                clamp_to_work_area(st.cand_pos.0, st.cand_pos.1, cand_lw, cand_lh);
            cand_pos = st.cand_pos;
            status_pos = st.status_pos;
            hwnd_cand = st.hwnd_cand;
            hwnd_status = st.hwnd_status;
        }
    }

    if hwnd_status != 0 {
        let want_status = !fullscreen && status_bar_should_show();
        if want_status {
            let (sw, sh) = current_status_size();
            let next_bounds = (status_pos.0, status_pos.1, sw, sh);
            let bounds_changed = LAST_STATUS_BOUNDS
                .lock()
                .map(|mut g| {
                    if *g != next_bounds {
                        *g = next_bounds;
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(true);
            // 仅当位置或尺寸真正变化时才调用 SetWindowPos，避免切换中/英时频繁置顶刷新打断全屏画面
            if bounds_changed {
                SetWindowPos(
                    hwnd_status,
                    HWND_TOPMOST,
                    status_pos.0,
                    status_pos.1,
                    sw,
                    sh,
                    SWP_NOACTIVATE,
                );
            }
            if IsWindowVisible(hwnd_status) == 0 {
                ShowWindow(hwnd_status, SW_SHOWNOACTIVATE);
            }
            InvalidateRect(hwnd_status, null(), 0);
        } else if IsWindowVisible(hwnd_status) != 0 {
            ShowWindow(hwnd_status, SW_HIDE);
        }
    }
    let inproc_hwnd = INPROC_CAND_HWND.load(Ordering::Relaxed);
    // 注册过且窗口仍有效就抑制服务浮窗：进程内窗口创建后先隐藏、收到首个候选
    // 才显示，若再用 IsWindowVisible 判定，第一帧会双显（服务浮窗 + 宿主窗口），
    // 两个位置不同时用户看到的正是「候选栏偏移」。
    let inproc_ui_active = inproc_hwnd != 0 && IsWindow(inproc_hwnd) != 0;
    debug_log_caret(&format!(
        "sync cand show={} inproc={} hwnd={} visible={} pos=({},{}) size=({},{})",
        show_cand,
        inproc_ui_active,
        inproc_hwnd,
        if inproc_hwnd != 0 { IsWindowVisible(inproc_hwnd) } else { 0 },
        cand_pos.0,
        cand_pos.1,
        cand_size.0,
        cand_size.1
    ));
    if hwnd_cand != 0 {
        if show_cand && !inproc_ui_active {
            // 候选窗是 DPI 感知窗口：位置换算成物理像素，尺寸本身就是物理像素。
            let (cand_phys_x, cand_phys_y) = cand_logical_to_physical(cand_pos.0, cand_pos.1);
            SetWindowPos(
                hwnd_cand,
                HWND_TOPMOST,
                cand_phys_x,
                cand_phys_y,
                cand_size.0,
                cand_size.1,
                SWP_NOACTIVATE,
            );
            CAND_LAYERED.store(sentence_panel, Ordering::Relaxed);
            if sentence_panel {
                // 整句面板：透明分层窗，外框/底色由逐像素 alpha 决定，不需要窗口区域裁剪；
                // 同时去掉 DWM 给顶层窗口画的圆角描边（否则透明面板外会多出一圈浅灰边框）。
                cand_ui::set_window_layered(hwnd_cand, true);
                cand_ui::set_window_plain_frame(hwnd_cand, true, UI_BORDER());
                SetWindowRgn(hwnd_cand, 0, 1);
            } else {
                cand_ui::set_window_layered(hwnd_cand, false);
                cand_ui::set_window_plain_frame(hwnd_cand, false, UI_BORDER());
                apply_cand_window_style(hwnd_cand, &cand_app());
            }
            ShowWindow(hwnd_cand, SW_SHOWNOACTIVATE);
            InvalidateRect(hwnd_cand, null(), 0);
        } else if IsWindowVisible(hwnd_cand) != 0 {
            // 宿主进程内已有 TSF 候选窗：本进程的 topmost 浮窗必须隐藏，避免双显，
            // 也避免在 Immersive 宿主里被面板挡住半个窗口。
            ShowWindow(hwnd_cand, SW_HIDE);
        }
    }
    if inproc_ui_active {
        push_overlay_to_inproc_ui();
    }
}

/// 把候选栏外观套到候选窗上：不透明度用分层窗口，自定义圆角用窗口区域。
///
/// 圆角为 0 时沿用 Windows 11 的 DWM 圆角（边缘有抗锯齿），大于 0 时改用
/// `SetWindowRgn` 的圆角矩形区域（边缘是硬边，但半径可以自己定）。
unsafe fn apply_cand_window_style(hwnd: isize, app: &CandidateAppearance) {
    if hwnd == 0 {
        return;
    }
    // 整句面板是逐像素 alpha 分层窗：不能调用 SetLayeredWindowAttributes/SetWindowRgn，
    // 否则会把 UpdateLayeredWindow 的透明通道冲掉、或把面板裁成整块矩形。
    if CAND_LAYERED.load(Ordering::Relaxed) {
        return;
    }
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    if app.opacity < 100 {
        let alpha = (app.opacity as u32 * 255 / 100) as u8;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED);
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
    } else if ex & WS_EX_LAYERED != 0 {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !WS_EX_LAYERED);
    }

    if app.corner_radius <= 0 {
        // 交回系统圆角
        let mut r = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        GetWindowRect(hwnd, &mut r);
        let _ = r;
        SetWindowRgn(hwnd, 0, 1);
        return;
    }
    let (w, h) = cand_cur_size();
    let d = cand_ui::px(app.corner_radius, cand_scale()) * 2;
    let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, d, d);
    if rgn != 0 {
        SetWindowRgn(hwnd, rgn, 1);
    }
}

/// 处理来自 `ime_tsf_win.dll` (Windows TSF 原生 COM 客户端) 的 IPC 请求
unsafe fn handle_tsf_ipc_request(req: TsfIpcRequest) -> (TsfIpcResponse, bool) {
    if req.op == "poll_commit" {
        let mut resp = TsfIpcResponse::default();
        if let Ok(mut q) = PENDING_ELEVATED_COMMITS.lock() {
            if !q.is_empty() {
                resp.commit_text = q.drain(..).collect::<String>();
            }
        }
        return (resp, false);
    }
    if req.op == "quit" {
        std::process::exit(0);
    }
    if req.op == "open_settings" {
        let hwnd_st = GLOBAL_STATE
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|st| st.hwnd_status))
            .unwrap_or(0);
        if hwnd_st != 0 {
            PostMessageW(hwnd_st, WM_APP_OPEN_SETTINGS, 0, 0);
        }
        return (TsfIpcResponse::default(), false);
    }
    // 除 deactivate 外，任何来自 DLL 的请求都说明本输入法正在该进程中使用
    // （全屏游戏在正常游玩时会通过 ImmAssociateContext(NULL) 或 GUID_COMPARTMENT_KEYBOARD_DISABLED 禁用 TSF，
    // 只有真正打开聊天输入框时 DLL 才会通过 IPC 上报按键，因此不再按全屏窗口一刀切拦截 TSF 按键）
    note_tip_state(req.pid, req.op != "deactivate");
    // 放行由 SendInput(KEYEVENTF_UNICODE) 注入的 VK_PACKET (0xE7) 事件（兼容已加载旧版 DLL 的进程）
    if req.vk == 0xE7
        || (req.vk == 0 && matches!(req.op.as_str(), "test_key_down" | "key_down" | "key_up"))
    {
        return (TsfIpcResponse::default(), false);
    }

    let caps_on = (GetKeyState(0x14) & 0x0001) != 0;
    let caller_elevated = is_process_elevated(req.pid);
    let caller_fullscreen = is_foreground_fullscreen_app();
    // 只有当前前景窗口所属进程的请求才允许触发「换宿主清空组合」：
    // 否则旧窗口迟到的 deactivate/activate 会翻转 last_fg_exe，下一键把前景正在打的中文组合清掉（候选栏被关）。
    let fg_hwnd_for_pid = GetForegroundWindow();
    let mut fg_pid_for_pid: u32 = 0;
    if fg_hwnd_for_pid != 0 {
        GetWindowThreadProcessId(fg_hwnd_for_pid, &mut fg_pid_for_pid);
    }
    let caller_is_foreground = fg_pid_for_pid == 0 || fg_pid_for_pid == req.pid;

    let mut resp = TsfIpcResponse::default();
    let mut need_ui_sync = false;

    if let Ok(mut guard) = GLOBAL_STATE.lock() {
        if let Some(st) = guard.as_mut() {
            st.tsf_mode_active = true;
            TSF_MODE_ACTIVE.store(true, Ordering::Relaxed);

            if caller_is_foreground && !req.exe_name.is_empty() && req.exe_name != st.last_fg_exe {
                st.last_fg_exe = req.exe_name.clone();
                st.session.on_foreground_process_changed(&req.exe_name);
                st.punct_context.clear();
                // 换了宿主进程：上一份组合不能跟着进入新输入框。
                cancel_composition_state(st);
                reset_candidate_anchor(st);
                INPROC_ANCHOR_VALID.store(false, Ordering::Relaxed);
                need_ui_sync = true;
            }

            match req.op.as_str() {
                "activate" => {
                    resp.eaten = true;
                    need_ui_sync = true;
                }
                "deactivate" => {
                    // 只允许当前组合所属宿主取消组合：其它后台进程/旧窗口的 deactivate
                    // 若误清全局状态，会把前景正在打的候选栏直接关掉。
                    let owner = COMPOSITION_OWNER_PID.load(Ordering::Relaxed);
                    if owner == 0 || owner == req.pid {
                        cancel_composition_state(st);
                        reset_candidate_anchor(st);
                        INPROC_ANCHOR_VALID.store(false, Ordering::Relaxed);
                        st.punct_context.clear();
                        COMPOSITION_OWNER_PID.store(0, Ordering::Relaxed);
                    }
                    resp.eaten = false;
                    need_ui_sync = true;
                }
                "test_key_down" => {
                    let vk = req.vk;
                    if matches!(vk, 0x10 | 0xA0 | 0xA1) {
                        st.shift_tap_armed = true;
                        resp.eaten = false;
                    } else {
                        st.shift_tap_armed = false;
                        if req.ctrl && !req.alt && vk == 0x20 {
                            resp.eaten = true;
                        } else if req.alt || (req.ctrl && !matches!(vk, 0x25 | 0x27)) {
                            resp.eaten = false;
                        } else if st.session.english_passthrough_mode || caps_on {
                            resp.eaten = false;
                        } else if st.session.input_buffer.is_empty() {
                            if (0x41..=0x5A).contains(&vk) && !req.ctrl {
                                resp.eaten = true;
                            } else if vk == 0x09 && st.session.pending_ghost_text.is_some() {
                                resp.eaten = true;
                            } else if st.use_chinese_punct_now()
                                && win32_vk_to_punct_ascii(vk, req.shift, false).is_some()
                            {
                                resp.eaten = true;
                            } else {
                                resp.eaten = false;
                            }
                        } else if win32_vk_to_punct_ascii(vk, req.shift, true).is_some() {
                            resp.eaten = true;
                        } else {
                            let vkey = VirtualKey::from_win32_vk_ex(vk, req.shift, req.ctrl);
                            resp.eaten = !matches!(vkey, VirtualKey::Other(_));
                        }
                        if !resp.eaten {
                            st.record_passthrough_vk(vk, req.shift, req.ctrl, req.alt, caps_on);
                        }
                    }
                }
                // 单独按 Shift 不是输入：不能走 from_win32_vk_ex（0x10 → VirtualKey::Shift），
                // 否则拼写中按下 Shift 就会立刻提交原码并切成英文，Shift+Tab 组合键无法使用。
                // 中英切换统一由 key_up 的「单击 Shift」判定（短按且期间没有其它按键）负责；
                // 旧版 DLL 仍会把 Shift 的 key_down 发过来，这里一并拦掉。
                "key_down" if matches!(req.vk, 0x10 | 0xA0 | 0xA1) => {
                    st.shift_tap_armed = false;
                    resp.eaten = false;
                }
                "key_down" => {
                    let vk = req.vk;
                    st.shift_tap_armed = false;

                    // 用 DLL 在宿主进程内读到的光标前文本刷新 AI 整句打分的上文。
                    // 每次 key_down 都刷新：切换输入框 / 删除文字后能及时跟上，避免用陈旧上文。
                    // 密码框不读文本（DLL 侧已跳过上报），这里保持会话自身历史即可。
                    if !req.text_before.is_empty() {
                        st.session.set_context_before_cursor(&req.text_before);
                    } else {
                        // 宿主确实读到空文档（如清空后的输入框）：清掉旧上文，回落到会话自身历史。
                        st.session.clear_context_before_cursor();
                    }

                    let (caret_x, caret_y) = tsf_point_to_service_coords(req.caret_x, req.caret_y);
                    let caret_valid = is_plausible_tsf_caret_point(caret_x, caret_y);
                    debug_log_caret(&format!(
                        "key_down vk={:#04x} exe={} raw=({},{}) mapped=({},{}) valid={} buf_len={} old_pos=({},{})",
                        vk, req.exe_name, req.caret_x, req.caret_y, caret_x, caret_y, caret_valid,
                        st.session.input_buffer.len(), st.cand_pos.0, st.cand_pos.1
                    ));
                    if caret_valid {
                        st.last_caret = Some((caret_x, caret_y));
                        let (cand_w, cand_h) = cand_logical_size();
                        let sentence_mode =
                            st.persistent_cfg.candidate_mode == CandidateMode::Sentence;
                        let (px, py, upward) = candidate_window_pos_ex(
                            caret_x, caret_y, cand_w, cand_h, sentence_mode,
                        );
                        st.cand_pos = (px, py);
                        st.cand_upward = upward;
                    } else {
                        // TSF 坐标越界：旧逻辑会 clamp 到右下角并一直粘住。
                        // 改为基于真实 Win32 插入符/鼠标位置重新探测；兜底放在当前工作区底部中间。
                        debug_log_caret("  -> reject TSF caret (outside all monitors), re-resolve");
                        let wa = get_work_area_for_point(st.cand_pos.0, st.cand_pos.1);
                        let fallback_default = (
                            (wa.left + wa.right - CAND_W) / 2,
                            (wa.bottom - CAND_H - 64).max(wa.top + 12),
                        );
                        st.cand_pos = resolve_caret_screen_pos(fallback_default);
                    }
                    debug_log_caret(&format!("  -> cand_pos=({},{})", st.cand_pos.0, st.cand_pos.1));

                    // 星语快速替换列打开时，数字键直接选备选，Esc 收起。
                    let mut alt_handled = false;
                    if st.nova_alt_menu.is_some() {
                        if vk == 0x1B {
                            st.nova_alt_menu = None;
                            resp.eaten = true;
                            need_ui_sync = true;
                            alt_handled = true;
                        } else if (0x31..=0x39).contains(&vk) {
                            let idx = (vk - 0x31) as usize;
                            if let Some(menu) = st.nova_alt_menu.take() {
                                if let Some((text, _, from)) = menu.alts.get(idx).cloned() {
                                    if let KeyAction::EatAndCommit { committed_text, .. } = st
                                        .session
                                        .pick_nova_choice(menu.visible_idx, menu.start, menu.end, from, &text)
                                    {
                                        st.record_committed_text(&committed_text);
                                        resp.commit_text = committed_text;
                                    }
                                }
                            }
                            resp.eaten = true;
                            need_ui_sync = true;
                            alt_handled = true;
                        } else {
                            // 继续输入其它键时自动收起备选列，再按正常输入流程处理。
                            st.nova_alt_menu = None;
                            need_ui_sync = true;
                        }
                    }

                    // 整句输入模式：数字键按整句面板显示的备选编号选择（星语 find_choice / choose 语义），
                    // 备选覆盖整段输入时直接上屏；否则只固定该词块。不能再走旧候选列表的同序号上屏。
                    let mut digit_handled = false;
                    if !alt_handled
                        && !req.ctrl
                        && !req.alt
                        && !req.shift
                        && !st.session.input_buffer.is_empty()
                        && (0x31..=0x39).contains(&vk)
                        && st.persistent_cfg.candidate_mode == CandidateMode::Sentence
                    {
                        match apply_nova_panel_digit(st, (vk - 0x30) as usize) {
                            NovaPanelDigitOutcome::NotHandled => {}
                            NovaPanelDigitOutcome::Handled => {
                                resp.eaten = true;
                                need_ui_sync = true;
                                digit_handled = true;
                            }
                            NovaPanelDigitOutcome::Commit(text) => {
                                st.record_committed_text(&text);
                                resp.commit_text = text;
                                resp.eaten = true;
                                need_ui_sync = true;
                                digit_handled = true;
                            }
                        }
                    }

                    // 单 Delete：忘掉当前高亮候选的个人记忆（微软拼音 / 搜狗 / QQ 都是这个习惯）。
                    // 只删个人记忆，系统词库里的词删不掉；删到后按新词库重排，候选随响应推回宿主。
                    // 光标在编码中间时这里返回 false，继续往下走正常的删字母逻辑。
                    if digit_handled {
                        // 整句面板数字键已处理
                    } else if !alt_handled && try_delete_candidate_memory(st, vk, req.shift, req.ctrl, req.alt) {
                        resp.eaten = true;
                        need_ui_sync = true;
                    } else if req.ctrl && !req.alt && vk == 0x20 {
                        st.session.english_passthrough_mode = !st.session.english_passthrough_mode;
                        st.session.input_buffer.clear();
                        st.session.current_candidates.clear();
                        resp.eaten = true;
                        need_ui_sync = true;
                    } else if !st.session.english_passthrough_mode && !caps_on {
                        if st.session.input_buffer.is_empty() {
                            if (0x41..=0x5A).contains(&vk) && !req.ctrl {
                                // Shift 上档的大写字母也进候选栏（引擎对含大写区间不建中文拼音边，
                                // 只出英文候选）；Caps Lock 仍走上面的直通分支。
                                let ch = if req.shift {
                                    (b'A' + (vk as u8 - 0x41)) as char
                                } else {
                                    (b'a' + (vk as u8 - 0x41)) as char
                                };
                                let _ = st.session.process_key(VirtualKey::Char(ch));
                                resp.eaten = true;
                                need_ui_sync = true;
                            } else if vk == 0x09 && st.session.pending_ghost_text.is_some() {
                                if let KeyAction::EatAndCommit { committed_text, .. } =
                                    st.session.process_key(VirtualKey::Tab)
                                {
                                    st.record_committed_text(&committed_text);
                                    resp.commit_text = committed_text;
                                    resp.eaten = true;
                                    need_ui_sync = true;
                                }
                            } else if st.use_chinese_punct_now() {
                                st.sync_punct_context_after_mouse();
                                if let Some(punct) = resolve_smart_punct(
                                    vk,
                                    req.shift,
                                    false,
                                    true,
                                    st.punct_context.as_str(),
                                ) {
                                    let key = win32_vk_to_punct_ascii(vk, req.shift, false)
                                        .unwrap_or('\0');
                                    let after = if req.text_after.is_empty() {
                                        None
                                    } else {
                                        Some(req.text_after.as_str())
                                    };
                                    let outcome = decide_paired_for_key(
                                        st,
                                        key,
                                        punct,
                                        &req.selected_text,
                                        after,
                                    );
                                    st.session.pending_ghost_text = None;
                                    if !outcome.caret_move_only {
                                        st.punct_context.push_text(punct);
                                    }
                                    resp.commit_text = outcome.text;
                                    resp.caret_delta = outcome.caret_delta;
                                    resp.caret_move_only = outcome.caret_move_only;
                                    resp.eaten = true;
                                    need_ui_sync = true;
                                }
                            }
                        } else if win32_vk_to_punct_ascii(vk, req.shift, true).is_some() {
                            if let KeyAction::EatAndCommit { committed_text, .. } =
                                st.session.commit_full_sentence()
                            {
                                st.record_committed_text(&committed_text);
                                let out_punct = resolve_smart_punct(
                                    vk,
                                    req.shift,
                                    true,
                                    st.use_chinese_punct_now(),
                                    st.punct_context.as_str(),
                                )
                                .unwrap_or("");
                                st.punct_context.push_text(out_punct);
                                resp.commit_text = format!("{}{}", committed_text, out_punct);
                                resp.eaten = true;
                                need_ui_sync = true;
                            }
                        } else {
                            let vkey = VirtualKey::from_win32_vk_ex(vk, req.shift, req.ctrl);
                            match st.session.process_key(vkey) {
                                KeyAction::EatAndUpdateUi(_) => {
                                    resp.eaten = true;
                                    need_ui_sync = true;
                                }
                                KeyAction::EatAndCommit { committed_text, .. } => {
                                    st.record_committed_text(&committed_text);
                                    resp.commit_text = committed_text;
                                    resp.eaten = true;
                                    need_ui_sync = true;
                                }
                                KeyAction::PassThrough => {
                                    resp.eaten = false;
                                }
                            }
                        }
                    }
                    if !resp.eaten {
                        st.record_passthrough_vk(vk, req.shift, req.ctrl, req.alt, caps_on);
                    }
                    // 记录/清除当前组合的宿主 PID，供焦点丢失取消时过滤其它进程。
                    if st.session.input_buffer.is_empty() {
                        COMPOSITION_OWNER_PID.store(0, Ordering::Relaxed);
                    } else {
                        COMPOSITION_OWNER_PID.store(req.pid, Ordering::Relaxed);
                    }
                }
                "key_up" => {
                    // TSF DLL 与全局键盘钩子双重保障单击 Shift 切换中英文，使用时间戳去重防止重复切换
                    if matches!(req.vk, 0x10 | 0xA0 | 0xA1) && take_valid_shift_tap() {
                        TSF_SHIFT_ARMED_AT_MS.store(0, Ordering::Relaxed);
                        let now = mono_ms();
                        let last = LAST_SHIFT_TOGGLED_AT_MS.load(Ordering::Relaxed);
                        if now.saturating_sub(last) > 250 {
                            LAST_SHIFT_TOGGLED_AT_MS.store(now, Ordering::Relaxed);
                            st.shift_tap_armed = false;
                            let act = st.session.process_key(VirtualKey::Shift);
                            if let KeyAction::EatAndCommit { committed_text, .. } = act {
                                st.record_committed_text(&committed_text);
                                resp.commit_text = committed_text;
                            }
                            resp.eaten = false;
                            need_ui_sync = true;
                        }
                    }
                }
                "quit" => {
                    std::process::exit(0);
                }
                _ => {}
            }

            // 上屏路由策略：
            // 1. 全屏 / 无边框游戏（如守望先锋）：保留 resp.commit_text 并置 `use_tsf_commit = true`，
            //    由游戏进程内的 ime_tsf_win.dll 通过标准 TSF 组合会话 (`StartComposition` -> `SetText` -> `EndComposition`)
            //    原生上屏（CUAS 转译为 WM_IME_COMPOSITION，不受反作弊屏蔽 SendInput 影响，失败时自动进程内回退）；
            // 2. 管理员高权限窗口（如 Taskmgr.exe）：保留 resp.commit_text 交由高权限进程内 DLL 上屏以绕过 UIPI；
            // 3. 常规桌面窗口：排入主线程队列，通过 SendInput(KEYEVENTF_UNICODE) 注入目标窗口。
            // 照抄星语：把当前候选随响应回传给宿主进程内的 TSF DLL，让它自己画候选窗。
            // 跨进程 topmost 浮窗在 Win11 Immersive 层（开始菜单/搜索）永远压不过宿主面板。
            if resp.commit_text.is_empty() && st.session.is_composing() {
                // 旧版 DLL 驻留的宿主进程：不回传 overlay，旧窗口会隐藏，
                // 候选由服务自己的浮窗绘制（新代码，透明整句面板）。
                let stale_inproc = STALE_INPROC_PIDS
                    .lock()
                    .map(|pids| pids.contains(&req.pid))
                    .unwrap_or(false);
                if stale_inproc {
                    need_ui_sync = true;
                    // 跳过下面的 overlay 组装
                } else {
                let vm = st.session.build_view_model();
                let app = &st.persistent_cfg.candidate_appearance;
                let vertical = st.persistent_cfg.candidate_layout == CandidateLayout::Vertical;
                let appearance = overlay_appearance_from(
                    app,
                    vertical,
                    st.persistent_cfg.candidate_mode,
                );
                let preedit_spans = overlay_preedit_spans(&vm, app);
                let sentence_parts = overlay_sentence_parts(&vm);
                let sentence_selected = vm.full_sentence_selected;
                let candidate_hints = overlay_candidate_hints(&vm);
                let candidate_ai = overlay_candidate_ai(&vm);
                let candidate_blocks = overlay_candidate_blocks(&vm);
                let (has_prev_page, has_next_page) = overlay_page_flags(&vm);
                let preedit_caret_chars = overlay_preedit_caret_chars(&vm);
                let preedit_pinned = overlay_preedit_pinned(st, &vm);
                let (nova_letters, nova_cursor, nova_syllable_lens, nova_key_ranges) =
                    nova_panel_geometry(&vm, app.preedit_mode, st.persistent_cfg.shuangpin);
                let nova_focus_range = st.nova_alt_menu.as_ref().map(|m| (m.start, m.end));
                resp.overlay = Some(TsfCandidateOverlay {
                    visible: true,
                    preedit: vm.preedit_text,
                    candidates: vm
                        .visible_candidates
                        .iter()
                        .map(|c| c.text.clone())
                        .collect(),
                    selected: vm.selected_candidate_index,
                    sentence: vm.composed_full_sentence,
                    candidate_start: 0,
                    appearance,
                    preedit_spans,
                    preedit_caret_chars,
                    preedit_pinned,
                    sentence_parts,
                    sentence_selected,
                    candidate_hints,
                    candidate_ai,
                    candidate_blocks,
                    has_prev_page,
                    has_next_page,
                    sentence_active_syllable: vm.active_syllable_index.is_some(),
                    nova_letters,
                    nova_cursor,
                    nova_key_ranges,
                    nova_syllable_lens,
                    nova_focus_range,
                });
                need_ui_sync = true;
                }
            }

            if !resp.commit_text.is_empty() {
                // 上屏后组合已结束：异步回收 tree_lm 前缀节点（同 iOS ime-ffi::finish）。
                // 非阻塞，不拖慢按键线程；避免跨句累积触发中途 truncate / append 失败。
                if !st.session.is_composing() {
                    if let Some(nova) = st.session.nova.as_ref() {
                        nova.reset_tree_async();
                    }
                }
                if caller_fullscreen {
                    resp.use_tsf_commit = true;
                } else if !caller_elevated {
                    let txt = std::mem::take(&mut resp.commit_text);
                    let delta = resp.caret_delta;
                    // 光标位移随文本一起入队：常规桌面窗口不走 TSF 提交，DLL 侧看不到 commit_text，
                    // 若不把 caret_delta 带过去，成对符号补全后光标会停在右半之后而不是两半中间。
                    resp.caret_delta = 0;
                    st.pending_tsf_commits.push((txt, delta));
                    need_ui_sync = true;
                }
            }
        }
    }

    (resp, need_ui_sync)
}

/// 启动本地回环 TSF IPC 服务端线程 (`127.0.0.1:18435`)，接收来自 `ime_tsf_win.dll` 的 TSF 原生按键与光标事件
fn spawn_tsf_ipc_server(hwnd_cand: isize) {
    std::thread::spawn(move || {
        let Ok(listener) = TcpListener::bind(("127.0.0.1", TSF_IPC_PORT)) else {
            return;
        };
        for stream in listener.incoming().flatten() {
            // 每个连接独立线程处理：`poll_commit` 每 55ms 轮询一次，若和按键共用单线程
            // 循环，一个慢请求（或 80ms 读超时）就会把后续按键排到 150ms 超时之外。
            let _ = stream.set_nodelay(true);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
            std::thread::spawn(move || {
                let Ok(mut writer) = stream.try_clone() else {
                    return;
                };
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                let mut notify_ui = false;
                if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
                    if let Ok(req) = serde_json::from_str::<TsfIpcRequest>(line.trim()) {
                        let (resp, need_sync) = unsafe { handle_tsf_ipc_request(req) };
                        notify_ui = need_sync;
                        if let Ok(mut out) = serde_json::to_string(&resp) {
                            out.push('\n');
                            let _ = writer.write_all(out.as_bytes());
                            let _ = writer.flush();
                        }
                    }
                }
                drop(writer);
                drop(reader);
                if notify_ui && hwnd_cand != 0 {
                    unsafe {
                        PostMessageW(hwnd_cand, WM_APP_TSF_SYNC, 0, 0);
                    }
                }
            });
        }
    });
}

/// 全局低级键盘钩子回调：当处于免管理员钩子模式时拦截按键；若已切换为 TSF 正式输入法模式则自动让位放行
unsafe extern "system" fn low_level_keyboard_proc(
    n_code: i32,
    w_param: usize,
    l_param: isize,
) -> isize {
    if n_code < 0 || l_param == 0 {
        return CallNextHookEx(0, n_code, w_param, l_param);
    }
    let kb = &*(l_param as *const KBDLLHOOKSTRUCT);
    // 放行由本输入法 SendInput 注入的 Unicode 字符事件；
    // 在 TSF 正式模式下对常规桌面应用自动让位，但对受 AppContainer 网络隔离的 SearchHost / StartMenuExperienceHost 直接接管按键
    if (kb.flags & LLKHF_INJECTED) != 0 {
        return CallNextHookEx(0, n_code, w_param, l_param);
    }
    let fullscreen = is_foreground_fullscreen_app();
    let fg_exe = get_foreground_exe_name();
    // 无论是否全屏，始终在低级键盘钩子中更新物理按键的 Shift 单击判定状态机（仅操作原子量，零 UI / SetWindowPos 开销），
    // 确保 TSF 的 OnTestKeyUp 与全屏游戏聊天框内单击 Shift 都能准确生效。
    {
        let m = w_param as u32;
        let is_down = matches!(m, 0x0100 | 0x0104); // WM_KEYDOWN / WM_SYSKEYDOWN
        let is_up = matches!(m, 0x0101 | 0x0105); // WM_KEYUP / WM_SYSKEYUP
        if is_down || is_up {
            track_shift_tap(kb.vk_code, is_down);
        }
        if is_up && matches!(kb.vk_code, 0x10 | 0xA0 | 0xA1) {
            let fg_hwnd = GetForegroundWindow();
            let mut fg_pid: u32 = 0;
            if fg_hwnd != 0 {
                GetWindowThreadProcessId(fg_hwnd, &mut fg_pid);
            }
            let composing = GLOBAL_STATE
                .try_lock()
                .ok()
                .and_then(|g| g.as_ref().map(|st| !st.session.input_buffer.is_empty()))
                .unwrap_or(false);
            // 非全屏：沿用常规激活判定；
            // 全屏 / 无边框游戏：仅当进程内 TSF 在本次按下时收到了「可用文本上下文」（如游戏已打开聊天框）
            // 的 Shift 通知或正在拼写中才允许切换，彻底避免游戏中按 Shift 放技能/冲刺误切中英文！
            // 注意：先判定 allow_toggle 再调用 take_valid_shift_tap()，避免在极速点击下提前消耗 VALID 标记。
            let allow_toggle = if fullscreen {
                TSF_MODE_ACTIVE.load(Ordering::Relaxed)
                    && (is_tsf_shift_armed_for_pid(fg_pid) || composing)
            } else {
                status_bar_should_show()
            };
            if allow_toggle
                && !fg_exe.to_ascii_lowercase().contains("ime-desktop-ui")
                && !fg_exe.contains("体验台")
                && take_valid_shift_tap()
            {
                TSF_SHIFT_ARMED_AT_MS.store(0, Ordering::Relaxed);
                let mut commit_on_shift_up: Option<String> = None;
                let mut did_toggle = false;
                if let Ok(mut guard) = GLOBAL_STATE.lock() {
                    if let Some(st) = guard.as_mut() {
                        let is_own_settings = st.hwnd_settings != 0 && fg_hwnd == st.hwnd_settings;
                        if !is_own_settings {
                            let now = mono_ms();
                            let last = LAST_SHIFT_TOGGLED_AT_MS.load(Ordering::Relaxed);
                            if now.saturating_sub(last) > 250 {
                                LAST_SHIFT_TOGGLED_AT_MS.store(now, Ordering::Relaxed);
                                st.shift_tap_armed = false;
                                let act = st.session.process_key(VirtualKey::Shift);
                                if let KeyAction::EatAndCommit { committed_text, .. } = act {
                                    commit_on_shift_up = Some(committed_text);
                                }
                                did_toggle = true;
                            }
                        }
                    }
                }
                if let Some(txt) = commit_on_shift_up {
                    send_unicode_text(&txt);
                }
                if did_toggle {
                    sync_ui_windows();
                }
            }
        }
    }
    // 剪贴板 / 常用语面板：Ctrl+Alt+V 切换，Esc 收起（放在 TSF / 全屏早退之前，保证任何场景都能调出）
    {
        let m = w_param as u32;
        let panel_hwnd = PANEL_HWND.load(Ordering::Relaxed);
        if panel_hwnd != 0 {
            let visible = IsWindowVisible(panel_hwnd) != 0;
            if m == WM_KEYDOWN {
                if visible && kb.vk_code == 0x1B {
                    // 面板内联编辑且面板在前台时放行 Esc：输入法组合中由输入法取消组合，
                    // 未组合时交给消息循环取消编辑；其它情况仍是一键收起面板。
                    let editing_foreground = GetForegroundWindow() == panel_hwnd
                        && PANEL_STATE
                            .lock()
                            .ok()
                            .map(|st| st.editing.is_some())
                            .unwrap_or(false);
                    if !editing_foreground {
                        PostMessageW(panel_hwnd, WM_APP_HIDE_PANEL, 0, 0);
                        return 1;
                    }
                }
                if kb.vk_code == 0x56 {
                    let ctrl = (GetAsyncKeyState(0x11) as u16 & 0x8000) != 0;
                    let alt = (GetAsyncKeyState(0x12) as u16 & 0x8000) != 0;
                    if ctrl && alt && !PANEL_HOTKEY_HELD.swap(true, Ordering::Relaxed) {
                        toggle_clip_panel(false);
                        return 1;
                    }
                }
            } else if m == WM_KEYUP && kb.vk_code == 0x56 {
                if PANEL_HOTKEY_HELD.swap(false, Ordering::Relaxed) {
                    return 1;
                }
            }
        }
    }
    // 全屏游戏或全屏独占应用下，全局低级键盘钩子不接管常规字母键（交由 TSF 进程内接口在聊天框打开时处理）
    if fullscreen {
        return CallNextHookEx(0, n_code, w_param, l_param);
    }
    if !status_bar_should_show() {
        let mut hide_wins = (0isize, 0isize);
        if let Ok(mut guard) = GLOBAL_STATE.try_lock() {
            if let Some(st) = guard.as_mut() {
                cancel_composition_state(st);
                reset_candidate_anchor(st);
                hide_wins = (st.hwnd_status, st.hwnd_cand);
            }
        }
        if hide_wins.0 != 0 && IsWindowVisible(hide_wins.0) != 0 {
            ShowWindow(hide_wins.0, SW_HIDE);
        }
        if hide_wins.1 != 0 && IsWindowVisible(hide_wins.1) != 0 {
            ShowWindow(hide_wins.1, SW_HIDE);
        }
        let panel_hwnd = PANEL_HWND.load(Ordering::Relaxed);
        if panel_hwnd != 0 && IsWindowVisible(panel_hwnd) != 0 {
            hide_clip_panel();
        }
        // 宿主进程内候选窗也要收到 visible=false，并借此解锁旧锚点。
        sync_ui_windows();
        return CallNextHookEx(0, n_code, w_param, l_param);
    }
    // TSF 模式下常规桌面程序由进程内 TSF 接管（且避免捕获 ESET ekbdflt.sys 等安全驱动在进程外混淆的按键码），
    // 仅对不加载未签名 TSF DLL 的系统壳层搜索宿主保留低级键盘钩子兜底
    if TSF_MODE_ACTIVE.load(Ordering::Relaxed) && !is_shell_appcontainer_host(&fg_exe) {
        return CallNextHookEx(0, n_code, w_param, l_param);
    }

    let msg = w_param as u32;
    let vk = kb.vk_code;
    if vk >= 256 {
        return CallNextHookEx(0, n_code, w_param, l_param);
    }

    // 处理按键抬起 (WM_KEYUP)
    if msg == WM_KEYUP {
        let mut should_eat_up = false;
        let mut commit_on_shift_up: Option<String> = None;

        if let Ok(mut guard) = GLOBAL_STATE.lock() {
            if let Some(st) = guard.as_mut() {
                if matches!(vk, 0x10 | 0xA0 | 0xA1) && st.shift_tap_armed {
                    st.shift_tap_armed = false;
                    if take_valid_shift_tap() {
                        let act = st.session.process_key(VirtualKey::Shift);
                        if let KeyAction::EatAndCommit { committed_text, .. } = act {
                            commit_on_shift_up = Some(committed_text);
                        }
                    }
                }
                if st.eaten_vks[vk as usize] {
                    st.eaten_vks[vk as usize] = false;
                    should_eat_up = true;
                }
            }
        }
        let did_commit_shift = commit_on_shift_up.is_some();
        if let Some(txt) = commit_on_shift_up {
            send_unicode_text(&txt);
        }
        if should_eat_up || did_commit_shift {
            sync_ui_windows();
        }
        if should_eat_up {
            return 1;
        }
        return CallNextHookEx(0, n_code, w_param, l_param);
    }

    if msg != WM_KEYDOWN {
        return CallNextHookEx(0, n_code, w_param, l_param);
    }

    // 检测当前焦点进程（若焦点在桌面体验台或本输入法设置窗口内，则直接放行）
    let fg_hwnd = GetForegroundWindow();
    if let Ok(guard) = GLOBAL_STATE.lock() {
        if let Some(st) = guard.as_ref() {
            if st.hwnd_settings != 0 && fg_hwnd == st.hwnd_settings {
                return CallNextHookEx(0, n_code, w_param, l_param);
            }
        }
    }
    if fg_exe.to_ascii_lowercase().contains("ime-desktop-ui") || fg_exe.contains("体验台") {
        return CallNextHookEx(0, n_code, w_param, l_param);
    }

    let shift = (GetAsyncKeyState(0x10) as u16 & 0x8000) != 0;
    let ctrl = (GetAsyncKeyState(0x11) as u16 & 0x8000) != 0;
    let alt = (GetAsyncKeyState(0x12) as u16 & 0x8000) != 0;
    let win_key = (GetAsyncKeyState(0x5B) as u16 & 0x8000) != 0
        || (GetAsyncKeyState(0x5C) as u16 & 0x8000) != 0;
    let caps_on = (GetKeyState(0x14) & 0x0001) != 0;

    // 记录单按 Shift 切换中英文的候选状态
    if matches!(vk, 0x10 | 0xA0 | 0xA1) {
        if let Ok(mut guard) = GLOBAL_STATE.lock() {
            if let Some(st) = guard.as_mut() {
                st.shift_tap_armed = true;
            }
        }
        return CallNextHookEx(0, n_code, w_param, l_param);
    }

    let mut eat_key = false;
    let mut need_activate_win_search = false;
    let mut need_cancel_sync = false;
    let mut text_to_send: Option<String> = None;
    // 成对符号在钩子模式下需要的光标移动量（-1 居中 / +1 跨过 / 0 不动）
    let mut caret_delta_send: i32 = 0;

    if let Ok(mut guard) = GLOBAL_STATE.lock() {
        if let Some(st) = guard.as_mut() {
            st.shift_tap_armed = false;

            // 更新前台应用场景
            if !fg_exe.is_empty() && fg_exe != st.last_fg_exe {
                st.last_fg_exe = fg_exe.clone();
                st.session.on_foreground_process_changed(&fg_exe);
                st.punct_context.clear();
                // 换宿主后旧组合和旧锚点一起失效；否则候选内容会跨程序残留。
                cancel_composition_state(st);
                reset_candidate_anchor(st);
                need_cancel_sync = true;
                INPROC_ANCHOR_VALID.store(false, Ordering::Relaxed);
            }

            // Ctrl + Space 切换中/英模式
            if ctrl && !alt && !win_key && vk == 0x20 {
                st.session.english_passthrough_mode = !st.session.english_passthrough_mode;
                st.session.input_buffer.clear();
                st.session.current_candidates.clear();
                st.eaten_vks[vk as usize] = true;
                eat_key = true;
            } else if alt || win_key || (ctrl && !matches!(vk, 0x25 | 0x27)) {
                // 带有 Ctrl/Alt/Win 的快捷键（除 Ctrl+Left/Right 音节跳动外）全部原样放行并重置标点上下文
                st.punct_context.clear();
                if need_cancel_sync {
                    sync_ui_windows();
                }
                return CallNextHookEx(0, n_code, w_param, l_param);
            } else if st.session.english_passthrough_mode || caps_on {
                // 英文直通模式或大写锁定开启时，记录直通字符（供切回中文后智能标点感知前文）并放行
                st.record_passthrough_vk(vk, shift, ctrl, alt, caps_on);
                if need_cancel_sync {
                    sync_ui_windows();
                }
                return CallNextHookEx(0, n_code, w_param, l_param);
            } else {
                let composing = !st.session.input_buffer.is_empty();

                if !composing {
                    // 当前未在拼写拼音：
                    // 1) 若敲击字母 a..z（Shift 上档也进候选栏，引擎对含大写 token 只出英文），
                    //    启动拼音输入并锚定候选窗位置
                    if (0x41..=0x5A).contains(&vk) && !ctrl && !focus_is_password_field() {
                        if fg_exe.eq_ignore_ascii_case("startmenuexperiencehost.exe") {
                            need_activate_win_search = true;
                        }
                        // 默认锚点交给宿主进程内 TSF DLL（星语做法）：它量到真实插入符时
                        // 会通过 WM_APP_TSF_OVERLAY_ANCHOR 回传并置 INPROC_ANCHOR_VALID。
                        // 但壳层宿主第一次按键常常只拿到 win_fallback，那种坐标现在不会再
                        // 回传置位；这时才允许服务侧做一次探测，避免候选栏钉在窗口左上角。
                        if is_shell_appcontainer_host(&fg_exe)
                            && !INPROC_ANCHOR_VALID.load(Ordering::Relaxed)
                        {
                            let before = st.cand_pos;
                            st.cand_pos = resolve_caret_screen_pos(st.cand_pos);
                            debug_log_caret(&format!(
                                "hook fallback resolve exe={} before=({},{}) after=({},{})",
                                fg_exe, before.0, before.1, st.cand_pos.0, st.cand_pos.1
                            ));
                        }
                        debug_log_caret(&format!(
                            "hook key exe={} -> cand_pos=({},{}) host_anchor={}",
                            fg_exe, st.cand_pos.0, st.cand_pos.1,
                            INPROC_ANCHOR_VALID.load(Ordering::Relaxed)
                        ));
                        let ch = if shift {
                            (b'A' + (vk as u8 - 0x41)) as char
                        } else {
                            (b'a' + (vk as u8 - 0x41)) as char
                        };
                        let _ = st.session.process_key(VirtualKey::Char(ch));
                        st.eaten_vks[vk as usize] = true;
                        eat_key = true;
                    } else if vk == 0x09 && st.session.pending_ghost_text.is_some() {
                        // 按 Tab 采纳 AI Ghost Text 续写
                        if let KeyAction::EatAndCommit { committed_text, .. } =
                            st.session.process_key(VirtualKey::Tab)
                        {
                            st.record_committed_text(&committed_text);
                            text_to_send = Some(committed_text);
                            st.eaten_vks[vk as usize] = true;
                            eat_key = true;
                        }
                    } else if st.use_chinese_punct_now() {
                        // 中文标点直接转换（上下文感知智能标点）
                        st.sync_punct_context_after_mouse();
                        if let Some(punct) = resolve_smart_punct(
                            vk,
                            shift,
                            false,
                            true,
                            st.punct_context.as_str(),
                        ) {
                            let key = win32_vk_to_punct_ascii(vk, shift, false).unwrap_or('\0');
                            // 钩子模式读不到宿主选区/光标后文本，仅按栈判定跨过（选区包裹走 TSF 路径）
                            let outcome = decide_paired_for_key(st, key, punct, "", None);
                            st.session.pending_ghost_text = None;
                            if !outcome.caret_move_only {
                                st.punct_context.push_text(punct);
                            }
                            text_to_send = if outcome.text.is_empty() {
                                None
                            } else {
                                Some(outcome.text)
                            };
                            caret_delta_send = outcome.caret_delta;
                            st.eaten_vks[vk as usize] = true;
                            eat_key = true;
                        } else {
                            st.session.pending_ghost_text = None;
                            st.record_passthrough_vk(vk, shift, ctrl, alt, caps_on);
                        }
                    } else {
                        st.session.pending_ghost_text = None;
                        st.record_passthrough_vk(vk, shift, ctrl, alt, caps_on);
                    }
                } else {
                    // 当前正在拼写拼音 (composing == true)：
                    // 若敲击常用句末标点 (，。？！；：)，自动将首选整句连同标点一并上屏！
                    if win32_vk_to_punct_ascii(vk, shift, true).is_some() {
                        if let KeyAction::EatAndCommit { committed_text, .. } =
                            st.session.commit_full_sentence()
                        {
                            st.record_committed_text(&committed_text);
                            let out_punct = resolve_smart_punct(
                                vk,
                                shift,
                                true,
                                st.use_chinese_punct_now(),
                                st.punct_context.as_str(),
                            )
                            .unwrap_or("");
                            st.punct_context.push_text(out_punct);
                            text_to_send = Some(format!("{}{}", committed_text, out_punct));
                            st.eaten_vks[vk as usize] = true;
                            eat_key = true;
                        }
                    } else if try_delete_candidate_memory(st, vk, shift, ctrl, alt) {
                        // 单 Delete 删高亮候选的个人记忆（与 TSF IPC 路径一致）。
                        // 必须吃掉按键，否则落到宿主会删文档里光标后的字
                        st.eaten_vks[vk as usize] = true;
                        eat_key = true;
                    } else {
                        // 星语快速替换列在继续按键时收起（与 TSF IPC 路径一致），
                        // 否则旧的焦点范围会盖住 Tab/Shift+Tab 新选中的词块高亮。
                        st.nova_alt_menu = None;
                        let vkey = VirtualKey::from_win32_vk_ex(vk, shift, ctrl);
                        match st.session.process_key(vkey) {
                            KeyAction::EatAndUpdateUi(_) => {
                                st.eaten_vks[vk as usize] = true;
                                eat_key = true;
                            }
                            KeyAction::EatAndCommit { committed_text, .. } => {
                                st.record_committed_text(&committed_text);
                                text_to_send = Some(committed_text);
                                st.eaten_vks[vk as usize] = true;
                                eat_key = true;
                            }
                            KeyAction::PassThrough => {
                                st.record_passthrough_vk(vk, shift, ctrl, alt, caps_on);
                            }
                        }
                    }
                }
            }
        }
    }

    // 开始菜单卡住每次必现，但普通宿主不复现；只给壳层宿主记一行按键结果，
    // 用来区分「钩子没收到退格」和「收到了但被判为 PassThrough」。
    if is_shell_appcontainer_host(&fg_exe) {
        debug_log_caret(&format!(
            "hook key done exe={} vk={} eat={}",
            fg_exe, vk, eat_key
        ));
    }
    if need_activate_win_search {
        activate_windows_search_box_from_start_menu();
    }
    if let Some(txt) = text_to_send {
        send_unicode_text(&txt);
    }
    if caret_delta_send != 0 {
        // 上屏后光标回退 1 居中（VK_LEFT）或右移 1 跨过右半（VK_RIGHT）
        send_vk_tap(if caret_delta_send < 0 { 0x25 } else { 0x27 });
    }
    if eat_key {
        sync_ui_windows();
        return 1;
    }
    if need_cancel_sync {
        sync_ui_windows();
    }

    CallNextHookEx(0, n_code, w_param, l_param)
}

/// 当前是否应当先等 DLL 上报真实插入符，暂不推送候选窗。
///
/// 只对壳层 AppContainer 宿主（开始菜单 / 搜索）生效，且仅在本次组合里
/// 尚未收到真实锚点时生效，并且最多等 `HOST_ANCHOR_WAIT_MS`。
///
/// **一旦有了缓存锚点就完全不等待。** 这个等待原本是为了避免候选栏先在错误位置
/// 闪一下，但它会**丢掉快速输入中间几个键的推送** —— 日志实测一次四码双拼：
/// ```text
/// [40939] vk=85 → sync → push_overlay wait host anchor   ← 跳过
/// [41204] vk=66 → sync → overlay push send bytes=220     ← 只有这次推出去
/// [41432] vk=85 → sync → push_overlay wait host anchor   ← 又跳过
/// ```
/// 用户看到的就是「已经输入 4 个编码，候选栏只显示 3 个」。有了缓存锚点之后，
/// 服务侧的猜测值本来就是上次量到的真实位置，直接推比等更准也更快。
unsafe fn should_wait_for_host_anchor() -> bool {
    if !is_shell_appcontainer_host(&get_foreground_exe_name()) {
        return false;
    }
    if INPROC_ANCHOR_VALID.load(Ordering::Relaxed) {
        return false;
    }
    if SHELL_ANCHOR_CACHE
        .lock()
        .map(|c| c.is_some())
        .unwrap_or(false)
    {
        return false;
    }
    let now = mono_ms();
    let Ok(mut guard) = WAIT_ANCHOR_SINCE.lock() else {
        return false;
    };
    match *guard {
        None => {
            *guard = Some(now);
            true
        }
        Some(since) => now.saturating_sub(since) < HOST_ANCHOR_WAIT_MS,
    }
}

/// 给某个宿主进程内的候选窗发一次「隐藏」推送。
unsafe fn send_hide_push(hwnd: isize, pid: u32) {
    let push = OverlayPush {
        overlay: None,
        anchor_x: 0,
        anchor_y: 0,
        owner_hint: 0,
        use_host_anchor: true,
    };
    send_overlay_push(hwnd, pid, &push);
}

/// 只允许一个进程内候选窗可见：给其余仍可见的注册窗口各发一次隐藏。
///
/// 用户实测：在 Pulse 搜索栏敲第一个键时出现两个候选窗，位置偏的那个在第二个键
/// 之后也不消失。查日志发现那个窗属于**另一个后台进程**（p32268）——服务在
/// `select_inproc_registration()` 切到前台宿主之前，一直把候选推给它，它就挂在
/// 屏幕上不动了。这里在每次真正推出可见候选后，把其余注册窗口收掉。
unsafe fn hide_other_inproc_windows(active_hwnd: isize) {
    let mut stale: Vec<(u32, isize)> = Vec::new();
    if let Ok(regs) = INPROC_REGS.lock() {
        for (pid, hwnd, _) in regs.iter() {
            if *hwnd == active_hwnd || *hwnd == 0 || IsWindow(*hwnd) == 0 {
                continue;
            }
            if IsWindowVisible(*hwnd) == 0 {
                continue;
            }
            stale.push((*pid, *hwnd));
        }
    }
    for (pid, hwnd) in stale {
        debug_log_caret(&format!(
            "hide stale inproc hwnd={} pid={} active={}",
            hwnd, pid, active_hwnd
        ));
        send_hide_push(hwnd, pid);
    }
}

/// 把当前候选 + 锚点推给宿主进程内 TSF 候选窗。
///
/// 普通桌面宿主走 IPC 响应就能拿到候选；Immersive/AppContainer 宿主（开始菜单、搜索）
/// 无法连 127.0.0.1 回环，只能由桌面服务通过 WM_COPYDATA 反向推送。
unsafe fn push_overlay_to_inproc_ui() {
    select_inproc_registration();
    let hwnd = INPROC_CAND_HWND.load(Ordering::Relaxed);
    debug_log_caret(&format!("push_overlay begin hwnd={} valid={}", hwnd, IsWindow(hwnd)));
    if hwnd == 0 || IsWindow(hwnd) == 0 {
        if let Ok(mut guard) = WAIT_ANCHOR_SINCE.lock() {
            *guard = None;
        }
        return;
    }
    // 壳层宿主第一次按键常常还没有真实插入符，服务侧 cand_pos 是窗口兜底点
    // （开始菜单实测 (558,8)）。这时先短暂等一下 DLL 的 ANCHOR 消息再推，
    // 避免候选栏先“飘”在屏幕顶部、随后才跳到搜索框。
    // 只等 HOST_ANCHOR_WAIT_MS：等不到就照常推兜底坐标，绝不能永久不显示。
    let wait_host_anchor = should_wait_for_host_anchor();
    if !wait_host_anchor {
        if let Ok(mut guard) = WAIT_ANCHOR_SINCE.lock() {
            *guard = None;
        }
    }
    let pid = INPROC_CAND_PID.load(Ordering::Relaxed);
    let push = {
        let Ok(guard) = GLOBAL_STATE.lock() else {
            return;
        };
        let Some(st) = guard.as_ref() else {
            return;
        };
        let composing = st.session.is_composing();
        // 组合结束就复位等待起点，下次组合重新从 0 开始等。
        if !composing {
            if let Ok(mut g) = WAIT_ANCHOR_SINCE.lock() {
                *g = None;
            }
        }
        if composing && wait_host_anchor {
            debug_log_caret("push_overlay wait host anchor");
            return;
        }
        let prev = LAST_PUSH_COMPOSING.swap(composing, Ordering::Relaxed);
        // 这条 WM_COPYDATA 路径是给 AppContainer 宿主（不能连 TCP 回环）兜底用的，
        // 由 sync_ui_windows() 每帧触发，是「状态快照」而非响应式消息。
        // 非 composing 时每帧都推 overlay=None 会让 DLL 侧 `unwrap_or_default()`
        // → visible=false → 每帧 hide，把 IPC 路径（resp.overlay）刚显示的候选窗
        // 反复关掉（表现为打字时候选栏一闪就没/根本不显示，但空格仍能上屏）。
        // 因此隐藏推送只在 composing=true→false 的边沿发一次：AppContainer 上屏后
        // 仍获得一次性隐藏指令，普通宿主则不再被空快照反复误伤。
        let push = if !composing {
            if !prev {
                return;
            }
            // true→false 边沿：推一次 None 让 AppContainer 收起候选窗。
            OverlayPush {
                overlay: None,
                anchor_x: st.cand_pos.0,
                anchor_y: st.cand_pos.1,
                owner_hint: 0,
                use_host_anchor: true,
            }
        } else {
            let vm = st.session.build_view_model();
            let app = &st.persistent_cfg.candidate_appearance;
            let vertical = st.persistent_cfg.candidate_layout == CandidateLayout::Vertical;
            let appearance = overlay_appearance_from(
                app,
                vertical,
                st.persistent_cfg.candidate_mode,
            );
            let preedit_spans = overlay_preedit_spans(&vm, app);
            let sentence_parts = overlay_sentence_parts(&vm);
            let sentence_selected = vm.full_sentence_selected;
            let candidate_hints = overlay_candidate_hints(&vm);
            let candidate_ai = overlay_candidate_ai(&vm);
            let candidate_blocks = overlay_candidate_blocks(&vm);
            let (has_prev_page, has_next_page) = overlay_page_flags(&vm);
            let preedit_caret_chars = overlay_preedit_caret_chars(&vm);
            let preedit_pinned = overlay_preedit_pinned(st, &vm);
            let (nova_letters, nova_cursor, nova_syllable_lens, nova_key_ranges) =
                nova_panel_geometry(&vm, app.preedit_mode, st.persistent_cfg.shuangpin);
            let nova_focus_range = st.nova_alt_menu.as_ref().map(|m| (m.start, m.end));
            OverlayPush {
                overlay: Some(TsfCandidateOverlay {
                    visible: true,
                    preedit: vm.preedit_text,
                    candidates: vm.visible_candidates.iter().map(|c| c.text.clone()).collect(),
                    selected: vm.selected_candidate_index,
                    sentence: vm.composed_full_sentence,
                    candidate_start: 0,
                    appearance,
                    preedit_spans,
                    preedit_caret_chars,
                    preedit_pinned,
                    sentence_parts,
                    sentence_selected,
                    candidate_hints,
                    candidate_ai,
                    candidate_blocks,
                    has_prev_page,
                    has_next_page,
                    sentence_active_syllable: vm.active_syllable_index.is_some(),
                    nova_letters,
                    nova_cursor,
                    nova_key_ranges,
                    nova_syllable_lens,
                    nova_focus_range,
                }),
                anchor_x: st.cand_pos.0,
                anchor_y: st.cand_pos.1,
                owner_hint: 0,
                use_host_anchor: true,
            }
        };
        push
    };
    let visible = push.overlay.is_some();
    send_overlay_push(hwnd, pid, &push);
    if visible {
        // 推完可见候选后，把其他注册进程里还挂着的候选窗收掉，避免双显/残影。
        hide_other_inproc_windows(hwnd);
    }
}

/// 把一份 OverlayPush 通过 WM_COPYDATA 发给指定进程内的候选窗。
unsafe fn send_overlay_push(hwnd: isize, pid: u32, push: &OverlayPush) {
    if hwnd == 0 || IsWindow(hwnd) == 0 {
        return;
    }
    let Ok(json) = serde_json::to_string(push) else {
        return;
    };

    // 同一候选窗 + 同一份内容不重复推送。
    // 之前 REGISTER/ANCHOR/钩子/sync 都可能触发 push，SearchHost 里会形成
    // "服务 SendMessage -> DLL WndProc -> REGISTER -> 服务 sync/push" 的重入风暴。
    if let Ok(mut guard) = LAST_OVERLAY_PUSH.lock() {
        if guard.as_ref() == Some(&(hwnd, pid, json.clone())) {
            return;
        }
        *guard = Some((hwnd, pid, json.clone()));
    }

    let mut cd = COPYDATASTRUCT {
        dw_data: pid as usize,
        cb_data: json.len() as u32,
        lp_data: json.as_ptr() as *mut std::ffi::c_void,
    };
    // 绝不在全局低级键盘钩子里无限期等待宿主 WndProc。开始菜单卡住时，
    // SearchHost 主线程可能正忙/重入；SendMessageW 会把服务钩子也一起拖死。
    // SendMessageTimeoutW 仍由系统完成 WM_COPYDATA 跨进程封送，超时即放弃本帧。
    const SMTO_ABORTIFHUNG: u32 = 0x0002;
    let ret = SendMessageTimeoutW(
        hwnd,
        WM_COPYDATA,
        std::process::id() as usize,
        &mut cd as *mut COPYDATASTRUCT as isize,
        SMTO_ABORTIFHUNG,
        50,
        std::ptr::null_mut(),
    );
    debug_log_caret(&format!(
        "overlay push send hwnd={} pid={} bytes={} ret={}",
        hwnd,
        pid,
        json.len(),
        ret
    ));
}

/// 候选是否来自大模型（Qwen 重排或星语 Nova 生成）。
/// 两者都会在候选文字右侧画一个圆点，作为「模型已生效」的可视标识。
/// Nova 候选的 tag 形如 `[Nova nova-1-gpt2]`，旧判定只认 `AI`，导致 Nova 模式无标识。
fn candidate_is_model_generated(tag: &str) -> bool {
    tag.contains("AI") || tag.contains("Nova")
}

/// 悬浮候选框窗口过程（`WS_EX_NOACTIVATE` 无焦点点击）
unsafe extern "system" fn wnd_proc_cand(
    hwnd: isize,
    msg: u32,
    w_param: usize,
    l_param: isize,
) -> isize {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE,
        WM_ERASEBKGND => 1,
        WM_APP_AI_READY => {
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    st.session.refresh_candidates_after_ai();
                }
            }
            sync_ui_windows();
            0
        }
        WM_APP_TSF_SYNC => {
            let mut commits = Vec::new();
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    if !st.pending_tsf_commits.is_empty() {
                        commits = std::mem::take(&mut st.pending_tsf_commits);
                    }
                }
            }
            for (txt, delta) in commits {
                send_unicode_text(&txt);
                if delta != 0 {
                    send_vk_tap(if delta < 0 { 0x25 } else { 0x27 });
                }
            }
            sync_ui_windows();
            0
        }
        WM_APP_TSF_UI_VERSION => {
            let ver = w_param;
            let hwnd = l_param as isize;
            if hwnd != 0 {
                if let Ok(mut vers) = INPROC_UI_VERSIONS.lock() {
                    if let Some(slot) = vers.iter_mut().find(|(h, _)| *h == hwnd) {
                        slot.1 = ver;
                    } else {
                        vers.push((hwnd, ver));
                    }
                    if vers.len() > 32 {
                        let drop_n = vers.len() - 32;
                        vers.drain(0..drop_n);
                    }
                }
            }
            0
        }
        WM_APP_TSF_OVERLAY_REGISTER => {
            // 宿主进程内的 TSF DLL 注册自己的候选窗 HWND；
            // l_param=0 表示该进程的候选窗已销毁，需要注销。
            let new_pid = w_param as u32;
            let new_hwnd = l_param as isize;
            if new_hwnd == 0 {
                if let Ok(mut regs) = INPROC_REGS.lock() {
                    regs.retain(|(pid, _, _)| *pid != new_pid);
                }
                select_inproc_registration();
                sync_ui_windows();
                return 0;
            }
            // 旧版 DLL（不支持透明整句面板）会直接注册、不发版本消息：
            // 不注册它的窗口，让它先隐藏，改由服务自己的浮窗绘制新样式。
            let ui_supported = INPROC_UI_VERSIONS
                .lock()
                .map(|vers| {
                    vers.iter()
                        .any(|(h, v)| *h == new_hwnd && *v >= INPROC_UI_MIN_VERSION)
                })
                .unwrap_or(false);
            // 开始菜单 / 搜索（SearchHost 等 AppContainer 壳层宿主）的窗口处于 DWM Immersive 带，
            // 高于所有普通 topmost 窗口：服务浮窗一旦与面板重叠就一定被盖在背后。
            // 这类宿主即使运行的是旧版进程内 DLL，也必须让它接管绘制（旧版只是面板样式略旧，
            // 但位置正确且可见）；等宿主进程重启后自然换成新版 DLL。
            let shell_host = {
                let pid_exe = exe_name_for_pid(new_pid);
                let fg_exe = get_foreground_exe_name();
                is_shell_appcontainer_host(&pid_exe) || is_shell_appcontainer_host(&fg_exe)
            };
            let ui_supported = ui_supported || shell_host;
            if !ui_supported {
                if let Ok(mut regs) = INPROC_REGS.lock() {
                    regs.retain(|(pid, hwnd, _)| *pid != new_pid || *hwnd != new_hwnd);
                }
                if let Ok(mut pids) = STALE_INPROC_PIDS.lock() {
                    if !pids.contains(&new_pid) {
                        pids.push(new_pid);
                    }
                }
                debug_log_caret(&format!(
                    "stale inproc DLL pid={} hwnd={} -> service floating window takes over",
                    new_pid, new_hwnd
                ));
                send_hide_push(new_hwnd, new_pid);
                select_inproc_registration();
                sync_ui_windows();
                return 0;
            }
            if let Ok(mut pids) = STALE_INPROC_PIDS.lock() {
                pids.retain(|p| *p != new_pid);
            }

            let mut old_hwnd = 0isize;
            if let Ok(mut regs) = INPROC_REGS.lock() {
                if let Some(slot) = regs.iter_mut().find(|(pid, _, _)| *pid == new_pid) {
                    old_hwnd = slot.1;
                    slot.1 = new_hwnd;
                    slot.2 = mono_ms();
                } else {
                    regs.push((new_pid, new_hwnd, mono_ms()));
                }
            }
            // 同一进程重建候选窗：旧窗若仍有效，主动隐藏，避免同进程双窗。
            if old_hwnd != 0 && old_hwnd != new_hwnd && IsWindow(old_hwnd) != 0 {
                let hide_push = OverlayPush {
                    overlay: None,
                    anchor_x: 0,
                    anchor_y: 0,
                    owner_hint: 0,
                    use_host_anchor: true,
                };
                send_overlay_push(old_hwnd, new_pid, &hide_push);
            }
            // 从多宿主注册表里选出「前台进程优先」的窗口；服务浮窗据此让位。
            select_inproc_registration();
            // sync_ui_windows() 内部已经会调用 push_overlay_to_inproc_ui()；
            // 这里不能再手动 push 一次，否则 REGISTER 会连发两份 WM_COPYDATA，
            // SearchHost 中一份推送会再次触发 REGISTER，形成重入风暴。
            sync_ui_windows();
            0
        }
        WM_APP_TSF_OVERLAY_ANCHOR => {
            // Immersive 宿主内的 TSF DLL 在宿主进程内量到的真实光标位置。
            // 服务自己的跨进程探测拿不到这个坐标，必须信任 DLL 的上报。
            let x = w_param as i32;
            let y = l_param as i32;
            // 记进壳层缓存：下次开菜单时第一次按键就能直接用，不必等 DLL 再量一次
            // （搜索框是空文档时根本量不到）。
            let fg_exe = get_foreground_exe_name();
            if is_shell_appcontainer_host(&fg_exe) && x > 0 && y > 0 {
                let hwnd_fg = unsafe { GetForegroundWindow() };
                if hwnd_fg != 0 {
                    let mut wr: RECT = unsafe { std::mem::zeroed() };
                    if unsafe { GetWindowRect(hwnd_fg, &mut wr) } != 0
                        && wr.right > wr.left
                        && wr.bottom > wr.top
                    {
                        // 只缓存「落在面板附近」的锚点。实测 DLL 曾上报过
                        // (114,2406) 这种屏幕外的兜底值，缓存下来之后连续两次
                        // 开菜单都被拉到那儿，必须先过滤。
                        const MARGIN: i32 = 128;
                        let sane = x >= wr.left - MARGIN
                            && x <= wr.right + MARGIN
                            && y >= wr.top - MARGIN
                            && y <= wr.bottom + MARGIN;
                        if sane {
                            if let Ok(mut cache) = SHELL_ANCHOR_CACHE.lock() {
                                *cache = Some((
                                    fg_exe.clone(),
                                    [wr.left, wr.top, wr.right, wr.bottom],
                                    x,
                                    y,
                                ));
                            }
                        } else {
                            debug_log_caret(&format!(
                                "skip caching insane anchor ({},{}) panel=({},{},{},{})",
                                x, y, wr.left, wr.top, wr.right, wr.bottom
                            ));
                        }
                    }
                }
            }
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    let (w, h) = cand_logical_size();
                    let sentence_mode =
                        st.persistent_cfg.candidate_mode == CandidateMode::Sentence;
                    st.last_caret = Some((x, y));
                    let (px, py, upward) =
                        candidate_window_pos_ex(x, y, w, h, sentence_mode);
                    st.cand_pos = (px, py);
                    st.cand_upward = upward;
                }
            }
            INPROC_ANCHOR_VALID.store(true, Ordering::Relaxed);
            if INPROC_CAND_HWND.load(Ordering::Relaxed) != 0 {
                push_overlay_to_inproc_ui();
            }
            0
        }
        WM_MOUSEMOVE => {
            let x = (l_param & 0xFFFF) as i16 as i32;
            let y = ((l_param >> 16) & 0xFFFF) as i16 as i32;
            let mut move_win: Option<(i32, i32)> = None;
            let (zone, _) = hit_test_cand(x, y);
            track_mouse_leave(hwnd);

            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    if let Some((dx, dy)) = st.dragging_cand {
                        if (GetAsyncKeyState(0x01) as u16 & 0x8000) != 0 {
                            let pt = cursor_pos_service_coords();
                            let (cw, ch) = cand_logical_size();
                            st.cand_pos = clamp_to_work_area(pt.x - dx, pt.y - dy, cw, ch);
                            move_win = Some(st.cand_pos);
                        } else {
                            st.dragging_cand = None;
                        }
                    }
                    if st.cand_hover != zone {
                        st.cand_hover = zone;
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
            }
            if let Some((nx, ny)) = move_win {
                let (phys_x, phys_y) = cand_logical_to_physical(nx, ny);
                SetWindowPos(hwnd, HWND_TOPMOST, phys_x, phys_y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
            }
            let cursor_id = match zone {
                CandHitZone::None => 32512,
                CandHitZone::DragHeader => 32646, // IDC_SIZEALL：空白处可拖动
                _ => 32649,
            };
            SetCursor(LoadCursorW(0, cursor_id as *const u16));
            0
        }
        WM_MOUSELEAVE => {
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    if st.cand_hover != CandHitZone::None {
                        st.cand_hover = CandHitZone::None;
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
            }
            0
        }
        WM_LBUTTONUP => {
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    st.dragging_cand = None;
                }
            }
            ReleaseCapture();
            0
        }
        WM_CAPTURECHANGED => {
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    st.dragging_cand = None;
                }
            }
            0
        }
        WM_RBUTTONDOWN => {
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    st.session.process_key(VirtualKey::CtrlRight);
                }
            }
            sync_ui_windows();
            0
        }
        WM_LBUTTONDOWN => {
            LAST_OWN_UI_CLICK_MS.store(mono_ms(), Ordering::Relaxed);
            let x = (l_param & 0xFFFF) as i16 as i32;
            let y = ((l_param >> 16) & 0xFFFF) as i16 as i32;
            let mut text_to_send: Option<String> = None;
            let mut start_drag = false;
            let (zone, rect_opt) = hit_test_cand(x, y);

            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    match zone {
                        CandHitZone::DragHeader => {
                            let pt = cursor_pos_service_coords();
                            st.dragging_cand = Some((pt.x - st.cand_pos.0, pt.y - st.cand_pos.1));
                            start_drag = true;
                        }
                        CandHitZone::PinyinSyllable(syl_idx) => {
                            let inner_offset = if let (Some(rc), Some(span)) =
                                (rect_opt, st.session.last_syllable_spans.get(syl_idx))
                            {
                                let w = (rc.right - rc.left).max(1);
                                let rel_x = (x - rc.left).clamp(0, w);
                                let len = span.end.saturating_sub(span.start).max(1);
                                let char_off = ((rel_x * len as i32 + w / 2) / w) as usize;
                                Some(char_off.clamp(1, len))
                            } else {
                                None
                            };
                            st.session.click_pinyin_syllable(syl_idx, inner_offset);
                        }
                        CandHitZone::PinyinEndZone => {
                            st.session.return_cursor_to_end();
                        }
                        CandHitZone::PrevSyllableBtn => {
                            st.session.process_key(VirtualKey::CtrlLeft);
                        }
                        CandHitZone::NextSyllableBtn => {
                            st.session.process_key(VirtualKey::CtrlRight);
                        }
                        CandHitZone::PrevPageBtn => {
                            st.session.process_key(VirtualKey::PageUp);
                        }
                        CandHitZone::NextPageBtn => {
                            st.session.process_key(VirtualKey::PageDown);
                        }
                        CandHitZone::CommitFullSentenceBtn => {
                            if let KeyAction::EatAndCommit { committed_text, .. } =
                                st.session.commit_full_sentence()
                            {
                                text_to_send = Some(committed_text);
                            }
                        }
                        CandHitZone::ClearPinyinBtn => {
                            st.session.process_key(VirtualKey::Escape);
                        }
                        CandHitZone::NovaBlock(cand_idx, block_idx) => {
                            let vm = st.session.build_view_model();
                            if let Some(block) = vm
                                .candidate_blocks
                                .get(cand_idx)
                                .and_then(|blocks| blocks.get(block_idx))
                            {
                                if !block.alternatives.is_empty() {
                                    st.nova_alt_menu = Some(NovaAltMenu {
                                        visible_idx: cand_idx,
                                        start: block.start,
                                        end: block.end,
                                        title: format!("替换「{}」", block.text),
                                        alts: block
                                            .alternatives
                                            .iter()
                                            .map(|a| {
                                                (
                                                    a.text.clone(),
                                                    a.confidence,
                                                    a.from.unwrap_or(block.start),
                                                )
                                            })
                                            .collect(),
                                    });
                                }
                            }
                        }
                        CandHitZone::NovaAlt(idx) => {
                            if let Some(menu) = st.nova_alt_menu.take() {
                                if let Some((text, _, from)) = menu.alts.get(idx).cloned() {
                                    if let KeyAction::EatAndCommit { committed_text, .. } = st
                                        .session
                                        .pick_nova_choice(menu.visible_idx, menu.start, menu.end, from, &text)
                                    {
                                        text_to_send = Some(committed_text);
                                    }
                                }
                            }
                        }
                        // 星语整句面板：点词块使其获得焦点并弹出备选列。
                        CandHitZone::NovaChip(chip_idx) => {
                            let vm = st.session.build_view_model();
                            let cand_idx = vm
                                .candidate_blocks
                                .get(vm.selected_candidate_index)
                                .filter(|b| !b.is_empty())
                                .map(|_| vm.selected_candidate_index)
                                .unwrap_or(0);
                            if let Some(block) = vm
                                .candidate_blocks
                                .get(cand_idx)
                                .and_then(|blocks| blocks.get(chip_idx))
                            {
                                if !block.alternatives.is_empty() {
                                    st.nova_alt_menu = Some(NovaAltMenu {
                                        visible_idx: cand_idx,
                                        start: block.start,
                                        end: block.end,
                                        title: block.text.clone(),
                                        alts: block
                                            .alternatives
                                            .iter()
                                            .map(|a| {
                                                (
                                                    a.text.clone(),
                                                    a.confidence,
                                                    a.from.unwrap_or(block.start),
                                                )
                                            })
                                            .collect(),
                                    });
                                }
                            }
                        }
                        // 星语整句面板：点备选格原地替换该词块。
                        // 总览块（没有点过词块）直接点备选也能替换：按与面板一致的规则定位块。
                        CandHitZone::NovaChoice(idx) => {
                            let menu = st.nova_alt_menu.take().or_else(|| {
                                let vm = st.session.build_view_model();
                                let ci = vm
                                    .candidate_blocks
                                    .get(vm.selected_candidate_index)
                                    .filter(|b| !b.is_empty())
                                    .map(|_| vm.selected_candidate_index)
                                    .or_else(|| {
                                        vm.candidate_blocks
                                            .first()
                                            .filter(|b| !b.is_empty())
                                            .map(|_| 0)
                                    })?;
                                let blocks = vm.candidate_blocks.get(ci)?;
                                let bi = blocks
                                    .iter()
                                    .position(|b| b.focused)
                                    .or_else(|| {
                                        if blocks.len() == 1 {
                                            (!blocks[0].pinned
                                                && !blocks[0].alternatives.is_empty())
                                                .then_some(0)
                                        } else {
                                            blocks.iter().position(|b| {
                                                !b.pinned
                                                    && (b.uncertain || b.corrected)
                                                    && !b.alternatives.is_empty()
                                            })
                                        }
                                    })?;
                                let block = blocks.get(bi)?;
                                if block.alternatives.is_empty() {
                                    return None;
                                }
                                Some(NovaAltMenu {
                                    visible_idx: ci,
                                    start: block.start,
                                    end: block.end,
                                    title: block.text.clone(),
                                    alts: block
                                        .alternatives
                                        .iter()
                                        .map(|a| {
                                            (
                                                a.text.clone(),
                                                a.confidence,
                                                a.from.unwrap_or(block.start),
                                            )
                                        })
                                        .collect(),
                                })
                            });
                            if let Some(menu) = menu {
                                if let Some((text, _, from)) = menu.alts.get(idx).cloned() {
                                    if let KeyAction::EatAndCommit { committed_text, .. } = st
                                        .session
                                        .pick_nova_choice(menu.visible_idx, menu.start, menu.end, from, &text)
                                    {
                                        text_to_send = Some(committed_text);
                                    }
                                }
                            }
                        }
                        // 星语整句面板：点字母行把光标移到对应音节。
                        CandHitZone::NovaLetter(_) => {
                            st.session.return_cursor_to_end();
                        }
                        CandHitZone::CandidateRow(idx) => {
                            if let KeyAction::EatAndCommit { committed_text, .. } =
                                st.session.process_key(VirtualKey::Digit((idx + 1) as u8))
                            {
                                text_to_send = Some(committed_text);
                            }
                        }
                        CandHitZone::AcceptGhostBtn => {
                            if let KeyAction::EatAndCommit { committed_text, .. } =
                                st.session.process_key(VirtualKey::Tab)
                            {
                                text_to_send = Some(committed_text);
                            }
                        }
                        CandHitZone::None => {}
                    }
                }
            }
            if start_drag {
                SetCapture(hwnd);
                return 0;
            }
            if let Some(txt) = text_to_send {
                send_unicode_text(&txt);
            }
            sync_ui_windows();
            0
        }
        WM_PAINT => {
            let (cw, ch) = cand_cur_size();
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc_screen = BeginPaint(hwnd, &mut ps);
            // 整句面板：透明分层窗（逐像素 alpha 呈现），不画白色整窗底与边框。
            if CAND_LAYERED.load(Ordering::Relaxed) {
                let mut presented = false;
                if let Ok(guard) = GLOBAL_STATE.lock() {
                    if let Some(st) = guard.as_ref() {
                        let session = &st.session;
                        let hover = st.cand_hover;
                        let vm = session.build_view_model();
                        let vertical =
                            st.persistent_cfg.candidate_layout == CandidateLayout::Vertical;
                        let ghost = if session.input_buffer.is_empty() {
                            session.pending_ghost_text.as_deref()
                        } else {
                            None
                        };
                        if ghost.is_some() || vm.visible {
                            let view = build_cand_view(st, &vm, ghost, hover, vertical);
                            if view.nova_panel.is_some() {
                                let layout = layout_cand_view(&view);
                                let theme = cand_theme();
                                let cf = cand_fonts();
                                let mut wr: RECT = std::mem::zeroed();
                                GetWindowRect(hwnd, &mut wr);
                                let opacity =
                                    st.persistent_cfg.candidate_appearance.opacity as i32;
                                presented = cand_ui::present_cand_layered(
                                    hwnd,
                                    (wr.left, wr.top),
                                    &view,
                                    &layout,
                                    &cf,
                                    &theme,
                                    cand_scale(),
                                    opacity,
                                );
                            }
                        }
                    }
                }
                if presented {
                    EndPaint(hwnd, &ps);
                    return 0;
                }
            }
            let hdc = CreateCompatibleDC(hdc_screen);
            let hbm = CreateCompatibleBitmap(hdc_screen, cw, ch);
            let old_bm = SelectObject(hdc, hbm);
            let cf = cand_fonts();
            let old_font = SelectObject(hdc, cf.pinyin);

            SetBkMode(hdc, TRANSPARENT);
            fill_rect_color(hdc, 0, 0, cw, ch, UI_BG());
            draw_fallback_border(hdc, cw, ch);

            if let Ok(guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_ref() {
                    let session = &st.session;
                    let hover = st.cand_hover;
                    let vm = session.build_view_model();
                    let vertical = st.persistent_cfg.candidate_layout == CandidateLayout::Vertical;
                    let ghost = if session.input_buffer.is_empty() {
                        session.pending_ghost_text.as_deref()
                    } else {
                        None
                    };
                    if ghost.is_some() || vm.visible {
                        let view = build_cand_view(st, &vm, ghost, hover, vertical);
                        let layout = layout_cand_view(&view);
                        let theme = cand_theme();
                        // chrome=false：外框由 DWM 圆角 / draw_fallback_border 负责
                        cand_ui::paint_cand(hdc, &view, &layout, &cf, &theme, cand_scale(), false);
                    }
                }
            }

            BitBlt(hdc_screen, 0, 0, cw, ch, hdc, 0, 0, SRCCOPY);
            SelectObject(hdc, old_font);
            SelectObject(hdc, old_bm);
            DeleteObject(hbm);
            DeleteDC(hdc);
            EndPaint(hwnd, &ps);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

const WM_CAPTURECHANGED: u32 = 0x0215;

/// 请求在鼠标离开窗口时收到 `WM_MOUSELEAVE`，以便清除悬停高亮
unsafe fn track_mouse_leave(hwnd: isize) {
    let mut tme = TRACKMOUSEEVENT {
        cb_size: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dw_flags: TME_LEAVE,
        hwnd_track: hwnd,
        dw_hover_time: 0,
    };
    TrackMouseEvent(&mut tme);
}

/// Win10 等不支持 DWM 圆角的系统上，自绘 1px 浅灰边框
unsafe fn draw_fallback_border(hdc: isize, w: i32, h: i32) {
    if !DWM_ROUND_OK.load(Ordering::Relaxed) {
        fill_rect_color(hdc, 0, 0, w, 1, UI_BORDER());
        fill_rect_color(hdc, 0, h - 1, w, h, UI_BORDER());
        fill_rect_color(hdc, 0, 0, 1, h, UI_BORDER());
        fill_rect_color(hdc, w - 1, 0, w, h, UI_BORDER());
    }
}

// ---------------------------------------------------------------------------
// 剪贴板 / 常用语面板（悬浮工具栏按钮、Ctrl+Alt+V 调出；无焦点点击直接上屏）
// ---------------------------------------------------------------------------

const WM_CLIPBOARDUPDATE: u32 = 0x031D;
const WM_APP_PANEL_REFRESH: u32 = 0x8000 + 50;
const WM_APP_HIDE_PANEL: u32 = 0x8000 + 51;
const PANEL_CLEAR_TIMER_ID: usize = 0x5EF0;

const PANEL_W: i32 = 420;
const PANEL_H: i32 = 448;
const PANEL_HEADER_H: i32 = 44;
const PANEL_FOOTER_H: i32 = 40;
const PANEL_ROW_H: i32 = 52;
const PANEL_VISIBLE_ROWS: usize = 7;
const PANEL_TAB_CLIP: (i32, i32) = (12, 96);
const PANEL_TAB_PHRASE: (i32, i32) = (102, 186);
/// 底部左侧主按钮（剪贴板页「清空」/ 常用语页「＋ 新增」/ 编辑态「保存」）
const PANEL_FOOTER_LEFT: (i32, i32) = (12, 98);
const PANEL_FOOTER_CLOSE: (i32, i32) = (PANEL_W - 64, PANEL_W - 12);

const ID_PHRASE_EDT_TEXT: isize = 2001;
const ID_PHRASE_EDT_ALIAS: isize = 2002;
/// 内联编辑表单：输入框外框（逻辑坐标 l, t, r, b）与内嵌 EDIT 子控件位置。
/// 子控件位置换算成物理像素用 `sc_settings`，与面板整体 DPI 缩放保持一致。
const PHRASE_TEXT_FRAME: (i32, i32, i32, i32) = (18, 84, PANEL_W - 18, 124);
const PHRASE_ALIAS_FRAME: (i32, i32, i32, i32) = (18, 168, PANEL_W - 18, 208);
const PHRASE_EDIT_X: i32 = 28;
const PHRASE_EDIT_W: i32 = PANEL_W - 56;
const PHRASE_TEXT_EDIT_Y: i32 = 93;
const PHRASE_ALIAS_EDIT_Y: i32 = 177;
const PHRASE_EDIT_H: i32 = 22;

static PANEL_HWND: AtomicIsize = AtomicIsize::new(0);
static PANEL_HOTKEY_HELD: AtomicBool = AtomicBool::new(false);
static PHRASE_EDIT_TEXT_HWND: AtomicIsize = AtomicIsize::new(0);
static PHRASE_EDIT_ALIAS_HWND: AtomicIsize = AtomicIsize::new(0);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PanelHit {
    None,
    Tab(usize),
    Clear,
    AddPhrase,
    Close,
    Row(usize),
    RowAction(usize, u8),
    /// 编辑态底部「保存」
    SavePhrase,
    /// 编辑态底部「取消」
    CancelEdit,
}

/// 面板内联编辑态：新增或修改一条常用语。表单直接显示在面板列表区域，
/// 使用内嵌 EDIT 子控件接收输入（保留系统输入法组合能力），不再弹独立对话框。
struct PhraseEditState {
    /// 正在修改的常用语 id；None 表示新增
    id: Option<String>,
    /// 进入编辑前的焦点窗口，保存 / 取消 / 收起后还原，避免抢走宿主焦点
    prev_fg: isize,
    /// 校验 / 保存失败提示（在表单内显示，不再弹 MessageBox）
    error: Option<String>,
    /// 当前焦点输入框：0 无 / 1 正文 / 2 别名
    focus: u8,
}

struct PanelState {
    tab: usize,
    scroll_rows: usize,
    hover: PanelHit,
    clipboard: Vec<ime_tsf_win::sync::PcClipboardEntry>,
    phrases: Vec<ime_tsf_win::sync::PcPhrase>,
    pos: (i32, i32),
    clear_armed_at: u64,
    editing: Option<PhraseEditState>,
}

static PANEL_STATE: Mutex<PanelState> = Mutex::new(PanelState {
    tab: 0,
    scroll_rows: 0,
    hover: PanelHit::None,
    clipboard: Vec::new(),
    phrases: Vec::new(),
    pos: (0, 0),
    clear_armed_at: 0,
    editing: None,
});

#[repr(C)]
struct MSLLHOOKSTRUCT {
    pt: POINT,
    mouse_data: u32,
    flags: u32,
    time: u32,
    dw_extra_info: usize,
}

fn panel_row_count(st: &PanelState) -> usize {
    if st.tab == 0 {
        st.clipboard.len()
    } else {
        st.phrases.len()
    }
}

fn panel_max_scroll_rows(st: &PanelState) -> usize {
    panel_row_count(st).saturating_sub(PANEL_VISIBLE_ROWS)
}

fn panel_phrase_title(p: &ime_tsf_win::sync::PcPhrase) -> &str {
    p.alias
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .unwrap_or(&p.text)
}

fn panel_hit_at(st: &PanelState, x: i32, y: i32) -> PanelHit {
    // 内联编辑态：只有底栏「保存 / 取消」可点，页签与列表区域忽略点击
    if st.editing.is_some() {
        let footer_y = PANEL_H - PANEL_FOOTER_H;
        if y >= footer_y + 6 && y < footer_y + 34 {
            if x >= PANEL_FOOTER_LEFT.0 && x < PANEL_FOOTER_LEFT.1 {
                return PanelHit::SavePhrase;
            }
            if x >= PANEL_FOOTER_CLOSE.0 && x < PANEL_FOOTER_CLOSE.1 {
                return PanelHit::CancelEdit;
            }
        }
        return PanelHit::None;
    }
    if (8..36).contains(&y) {
        if x >= PANEL_TAB_CLIP.0 && x < PANEL_TAB_CLIP.1 {
            return PanelHit::Tab(0);
        }
        if x >= PANEL_TAB_PHRASE.0 && x < PANEL_TAB_PHRASE.1 {
            return PanelHit::Tab(1);
        }
    }
    let footer_y = PANEL_H - PANEL_FOOTER_H;
    if y >= footer_y + 6 && y < footer_y + 34 {
        if x >= PANEL_FOOTER_LEFT.0 && x < PANEL_FOOTER_LEFT.1 {
            return if st.tab == 0 {
                PanelHit::Clear
            } else {
                PanelHit::AddPhrase
            };
        }
        if x >= PANEL_FOOTER_CLOSE.0 && x < PANEL_FOOTER_CLOSE.1 {
            return PanelHit::Close;
        }
    }
    let list_top = PANEL_HEADER_H;
    let list_bottom = PANEL_H - PANEL_FOOTER_H;
    if y >= list_top && y < list_bottom {
        let rel = ((y - list_top) / PANEL_ROW_H) as usize;
        let row = st.scroll_rows + rel;
        if row < panel_row_count(st) {
            let row_y = list_top + rel as i32 * PANEL_ROW_H;
            if y >= row_y + 10 && y < row_y + PANEL_ROW_H - 10 {
                if x >= PANEL_W - 90 && x < PANEL_W - 52 {
                    return PanelHit::RowAction(row, 1);
                }
                if x >= PANEL_W - 48 && x < PANEL_W - 14 {
                    return PanelHit::RowAction(row, 2);
                }
            }
            if x >= 8 && x < PANEL_W - 8 {
                return PanelHit::Row(row);
            }
        }
    }
    PanelHit::None
}

unsafe fn panel_reload_data() {
    let clipboard = ime_tsf_win::sync::load_clipboard();
    let phrases = ime_tsf_win::sync::load_phrases();
    if let Ok(mut st) = PANEL_STATE.lock() {
        st.clipboard = clipboard;
        st.phrases = phrases;
        let max_scroll = panel_max_scroll_rows(&st);
        if st.scroll_rows > max_scroll {
            st.scroll_rows = max_scroll;
        }
    }
}

/// 读取系统剪贴板的纯文本（调用方负责在后台线程执行，避免剪贴板被占用时卡住 UI）
unsafe fn read_clipboard_text() -> Option<String> {
    if OpenClipboard(0) == 0 {
        return None;
    }
    let handle = GetClipboardData(13 /* CF_UNICODETEXT */);
    if handle == 0 {
        CloseClipboard();
        return None;
    }
    let ptr = GlobalLock(handle) as *const u16;
    if ptr.is_null() {
        CloseClipboard();
        return None;
    }
    let mut len = 0usize;
    while len < 200_000 && *ptr.add(len) != 0 {
        len += 1;
    }
    let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
    GlobalUnlock(handle);
    CloseClipboard();
    Some(text)
}

/// 把当前剪贴板内容记进历史（后台线程读剪贴板，有变化时通知面板刷新）。
/// `trigger_sync` 为 true 时（打开面板），采集结束后立即触发一次自动同步，
/// 保证本地新剪贴板先落盘再同步，避免与同步线程互相覆盖。
unsafe fn spawn_clipboard_ingest(trigger_sync: bool) {
    let hwnd_panel = PANEL_HWND.load(Ordering::Relaxed);
    std::thread::spawn(move || {
        if let Some(text) = unsafe { read_clipboard_text() } {
            if ime_tsf_win::sync::add_clipboard_text(&text) {
                mark_auto_sync_dirty();
                if hwnd_panel != 0 {
                    unsafe {
                        PostMessageW(hwnd_panel, WM_APP_PANEL_REFRESH, 0, 0);
                    }
                }
            }
        }
        if trigger_sync {
            unsafe {
                trigger_sync_on_panel_open();
            }
        }
    });
}

unsafe fn clip_panel_visible() -> bool {
    let h = PANEL_HWND.load(Ordering::Relaxed);
    h != 0 && IsWindowVisible(h) != 0
}

unsafe fn hide_clip_panel() {
    end_phrase_edit(true);
    let h = PANEL_HWND.load(Ordering::Relaxed);
    if h != 0 {
        ShowWindow(h, SW_HIDE);
    }
}

unsafe fn show_clip_panel(near_status: bool) {
    let hwnd = PANEL_HWND.load(Ordering::Relaxed);
    if hwnd == 0 {
        return;
    }
    panel_reload_data();
    spawn_clipboard_ingest(true);
    let (raw_x, raw_y) = if near_status {
        let mut status = (0i32, 0i32);
        if let Ok(guard) = GLOBAL_STATE.lock() {
            if let Some(st) = guard.as_ref() {
                status = st.status_pos;
            }
        }
        let sw = current_status_width();
        let wa = get_work_area_for_point(status.0 + sw / 2, status.1 + STATUS_H / 2);
        let above_y = status.1 - PANEL_H - 8;
        let py = if above_y >= wa.top + 4 {
            above_y
        } else {
            status.1 + STATUS_H + 8
        };
        (status.0 + sw - PANEL_W, py)
    } else {
        let pt = cursor_pos_service_coords();
        (pt.x + 12, pt.y + 16)
    };
    let (cx, cy) = clamp_to_work_area(raw_x, raw_y, PANEL_W, PANEL_H);
    if let Ok(mut st) = PANEL_STATE.lock() {
        st.pos = (cx, cy);
        st.hover = PanelHit::None;
        st.clear_armed_at = 0;
    }
    let prev = set_thread_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        sc_settings(cx),
        sc_settings(cy),
        sc_settings(PANEL_W),
        sc_settings(PANEL_H),
        SWP_NOACTIVATE,
    );
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    if prev != 0 {
        set_thread_dpi_context(prev);
    }
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn toggle_clip_panel(near_status: bool) {
    if clip_panel_visible() {
        hide_clip_panel();
    } else {
        show_clip_panel(near_status);
    }
}

unsafe fn paint_clip_panel(hwnd: isize) {
    let prev_scale = ui_scale();
    set_ui_scale(settings_scale());
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc_screen = BeginPaint(hwnd, &mut ps);
    let hdc = CreateCompatibleDC(hdc_screen);
    let hbm = CreateCompatibleBitmap(hdc_screen, sc_settings(PANEL_W), sc_settings(PANEL_H));
    let old_bm = SelectObject(hdc, hbm);
    SetBkMode(hdc, TRANSPARENT);
    let f = ui_fonts();
    let res = sres();

    fill_rect_color(hdc, 0, 0, PANEL_W, PANEL_H, C_CARD());
    draw_fallback_border(hdc, PANEL_W, PANEL_H);

    let (tab, scroll, hover, clear_armed, clipboard, phrases, edit_meta) = {
        let guard = PANEL_STATE.lock();
        match guard.as_ref() {
            Ok(st) => (
                st.tab,
                st.scroll_rows,
                st.hover,
                st.clear_armed_at != 0,
                st.clipboard.clone(),
                st.phrases.clone(),
                st.editing
                    .as_ref()
                    .map(|e| (e.id.is_none(), e.error.clone(), e.focus)),
            ),
            Err(_) => (0, 0, PanelHit::None, false, Vec::new(), Vec::new(), None),
        }
    };
    let _ = f;
    let editing = edit_meta.is_some();

    // 顶部页签（编辑态置灰，避免切换页签丢掉正在输入的内容）
    for (i, (title, (l, r))) in [("剪贴板", PANEL_TAB_CLIP), ("常用语", PANEL_TAB_PHRASE)]
        .iter()
        .enumerate()
    {
        let selected = tab == i && !editing;
        s_round(
            hdc,
            *l,
            8,
            *r,
            36,
            8,
            if selected { C_ACCENT_SOFT() } else { C_BG() },
            if selected { C_ACCENT() } else { C_BORDER() },
        );
        s_text(
            hdc,
            if selected { res.f_body_bold } else { res.f_body },
            if selected {
                C_ACCENT()
            } else if editing {
                C_DISABLED()
            } else {
                C_TEXT2()
            },
            *l,
            8,
            *r,
            36,
            title,
            T_CENTER,
        );
    }
    let header_hint = match &edit_meta {
        Some((true, _, _)) => "新增常用语",
        Some((false, _, _)) => "修改常用语",
        None => "Ctrl+Alt+V",
    };
    s_text(
        hdc,
        res.f_small,
        C_MUTED(),
        PANEL_W - 132,
        8,
        PANEL_W - 12,
        36,
        header_hint,
        T_CENTER,
    );
    fill_rect_color(hdc, 0, PANEL_HEADER_H - 1, PANEL_W, PANEL_HEADER_H, C_BORDER());

    // 编辑态：列表区域换成内联表单（真正的输入由内嵌 EDIT 子控件承担）
    if let Some((_, error, focus)) = edit_meta.as_ref() {
        let text_focus = *focus == 1;
        let alias_focus = *focus == 2;
        s_text(hdc, res.f_body, C_TEXT2(), 18, 58, PANEL_W - 18, 80, "正文", T_LINE);
        let (tl, tt, tr, tb) = PHRASE_TEXT_FRAME;
        s_round(
            hdc,
            tl,
            tt,
            tr,
            tb,
            8,
            C_CARD(),
            if text_focus { C_ACCENT() } else { C_INPUT_BORDER() },
        );
        if text_focus {
            s_round(hdc, tl + 1, tt + 1, tr - 1, tb - 1, 7, C_CARD(), C_ACCENT());
        }
        s_text(
            hdc,
            res.f_body,
            C_TEXT2(),
            18,
            142,
            PANEL_W - 18,
            164,
            "别名（可选）",
            T_LINE,
        );
        let (al, at, ar, ab) = PHRASE_ALIAS_FRAME;
        s_round(
            hdc,
            al,
            at,
            ar,
            ab,
            8,
            C_CARD(),
            if alias_focus { C_ACCENT() } else { C_INPUT_BORDER() },
        );
        if alias_focus {
            s_round(hdc, al + 1, at + 1, ar - 1, ab - 1, 7, C_CARD(), C_ACCENT());
        }
        s_text(
            hdc,
            res.f_small,
            C_MUTED(),
            18,
            218,
            PANEL_W - 18,
            240,
            "设置别名后，列表中只显示别名，不显示正文",
            T_LINE,
        );
        if let Some(err) = error {
            s_text(
                hdc,
                res.f_small,
                C_DANGER(),
                18,
                250,
                PANEL_W - 18,
                274,
                err,
                T_LINE,
            );
        }
    } else {
        // 列表
        let list_top = PANEL_HEADER_H;
        let list_bottom = PANEL_H - PANEL_FOOTER_H;
        let count = if tab == 0 { clipboard.len() } else { phrases.len() };
        if count == 0 {
            let hint = if tab == 0 {
                "还没有剪贴板记录\n复制文字后会自动记录到这里"
            } else {
                "还没有常用语\n点左下角「＋ 新增」添加一条"
            };
            s_text(
                hdc,
                res.f_body,
                C_MUTED(),
                16,
                list_top + 100,
                PANEL_W - 16,
                list_bottom - 60,
                hint,
                DT_CENTER | DT_WORDBREAK,
            );
        } else {
            for rel in 0..PANEL_VISIBLE_ROWS {
                let idx = scroll + rel;
                if idx >= count {
                    break;
                }
                let y = list_top + rel as i32 * PANEL_ROW_H;
                let row_hover = hover == PanelHit::Row(idx)
                    || matches!(hover, PanelHit::RowAction(i, _) if i == idx);
                s_round(
                    hdc,
                    8,
                    y + 3,
                    PANEL_W - 8,
                    y + PANEL_ROW_H - 3,
                    8,
                    if row_hover { C_ACCENT_SOFT() } else { C_CARD() },
                    C_BORDER(),
                );
                if tab == 0 {
                    let e = &clipboard[idx];
                    // 从其他设备同步过来的条目显示来源标识（本机新增的不显示）
                    let badge = e
                        .source
                        .as_deref()
                        .filter(|s| !s.is_empty() && *s != "Windows");
                    let text_right = if badge.is_some() {
                        PANEL_W - 150
                    } else {
                        PANEL_W - 96
                    };
                    s_text(
                        hdc,
                        res.f_body,
                        if e.pinned { C_ACCENT() } else { C_TEXT() },
                        18,
                        y + 4,
                        text_right,
                        y + PANEL_ROW_H - 4,
                        &e.text,
                        DT_WORDBREAK | DT_END_ELLIPSIS,
                    );
                    if let Some(badge) = badge {
                        s_round(
                            hdc,
                            PANEL_W - 146,
                            y + 7,
                            PANEL_W - 100,
                            y + 25,
                            6,
                            C_ACCENT_SOFT(),
                            C_ACCENT(),
                        );
                        s_text(
                            hdc,
                            res.f_small,
                            C_ACCENT(),
                            PANEL_W - 146,
                            y + 7,
                            PANEL_W - 100,
                            y + 25,
                            badge,
                            T_CENTER,
                        );
                    }
                    let pin_hover = hover == PanelHit::RowAction(idx, 1);
                    s_round(
                        hdc,
                        PANEL_W - 90,
                        y + 12,
                        PANEL_W - 52,
                        y + 40,
                        6,
                        if pin_hover { C_HOVER() } else { C_BG() },
                        C_BORDER(),
                    );
                    s_text(
                        hdc,
                        res.f_small,
                        if pin_hover { C_ACCENT() } else { C_TEXT2() },
                        PANEL_W - 90,
                        y + 12,
                        PANEL_W - 52,
                        y + 40,
                        if e.pinned { "解锁" } else { "锁定" },
                        T_CENTER,
                    );
                    let del_hover = hover == PanelHit::RowAction(idx, 2);
                    s_round(
                        hdc,
                        PANEL_W - 48,
                        y + 12,
                        PANEL_W - 14,
                        y + 40,
                        6,
                        if del_hover { C_DANGER_SOFT() } else { C_BG() },
                        C_BORDER(),
                    );
                    s_text(
                        hdc,
                        res.f_small,
                        if del_hover { C_DANGER() } else { C_TEXT2() },
                        PANEL_W - 48,
                        y + 12,
                        PANEL_W - 14,
                        y + 40,
                        "删除",
                        T_CENTER,
                    );
                } else {
                    let p = &phrases[idx];
                    s_text(
                        hdc,
                        res.f_body,
                        C_TEXT(),
                        18,
                        y + 4,
                        PANEL_W - 96,
                        y + PANEL_ROW_H - 4,
                        panel_phrase_title(p),
                        T_LINE,
                    );
                    let edit_hover = hover == PanelHit::RowAction(idx, 1);
                    s_round(
                        hdc,
                        PANEL_W - 90,
                        y + 12,
                        PANEL_W - 52,
                        y + 40,
                        6,
                        if edit_hover { C_HOVER() } else { C_BG() },
                        C_BORDER(),
                    );
                    s_text(
                        hdc,
                        res.f_small,
                        if edit_hover { C_ACCENT() } else { C_TEXT2() },
                        PANEL_W - 90,
                        y + 12,
                        PANEL_W - 52,
                        y + 40,
                        "修改",
                        T_CENTER,
                    );
                    let del_hover = hover == PanelHit::RowAction(idx, 2);
                    s_round(
                        hdc,
                        PANEL_W - 48,
                        y + 12,
                        PANEL_W - 14,
                        y + 40,
                        6,
                        if del_hover { C_DANGER_SOFT() } else { C_BG() },
                        C_BORDER(),
                    );
                    s_text(
                        hdc,
                        res.f_small,
                        if del_hover { C_DANGER() } else { C_TEXT2() },
                        PANEL_W - 48,
                        y + 12,
                        PANEL_W - 14,
                        y + 40,
                        "删除",
                        T_CENTER,
                    );
                }
            }
            // 滚动条（内容超过一屏时）
            if count > PANEL_VISIBLE_ROWS {
                let track_top = list_top + 8;
                let track_bottom = list_bottom - 8;
                let track_h = track_bottom - track_top;
                let thumb_h = (track_h as usize * PANEL_VISIBLE_ROWS / count).max(24) as i32;
                let max_scroll = panel_max_scroll_rows_from_count(count);
                let thumb_y = track_top
                    + ((track_h - thumb_h) * scroll as i32 / max_scroll.max(1) as i32);
                s_round(hdc, PANEL_W - 6, track_top, PANEL_W - 3, track_bottom, 2, C_BG(), C_BG());
                s_round(hdc, PANEL_W - 6, thumb_y, PANEL_W - 3, thumb_y + thumb_h, 2, C_INPUT_BORDER(), C_INPUT_BORDER());
            }
        }
    }

    // 底栏
    let footer_y = PANEL_H - PANEL_FOOTER_H;
    fill_rect_color(hdc, 0, footer_y, PANEL_W, footer_y + 1, C_BORDER());
    if editing {
        let save_hover = hover == PanelHit::SavePhrase;
        s_round(
            hdc,
            PANEL_FOOTER_LEFT.0,
            footer_y + 7,
            PANEL_FOOTER_LEFT.1,
            footer_y + 33,
            6,
            if save_hover { C_ACCENT_DARK() } else { C_ACCENT() },
            if save_hover { C_ACCENT_DARK() } else { C_ACCENT() },
        );
        s_text(
            hdc,
            res.f_small,
            C_ON_ACCENT(),
            PANEL_FOOTER_LEFT.0,
            footer_y + 7,
            PANEL_FOOTER_LEFT.1,
            footer_y + 33,
            "保存",
            T_CENTER,
        );
        let cancel_hover = hover == PanelHit::CancelEdit;
        s_round(
            hdc,
            PANEL_FOOTER_CLOSE.0,
            footer_y + 7,
            PANEL_FOOTER_CLOSE.1,
            footer_y + 33,
            6,
            if cancel_hover { C_HOVER() } else { C_BG() },
            C_BORDER(),
        );
        s_text(
            hdc,
            res.f_small,
            if cancel_hover { C_ACCENT() } else { C_TEXT2() },
            PANEL_FOOTER_CLOSE.0,
            footer_y + 7,
            PANEL_FOOTER_CLOSE.1,
            footer_y + 33,
            "取消",
            T_CENTER,
        );
    } else {
        let left_disabled = tab == 0 && clipboard.is_empty();
        let left_hover = (tab == 0 && hover == PanelHit::Clear)
            || (tab == 1 && hover == PanelHit::AddPhrase);
        let left_title = if tab == 0 {
            if clear_armed {
                "确认清空"
            } else {
                "清空"
            }
        } else {
            "＋ 新增"
        };
        s_round(
            hdc,
            PANEL_FOOTER_LEFT.0,
            footer_y + 7,
            PANEL_FOOTER_LEFT.1,
            footer_y + 33,
            6,
            if left_hover && !left_disabled {
                C_ACCENT_SOFT()
            } else {
                C_BG()
            },
            C_BORDER(),
        );
        s_text(
            hdc,
            res.f_small,
            if left_disabled {
                C_DISABLED()
            } else if clear_armed {
                C_DANGER()
            } else if left_hover {
                C_ACCENT()
            } else {
                C_TEXT()
            },
            PANEL_FOOTER_LEFT.0,
            footer_y + 7,
            PANEL_FOOTER_LEFT.1,
            footer_y + 33,
            left_title,
            T_CENTER,
        );
        let close_hover = hover == PanelHit::Close;
        s_round(
            hdc,
            PANEL_FOOTER_CLOSE.0,
            footer_y + 7,
            PANEL_FOOTER_CLOSE.1,
            footer_y + 33,
            6,
            if close_hover { C_HOVER() } else { C_BG() },
            C_BORDER(),
        );
        s_text(
            hdc,
            res.f_small,
            if close_hover { C_ACCENT() } else { C_TEXT2() },
            PANEL_FOOTER_CLOSE.0,
            footer_y + 7,
            PANEL_FOOTER_CLOSE.1,
            footer_y + 33,
            "关闭",
            T_CENTER,
        );
        let count_text = if tab == 0 {
            let pinned = clipboard.iter().filter(|e| e.pinned).count();
            if pinned > 0 {
                format!("共 {} 条 · {} 条锁定", clipboard.len(), pinned)
            } else {
                format!("共 {} 条", clipboard.len())
            }
        } else {
            format!("共 {} 条", phrases.len())
        };
        s_text(
            hdc,
            res.f_small,
            C_MUTED(),
            106,
            footer_y,
            PANEL_W - 70,
            footer_y + PANEL_FOOTER_H,
            &count_text,
            T_LINE,
        );
    }

    BitBlt(
        hdc_screen,
        0,
        0,
        sc_settings(PANEL_W),
        sc_settings(PANEL_H),
        hdc,
        0,
        0,
        SRCCOPY,
    );
    SelectObject(hdc, old_bm);
    DeleteObject(hbm);
    DeleteDC(hdc);
    EndPaint(hwnd, &ps);
    set_ui_scale(prev_scale);
}

fn panel_max_scroll_rows_from_count(count: usize) -> usize {
    count.saturating_sub(PANEL_VISIBLE_ROWS)
}

/// 面板内联常用语编辑：创建内嵌在面板里的 EDIT 子控件（标准控件，保留系统输入法组合能力）。
unsafe fn create_phrase_edit_control(panel: isize, id: isize) -> isize {
    let h_inst = GetModuleHandleW(null());
    let cls = to_wide("EDIT");
    let empty = to_wide("");
    let hwnd = CreateWindowExW(
        0,
        cls.as_ptr(),
        empty.as_ptr(),
        WS_CHILD | ES_AUTOHSCROLL | WS_TABSTOP,
        sc_settings(PHRASE_EDIT_X),
        sc_settings(PHRASE_TEXT_EDIT_Y),
        sc_settings(PHRASE_EDIT_W),
        sc_settings(PHRASE_EDIT_H),
        panel,
        id,
        h_inst,
        null(),
    );
    if hwnd != 0 {
        let font = sres().f_body;
        if font != 0 {
            SendMessageW(hwnd, WM_SETFONT, font as usize, 1);
        }
    }
    hwnd
}

unsafe fn ensure_phrase_edit_controls(panel: isize) -> (isize, isize) {
    let mut text = PHRASE_EDIT_TEXT_HWND.load(Ordering::Relaxed);
    if text == 0 || IsWindow(text) == 0 {
        text = create_phrase_edit_control(panel, ID_PHRASE_EDT_TEXT);
        PHRASE_EDIT_TEXT_HWND.store(text, Ordering::Relaxed);
    }
    let mut alias = PHRASE_EDIT_ALIAS_HWND.load(Ordering::Relaxed);
    if alias == 0 || IsWindow(alias) == 0 {
        alias = create_phrase_edit_control(panel, ID_PHRASE_EDT_ALIAS);
        PHRASE_EDIT_ALIAS_HWND.store(alias, Ordering::Relaxed);
    }
    (text, alias)
}

unsafe fn layout_phrase_edit_controls() {
    let text = PHRASE_EDIT_TEXT_HWND.load(Ordering::Relaxed);
    if text != 0 {
        SetWindowPos(
            text,
            0,
            sc_settings(PHRASE_EDIT_X),
            sc_settings(PHRASE_TEXT_EDIT_Y),
            sc_settings(PHRASE_EDIT_W),
            sc_settings(PHRASE_EDIT_H),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    let alias = PHRASE_EDIT_ALIAS_HWND.load(Ordering::Relaxed);
    if alias != 0 {
        SetWindowPos(
            alias,
            0,
            sc_settings(PHRASE_EDIT_X),
            sc_settings(PHRASE_ALIAS_EDIT_Y),
            sc_settings(PHRASE_EDIT_W),
            sc_settings(PHRASE_EDIT_H),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// 在面板内进入常用语新增 / 修改态：表单位于面板列表区域，不再弹出独立窗口。
unsafe fn open_phrase_editor(editing: Option<ime_tsf_win::sync::PcPhrase>) {
    let panel = PANEL_HWND.load(Ordering::Relaxed);
    if panel == 0 {
        return;
    }
    let (text_hwnd, alias_hwnd) = ensure_phrase_edit_controls(panel);
    if text_hwnd == 0 || alias_hwnd == 0 {
        return;
    }
    layout_phrase_edit_controls();
    let id = editing.as_ref().map(|p| p.id.clone());
    let text = editing.as_ref().map(|p| p.text.clone()).unwrap_or_default();
    let alias = editing
        .as_ref()
        .and_then(|p| p.alias.clone())
        .unwrap_or_default();
    // 已经在编辑时沿用最初的 prev_fg，避免把面板自身当成还原目标
    let prev_fg = PANEL_STATE
        .lock()
        .ok()
        .and_then(|st| st.editing.as_ref().map(|e| e.prev_fg))
        .unwrap_or_else(|| GetForegroundWindow());
    if let Ok(mut st) = PANEL_STATE.lock() {
        st.editing = Some(PhraseEditState {
            id,
            prev_fg,
            error: None,
            focus: 1,
        });
        st.hover = PanelHit::None;
        st.clear_armed_at = 0;
    }
    set_ctrl_text(text_hwnd, &text);
    set_ctrl_text(alias_hwnd, &alias);
    ShowWindow(text_hwnd, SW_SHOW);
    ShowWindow(alias_hwnd, SW_SHOW);
    ShowWindow(panel, SW_SHOW);
    // 编辑期间临时去掉 WS_EX_NOACTIVATE：面板平时无焦点点击上屏，编辑时必须能正常激活、
    // 让内嵌 EDIT 拿到键盘焦点（退出编辑时在 end_phrase_edit 恢复）。
    let ex = GetWindowLongPtrW(panel, GWL_EXSTYLE);
    SetWindowLongPtrW(panel, GWL_EXSTYLE, ex & !(WS_EX_NOACTIVATE as isize));
    SetForegroundWindow(panel);
    SetFocus(text_hwnd);
    // 修改已有条目时全选正文，方便直接覆盖；新增时为空，无副作用
    SendMessageW(text_hwnd, 0x00B1 /* EM_SETSEL */, 0, -1);
    InvalidateRect(panel, null(), 0);
}

/// 退出内联编辑态：隐藏输入子控件并清理状态；需要时把焦点还原给进入编辑前的窗口。
unsafe fn end_phrase_edit(restore_focus: bool) {
    let (was_editing, prev_fg) = match PANEL_STATE.lock() {
        Ok(mut st) => match st.editing.take() {
            Some(e) => (true, e.prev_fg),
            None => (false, 0),
        },
        Err(_) => (false, 0),
    };
    let text = PHRASE_EDIT_TEXT_HWND.load(Ordering::Relaxed);
    let alias = PHRASE_EDIT_ALIAS_HWND.load(Ordering::Relaxed);
    if text != 0 {
        ShowWindow(text, SW_HIDE);
    }
    if alias != 0 {
        ShowWindow(alias, SW_HIDE);
    }
    let panel = PANEL_HWND.load(Ordering::Relaxed);
    if panel != 0 {
        if was_editing {
            let ex = GetWindowLongPtrW(panel, GWL_EXSTYLE);
            SetWindowLongPtrW(panel, GWL_EXSTYLE, ex | (WS_EX_NOACTIVATE as isize));
        }
        InvalidateRect(panel, null(), 0);
        if restore_focus && was_editing {
            if prev_fg != 0
                && prev_fg != panel
                && IsWindow(prev_fg) != 0
                && GetForegroundWindow() == panel
            {
                SetForegroundWindow(prev_fg);
            }
        }
    }
}

unsafe fn panel_cancel_phrase_edit() {
    end_phrase_edit(true);
}

unsafe fn panel_focus_next_edit_field() {
    let text = PHRASE_EDIT_TEXT_HWND.load(Ordering::Relaxed);
    let alias = PHRASE_EDIT_ALIAS_HWND.load(Ordering::Relaxed);
    if text == 0 || alias == 0 {
        return;
    }
    let focus = PANEL_STATE
        .lock()
        .ok()
        .and_then(|st| st.editing.as_ref().map(|e| e.focus))
        .unwrap_or(0);
    if focus == 1 {
        SetFocus(alias);
    } else {
        SetFocus(text);
    }
}

unsafe fn panel_save_phrase_edit() {
    let panel = PANEL_HWND.load(Ordering::Relaxed);
    let text_hwnd = PHRASE_EDIT_TEXT_HWND.load(Ordering::Relaxed);
    let alias_hwnd = PHRASE_EDIT_ALIAS_HWND.load(Ordering::Relaxed);
    let text = get_ctrl_text(text_hwnd);
    let alias_raw = get_ctrl_text(alias_hwnd);
    if text.trim().is_empty() {
        if let Ok(mut st) = PANEL_STATE.lock() {
            if let Some(e) = st.editing.as_mut() {
                e.error = Some("正文不能为空".to_string());
            }
        }
        if panel != 0 {
            InvalidateRect(panel, null(), 0);
        }
        if text_hwnd != 0 {
            SetFocus(text_hwnd);
        }
        return;
    }
    let alias = if alias_raw.trim().is_empty() {
        None
    } else {
        Some(alias_raw.as_str())
    };
    let editing_id = PANEL_STATE
        .lock()
        .ok()
        .and_then(|st| st.editing.as_ref().and_then(|e| e.id.clone()));
    let ok = if let Some(edit_id) = editing_id {
        ime_tsf_win::sync::update_phrase(&edit_id, &text, alias)
    } else {
        ime_tsf_win::sync::add_phrase(&text, alias).is_some()
    };
    if !ok {
        if let Ok(mut st) = PANEL_STATE.lock() {
            if let Some(e) = st.editing.as_mut() {
                e.error = Some("保存失败：正文为空或常用语已达 200 条上限".to_string());
            }
        }
        if panel != 0 {
            InvalidateRect(panel, null(), 0);
        }
        return;
    }
    panel_reload_data();
    mark_auto_sync_dirty();
    end_phrase_edit(true);
    if panel != 0 {
        InvalidateRect(panel, null(), 0);
    }
}

unsafe extern "system" fn wnd_proc_clip_panel(
    hwnd: isize,
    msg: u32,
    w_param: usize,
    l_param: isize,
) -> isize {
    match msg {
        WM_MOUSEACTIVATE => {
            // 编辑态需要键盘焦点输入常用语；平时保持无焦点点击上屏
            let editing = PANEL_STATE
                .lock()
                .ok()
                .map(|st| st.editing.is_some())
                .unwrap_or(false);
            if editing {
                1 /* MA_ACTIVATE */
            } else {
                MA_NOACTIVATE
            }
        }
        WM_ERASEBKGND => 1,
        WM_CTLCOLOREDIT => {
            SetBkColor(w_param as isize, C_CARD());
            SetTextColor(w_param as isize, C_TEXT());
            let br = sres().br_white;
            if br != 0 {
                br
            } else {
                GetStockObject(0 /* WHITE_BRUSH */)
            }
        }
        WM_COMMAND => {
            let id = (w_param & 0xFFFF) as isize;
            let code = (w_param >> 16) & 0xFFFF;
            if id == ID_PHRASE_EDT_TEXT || id == ID_PHRASE_EDT_ALIAS {
                let field: u8 = if id == ID_PHRASE_EDT_TEXT { 1 } else { 2 };
                if code == EN_SETFOCUS {
                    if let Ok(mut st) = PANEL_STATE.lock() {
                        if let Some(e) = st.editing.as_mut() {
                            e.focus = field;
                        }
                    }
                    InvalidateRect(hwnd, null(), 0);
                } else if code == EN_KILLFOCUS {
                    if let Ok(mut st) = PANEL_STATE.lock() {
                        if let Some(e) = st.editing.as_mut() {
                            if e.focus == field {
                                e.focus = 0;
                            }
                        }
                    }
                    InvalidateRect(hwnd, null(), 0);
                } else if code == 0x0300 /* EN_CHANGE */ {
                    let had_error = PANEL_STATE
                        .lock()
                        .ok()
                        .and_then(|mut st| st.editing.as_mut().and_then(|e| e.error.take()))
                        .is_some();
                    if had_error {
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
            }
            0
        }
        WM_APP_PANEL_REFRESH => {
            panel_reload_data();
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_APP_HIDE_PANEL => {
            hide_clip_panel();
            0
        }
        0x0113 /* WM_TIMER */ if w_param == PANEL_CLEAR_TIMER_ID => {
            KillTimer(hwnd, PANEL_CLEAR_TIMER_ID);
            if let Ok(mut st) = PANEL_STATE.lock() {
                st.clear_armed_at = 0;
            }
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_MOUSEMOVE => {
            let x = to_logical((l_param & 0xFFFF) as i16 as i32);
            let y = to_logical(((l_param >> 16) & 0xFFFF) as i16 as i32);
            let hit = PANEL_STATE
                .lock()
                .ok()
                .map(|st| panel_hit_at(&st, x, y))
                .unwrap_or(PanelHit::None);
            track_mouse_leave(hwnd);
            let changed = if let Ok(mut st) = PANEL_STATE.lock() {
                if st.hover != hit {
                    st.hover = hit;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if changed {
                InvalidateRect(hwnd, null(), 0);
            }
            let cursor_id = if hit == PanelHit::None { 32512 } else { 32649 };
            SetCursor(LoadCursorW(0, cursor_id as *const u16));
            0
        }
        WM_MOUSELEAVE => {
            let changed = if let Ok(mut st) = PANEL_STATE.lock() {
                if st.hover != PanelHit::None {
                    st.hover = PanelHit::None;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if changed {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_LBUTTONDOWN => {
            LAST_OWN_UI_CLICK_MS.store(mono_ms(), Ordering::Relaxed);
            let x = to_logical((l_param & 0xFFFF) as i16 as i32);
            let y = to_logical(((l_param >> 16) & 0xFFFF) as i16 as i32);
            let (hit, tab) = {
                let guard = PANEL_STATE.lock();
                match guard.as_ref() {
                    Ok(st) => (panel_hit_at(st, x, y), st.tab),
                    Err(_) => (PanelHit::None, 0),
                }
            };
            match hit {
                PanelHit::Tab(i) => {
                    if let Ok(mut st) = PANEL_STATE.lock() {
                        st.tab = i.min(1);
                        st.scroll_rows = 0;
                        st.hover = PanelHit::None;
                        st.clear_armed_at = 0;
                    }
                    InvalidateRect(hwnd, null(), 0);
                }
                PanelHit::Close => hide_clip_panel(),
                PanelHit::Clear => {
                    let (empty, armed) = PANEL_STATE
                        .lock()
                        .ok()
                        .map(|st| (st.clipboard.is_empty(), st.clear_armed_at != 0))
                        .unwrap_or((true, false));
                    if empty {
                        return 0;
                    }
                    if armed {
                        ime_tsf_win::sync::clear_clipboard_unpinned();
                        mark_auto_sync_dirty();
                        panel_reload_data();
                        if let Ok(mut st) = PANEL_STATE.lock() {
                            st.clear_armed_at = 0;
                        }
                        KillTimer(hwnd, PANEL_CLEAR_TIMER_ID);
                    } else if let Ok(mut st) = PANEL_STATE.lock() {
                        st.clear_armed_at = 1;
                    }
                    if !armed {
                        SetTimer(hwnd, PANEL_CLEAR_TIMER_ID, 3000, null());
                    }
                    InvalidateRect(hwnd, null(), 0);
                }
                PanelHit::AddPhrase => open_phrase_editor(None),
                PanelHit::SavePhrase => panel_save_phrase_edit(),
                PanelHit::CancelEdit => panel_cancel_phrase_edit(),
                PanelHit::Row(idx) => {
                    let text = PANEL_STATE.lock().ok().and_then(|st| {
                        if st.tab == 0 {
                            st.clipboard.get(idx).map(|e| e.text.clone())
                        } else {
                            st.phrases.get(idx).map(|p| p.text.clone())
                        }
                    });
                    if let Some(text) = text {
                        hide_clip_panel();
                        send_unicode_text(&text);
                    }
                }
                PanelHit::RowAction(idx, action) => {
                    if action == 1 {
                        if tab == 0 {
                            let id = PANEL_STATE
                                .lock()
                                .ok()
                                .and_then(|st| st.clipboard.get(idx).map(|e| e.id.clone()));
                            if let Some(id) = id {
                                let _ = ime_tsf_win::sync::toggle_clipboard_pin(&id);
                                mark_auto_sync_dirty();
                                panel_reload_data();
                            }
                        } else {
                            let phrase = PANEL_STATE
                                .lock()
                                .ok()
                                .and_then(|st| st.phrases.get(idx).cloned());
                            if let Some(phrase) = phrase {
                                open_phrase_editor(Some(phrase));
                            }
                        }
                    } else if action == 2 {
                        if tab == 0 {
                            let id = PANEL_STATE
                                .lock()
                                .ok()
                                .and_then(|st| st.clipboard.get(idx).map(|e| e.id.clone()));
                            if let Some(id) = id {
                                ime_tsf_win::sync::delete_clipboard(&id);
                                mark_auto_sync_dirty();
                                panel_reload_data();
                            }
                        } else {
                            let id = PANEL_STATE
                                .lock()
                                .ok()
                                .and_then(|st| st.phrases.get(idx).map(|p| p.id.clone()));
                            if let Some(id) = id {
                                ime_tsf_win::sync::delete_phrase(&id);
                                mark_auto_sync_dirty();
                                panel_reload_data();
                            }
                        }
                    }
                    InvalidateRect(hwnd, null(), 0);
                }
                PanelHit::None => {}
            }
            0
        }
        WM_PAINT => {
            paint_clip_panel(hwnd);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

/// 右下角常驻悬浮状态栏窗口过程（支持工作区边界防越界、防下沉任务栏、贴边自动收缩悬浮球）
unsafe extern "system" fn wnd_proc_status(
    hwnd: isize,
    msg: u32,
    w_param: usize,
    l_param: isize,
) -> isize {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE,
        WM_ERASEBKGND => 1,
        0x0113 /* WM_TIMER */ if w_param == STATUS_VIS_TIMER_ID => {
            update_status_bar_visibility(hwnd);
            0
        }
        0x0113 /* WM_TIMER */ if w_param == AUTO_SYNC_TIMER_ID => {
            auto_sync_tick();
            0
        }
        WM_APP_AI_READY => {
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    st.session.refresh_candidates_after_ai();
                }
            }
            sync_ui_windows();
            0
        }
        WM_APP_TSF_SYNC => {
            let mut commits = Vec::new();
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    if !st.pending_tsf_commits.is_empty() {
                        commits = std::mem::take(&mut st.pending_tsf_commits);
                    }
                }
            }
            for (txt, delta) in commits {
                send_unicode_text(&txt);
                if delta != 0 {
                    send_vk_tap(if delta < 0 { 0x25 } else { 0x27 });
                }
            }
            sync_ui_windows();
            0
        }
        WM_APP_OPEN_SETTINGS => {
            show_settings_window();
            0
        }
        WM_APP_TSF_CANCEL_COMPOSITION => {
            // 宿主进程内 TSF 焦点丢失：只取消输入，不改 Tip 激活状态。
            // 只处理当前组合所属进程发来的取消，别让后台窗口/旧进程的焦点事件误关候选栏。
            let sender_pid = w_param as u32;
            let owner = COMPOSITION_OWNER_PID.load(Ordering::Relaxed);
            if sender_pid == 0 || owner == 0 || sender_pid == owner {
                if let Ok(mut guard) = GLOBAL_STATE.lock() {
                    if let Some(st) = guard.as_mut() {
                        cancel_composition_state(st);
                        reset_candidate_anchor(st);
                    }
                }
                INPROC_ANCHOR_VALID.store(false, Ordering::Relaxed);
                COMPOSITION_OWNER_PID.store(0, Ordering::Relaxed);
                sync_ui_windows();
            }
            0
        }
        WM_APP_TSF_TIP_STATE => {
            let active = w_param != 0;
            let pid = l_param as u32;
            note_tip_state(pid, active);
            if !active {
                let owner = COMPOSITION_OWNER_PID.load(Ordering::Relaxed);
                if pid == 0 || owner == 0 || pid == owner {
                    if let Ok(mut guard) = GLOBAL_STATE.lock() {
                        if let Some(st) = guard.as_mut() {
                            cancel_composition_state(st);
                            reset_candidate_anchor(st);
                        }
                    }
                    INPROC_ANCHOR_VALID.store(false, Ordering::Relaxed);
                    COMPOSITION_OWNER_PID.store(0, Ordering::Relaxed);
                }
            }
            update_status_bar_visibility(hwnd);
            sync_ui_windows();
            0
        }
        WM_APP_TSF_SHIFT_ARMED => {
            TSF_SHIFT_ARMED_PID.store(l_param as u32, Ordering::Relaxed);
            TSF_SHIFT_ARMED_AT_MS.store(mono_ms(), Ordering::Relaxed);
            0
        }
        WM_CLIPBOARDUPDATE => {
            spawn_clipboard_ingest(false);
            0
        }
        0x0113 /* WM_TIMER */ if w_param == STATUS_AUTOHIDE_TIMER_ID => {
            // 贴边停留到时：鼠标仍悬停或正在拖动则继续等待，否则收缩为贴边小方块
            KillTimer(hwnd, STATUS_AUTOHIDE_TIMER_ID);
            if STATUS_COLLAPSED.load(Ordering::Relaxed) {
                return 0;
            }
            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            GetWindowRect(hwnd, &mut rc);
            let hovered = pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom;
            let mut rearm = false;
            let mut need_sync = false;
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    if hovered || st.dragging_status.is_some() {
                        rearm = true;
                    } else {
                        let side = status_edge_side(st.status_pos);
                        if side != 0 {
                            st.status_pos = collapse_status_to_orb(st.status_pos, side);
                            st.status_hover = StatusHitZone::None;
                            need_sync = true;
                        }
                    }
                }
            }
            if rearm {
                SetTimer(hwnd, STATUS_AUTOHIDE_TIMER_ID, STATUS_AUTOHIDE_DELAY_MS, null());
            }
            if need_sync {
                sync_ui_windows();
            }
            0
        }
        WM_MOUSEMOVE => {
            let x = (l_param & 0xFFFF) as i16 as i32;
            let y = ((l_param >> 16) & 0xFFFF) as i16 as i32;
            let zone = hit_test_status(x, y);
            let mut move_win: Option<(i32, i32, i32, i32)> = None;
            track_mouse_leave(hwnd);

            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    if let Some((dx, dy)) = st.dragging_status {
                        if (GetAsyncKeyState(0x01) as u16 & 0x8000) != 0 {
                            let mut pt = POINT { x: 0, y: 0 };
                            GetCursorPos(&mut pt);
                            let sx = STATUS_DRAG_START_X.load(Ordering::Relaxed);
                            let sy = STATUS_DRAG_START_Y.load(Ordering::Relaxed);
                            if (pt.x - sx).abs() + (pt.y - sy).abs() >= 4 {
                                st.status_drag_moved = true;
                            }
                            if STATUS_COLLAPSED.load(Ordering::Relaxed) {
                                if st.status_drag_moved {
                                    // 拖动贴边小方块：立即展开成完整状态栏并继续跟随鼠标拖动
                                    STATUS_COLLAPSED.store(false, Ordering::Relaxed);
                                    STATUS_DOCK_SIDE.store(0, Ordering::Relaxed);
                                    let w = current_status_width();
                                    let np = clamp_to_work_area(
                                        pt.x - S_GRIP_R / 2,
                                        pt.y - STATUS_H / 2,
                                        w,
                                        STATUS_H,
                                    );
                                    st.status_pos = np;
                                    st.dragging_status = Some((pt.x - np.0, pt.y - np.1));
                                    move_win = Some((np.0, np.1, w, STATUS_H));
                                }
                            } else {
                                let (w, h) = current_status_size();
                                st.status_pos = clamp_to_work_area(pt.x - dx, pt.y - dy, w, h);
                                move_win = Some((st.status_pos.0, st.status_pos.1, w, h));
                            }
                        } else {
                            if st.status_drag_moved && !STATUS_COLLAPSED.load(Ordering::Relaxed) {
                                st.persistent_cfg.status_bar_pos = Some(st.status_pos);
                                let cfg_snapshot = st.persistent_cfg.clone();
                                std::thread::spawn(move || {
                                    let _ = cfg_snapshot.save();
                                });
                            }
                            st.dragging_status = None;
                            st.status_drag_moved = false;
                        }
                    }
                    if st.status_hover != zone {
                        st.status_hover = zone;
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
            }
            if let Some((nx, ny, w, h)) = move_win {
                SetWindowPos(hwnd, HWND_TOPMOST, nx, ny, w, h, SWP_NOACTIVATE);
                InvalidateRect(hwnd, null(), 0);
            }
            let cursor_id = if STATUS_COLLAPSED.load(Ordering::Relaxed) {
                32649
            } else {
                match zone {
                    StatusHitZone::None => 32512,
                    StatusHitZone::DragArea => 32646, // IDC_SIZEALL
                    _ => 32649,
                }
            };
            SetCursor(LoadCursorW(0, cursor_id as *const u16));
            0
        }
        WM_MOUSELEAVE => {
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    if st.status_hover != StatusHitZone::None {
                        st.status_hover = StatusHitZone::None;
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
            }
            0
        }
        WM_CAPTURECHANGED => {
            let mut save_cfg: Option<ImePersistentConfig> = None;
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    if st.dragging_status.is_some()
                        && st.status_drag_moved
                        && !STATUS_COLLAPSED.load(Ordering::Relaxed)
                    {
                        st.persistent_cfg.status_bar_pos = Some(st.status_pos);
                        save_cfg = Some(st.persistent_cfg.clone());
                    }
                    st.dragging_status = None;
                    st.status_drag_moved = false;
                }
            }
            if let Some(cfg_snapshot) = save_cfg {
                std::thread::spawn(move || {
                    let _ = cfg_snapshot.save();
                });
            }
            0
        }
        WM_LBUTTONUP => {
            let mut need_sync = false;
            let mut arm_pos: Option<(i32, i32)> = None;
            let mut save_cfg: Option<ImePersistentConfig> = None;
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    let was_dragging = st.dragging_status.is_some();
                    let moved = st.status_drag_moved;
                    st.dragging_status = None;
                    st.status_drag_moved = false;
                    if was_dragging && !moved && STATUS_COLLAPSED.load(Ordering::Relaxed) {
                        // 单击贴边小方块：展开为完整状态栏（仍贴在原来的边上，可继续拖动）
                        st.status_pos = expand_status_from_orb(st.status_pos);
                        need_sync = true;
                        arm_pos = Some(st.status_pos);
                    } else if was_dragging {
                        arm_pos = Some(st.status_pos);
                        if moved && !STATUS_COLLAPSED.load(Ordering::Relaxed) {
                            st.persistent_cfg.status_bar_pos = Some(st.status_pos);
                            save_cfg = Some(st.persistent_cfg.clone());
                        }
                    }
                }
            }
            ReleaseCapture();
            if let Some(cfg_snapshot) = save_cfg {
                std::thread::spawn(move || {
                    let _ = cfg_snapshot.save();
                });
            }
            if need_sync {
                sync_ui_windows();
            }
            if let Some(p) = arm_pos {
                arm_status_autohide(hwnd, p);
            }
            0
        }
        WM_LBUTTONDOWN => {
            LAST_OWN_UI_CLICK_MS.store(mono_ms(), Ordering::Relaxed);
            let x = (l_param & 0xFFFF) as i16 as i32;
            let y = ((l_param >> 16) & 0xFFFF) as i16 as i32;
            let zone = hit_test_status(x, y);
            let mut should_quit = false;
            let mut should_open_settings = false;
            let mut should_toggle_panel = false;
            let mut start_drag = false;

            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    match zone {
                        StatusHitZone::DragArea => {
                            let mut pt = POINT { x: 0, y: 0 };
                            GetCursorPos(&mut pt);
                            STATUS_DRAG_START_X.store(pt.x, Ordering::Relaxed);
                            STATUS_DRAG_START_Y.store(pt.y, Ordering::Relaxed);
                            st.status_drag_moved = false;
                            st.dragging_status =
                                Some((pt.x - st.status_pos.0, pt.y - st.status_pos.1));
                            start_drag = true;
                        }
                        StatusHitZone::ToggleLangBtn => {
                            st.session.english_passthrough_mode =
                                !st.session.english_passthrough_mode;
                            st.session.input_buffer.clear();
                            st.session.current_candidates.clear();
                        }
                        StatusHitZone::TogglePunctBtn => {
                            st.chinese_punct_mode = !st.chinese_punct_mode;
                        }
                        StatusHitZone::OpenSettingsBtn => {
                            should_open_settings = true;
                        }
                        StatusHitZone::ClipboardBtn => {
                            should_toggle_panel = true;
                        }
                        StatusHitZone::ExitBtn => {
                            should_quit = true;
                        }
                        StatusHitZone::None => {}
                    }
                }
            }
            if start_drag {
                KillTimer(hwnd, STATUS_AUTOHIDE_TIMER_ID);
                SetCapture(hwnd);
                return 0;
            }
            if should_open_settings {
                show_settings_window();
            }
            if should_toggle_panel {
                toggle_clip_panel(true);
            }
            if should_quit {
                PostQuitMessage(0);
            } else {
                sync_ui_windows();
            }
            0
        }
        WM_PAINT => {
            let (sw, sh) = current_status_size();
            let is_collapsed = STATUS_COLLAPSED.load(Ordering::Relaxed);
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc_screen = BeginPaint(hwnd, &mut ps);
            let hdc = CreateCompatibleDC(hdc_screen);
            let hbm = CreateCompatibleBitmap(hdc_screen, sw, sh);
            let old_bm = SelectObject(hdc, hbm);
            let f = ui_fonts();
            let old_font = SelectObject(hdc, f.status);

            SetBkMode(hdc, TRANSPARENT);
            fill_rect_color(hdc, 0, 0, sw, sh, UI_BG());
            draw_fallback_border(hdc, sw, sh);

            if let Ok(guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_ref() {
                    let is_en = st.session.english_passthrough_mode;
                    let ai_on = st.persistent_cfg.ai_config.enabled;
                    let lang_col = if is_en { UI_TEXT() } else { UI_ACCENT() };
                    let lang = if is_en { "英" } else { "中" };

                    if is_collapsed {
                        // 贴边小方块：只显示当前中/英状态（单击展开，拖动即展开并跟随）
                        s_text(hdc, f.status_b, lang_col, 0, 0, sw, sh, lang, T_CENTER);
                        if ai_on {
                            s_ellipse(hdc, sw - 9, 4, sw - 4, 9, C_GREEN_DOT());
                        }
                    } else {
                        let tsf_on = st.tsf_mode_active || TSF_MODE_ACTIVE.load(Ordering::Relaxed);
                        let hover = st.status_hover;
                        let hover_bg = |r: (i32, i32), col: u32| {
                            s_round(hdc, r.0 + 1, 4, r.1 - 1, sh - 4, 6, col, col);
                        };

                        // 拖动手柄：2×3 小圆点
                        let mid = sh / 2;
                        for gx in [8, 13] {
                            for gy in [mid - 5, mid, mid + 5] {
                                s_ellipse(hdc, gx - 1, gy - 1, gx + 2, gy + 2, UI_MUTED());
                            }
                        }

                        if hover == StatusHitZone::ToggleLangBtn {
                            hover_bg(S_LANG, UI_HOVER());
                        }
                        s_text(hdc, f.status_b, lang_col, S_LANG.0, 0, S_LANG.1, sh, lang, T_CENTER);

                        if hover == StatusHitZone::TogglePunctBtn {
                            hover_bg(S_PUNCT, UI_HOVER());
                        }
                        s_text(
                            hdc,
                            f.status,
                            UI_TEXT(),
                            S_PUNCT.0,
                            0,
                            S_PUNCT.1,
                            sh,
                            if st.chinese_punct_mode { "，。" } else { ", ." },
                            T_CENTER,
                        );

                        if hover == StatusHitZone::OpenSettingsBtn {
                            hover_bg(S_SET, UI_HOVER());
                        }
                        let gx = S_SET.0 + 8;
                        s_text(hdc, f.icon, UI_TEXT2(), gx, 0, gx + 16, sh, "\u{E713}", T_CENTER);
                        if ai_on {
                            s_ellipse(hdc, gx + 12, mid - 9, gx + 17, mid - 4, C_GREEN_DOT());
                        }
                        s_text(hdc, f.num, UI_TEXT(), gx + 20, 0, S_SET.1 - 4, sh, "设置", T_LINE);

                        if hover == StatusHitZone::ClipboardBtn {
                            hover_bg(S_CLIP, UI_HOVER());
                        }
                        let panel_open = clip_panel_visible();
                        let clip_col = if panel_open { UI_ACCENT() } else { UI_TEXT2() };
                        s_text(hdc, f.icon, clip_col, S_CLIP.0, 0, S_CLIP.1, sh, "\u{E8C8}", T_CENTER);
                        if panel_open {
                            s_ellipse(hdc, S_CLIP.1 - 11, mid - 10, S_CLIP.1 - 5, mid - 4, UI_ACCENT());
                        }

                        if !tsf_on {
                            if hover == StatusHitZone::ExitBtn {
                                hover_bg(S_EXIT, C_DANGER_SOFT());
                            }
                            let col = if hover == StatusHitZone::ExitBtn {
                                C_DANGER()
                            } else {
                                UI_TEXT2()
                            };
                            s_text(hdc, f.icon, col, S_EXIT.0, 0, S_EXIT.1, sh, "\u{E711}", T_CENTER);
                        }
                    }
                }
            }

            BitBlt(hdc_screen, 0, 0, sw, sh, hdc, 0, 0, SRCCOPY);
            SelectObject(hdc, old_font);
            SelectObject(hdc, old_bm);
            DeleteObject(hbm);
            DeleteDC(hdc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            refresh_system_theme();
            DefWindowProcW(hwnd, msg, w_param, l_param)
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

unsafe fn get_ctrl_text(hwnd_ctrl: isize) -> String {
    if hwnd_ctrl == 0 {
        return String::new();
    }
    let len = GetWindowTextLengthW(hwnd_ctrl);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 2];
    let read = GetWindowTextW(hwnd_ctrl, buf.as_mut_ptr(), (len + 1) as i32);
    if read <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..read as usize]).trim().to_string()
}

unsafe fn set_ctrl_text(hwnd_ctrl: isize, text: &str) {
    if hwnd_ctrl != 0 {
        let w = to_wide(text);
        SetWindowTextW(hwnd_ctrl, w.as_ptr());
    }
}

// ============================================================================
// 设置窗口：现代卡片式 UI（左侧导航 + 分页卡片 + 自绘开关 / 分段选择器 / 按钮 / 输入框）
// ============================================================================

#[repr(C)]
struct DRAWITEMSTRUCT {
    ctl_type: u32,
    ctl_id: u32,
    item_id: u32,
    item_action: u32,
    item_state: u32,
    hwnd_item: isize,
    hdc: isize,
    rc_item: RECT,
    item_data: usize,
}

#[repr(C)]
struct TRACKMOUSEEVENT {
    cb_size: u32,
    dw_flags: u32,
    hwnd_track: isize,
    dw_hover_time: u32,
}

#[link(name = "user32")]
extern "system" {
    fn DrawTextW(hdc: isize, lp_string: *const u16, n_count: i32, lp_rect: *mut RECT, u_format: u32) -> i32;
    fn GetWindowLongPtrW(hwnd: isize, n_index: i32) -> isize;
    fn SetWindowLongPtrW(hwnd: isize, n_index: i32, dw_new_long: isize) -> isize;
    fn SetLayeredWindowAttributes(hwnd: isize, color_key: u32, alpha: u8, flags: u32) -> i32;
    fn CreateRoundRectRgn(
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        width: i32,
        height: i32,
    ) -> isize;
    fn SetWindowRgn(hwnd: isize, rgn: isize, redraw: i32) -> i32;
    fn AdjustWindowRectEx(lp_rect: *mut RECT, dw_style: u32, b_menu: i32, dw_ex_style: u32) -> i32;
    fn TrackMouseEvent(lp_event_track: *mut TRACKMOUSEEVENT) -> i32;
    fn ScreenToClient(h_wnd: isize, lp_point: *mut POINT) -> i32;
    fn IsDialogMessageW(h_dlg: isize, lp_msg: *mut MSG) -> i32;
    fn OpenClipboard(h_wnd_new_owner: isize) -> i32;
    fn CloseClipboard() -> i32;
    fn GetClipboardData(u_format: u32) -> isize;
    fn AddClipboardFormatListener(h_wnd: isize) -> i32;
    fn SetFocus(h_wnd: isize) -> isize;
    fn GetFocus() -> isize;
}

#[repr(C)]
struct OpenFileNameW {
    l_struct_size: u32,
    hwnd_owner: isize,
    h_instance: isize,
    lpstr_filter: *const u16,
    lpstr_custom_filter: *mut u16,
    n_max_cust_filter: u32,
    n_filter_index: u32,
    lpstr_file: *mut u16,
    n_max_file: u32,
    lpstr_file_title: *mut u16,
    n_max_file_title: u32,
    lpstr_initial_dir: *const u16,
    lpstr_title: *const u16,
    flags: u32,
    n_file_offset: u16,
    n_file_extension: u16,
    lpstr_def_ext: *const u16,
    l_cust_data: isize,
    lpfn_hook: isize,
    lp_template_name: *const u16,
    pv_reserved: *mut std::ffi::c_void,
    dw_reserved: u32,
    flags_ex: u32,
}

#[link(name = "comdlg32")]
extern "system" {
    fn GetOpenFileNameW(lpofn: *mut OpenFileNameW) -> i32;
    fn ChooseColorW(lpcc: *mut ChooseColorW) -> i32;
}

/// `CHOOSECOLORW`：系统颜色选择对话框（整句面板颜色编辑用）
#[repr(C)]
struct ChooseColorW {
    l_struct_size: u32,
    hwnd_owner: isize,
    h_instance: isize,
    rgb_result: u32,
    lp_cust_colors: *mut u32,
    flags: u32,
    l_cust_data: isize,
    lpfn_hook: isize,
    lp_template_name: *const u16,
}

/// 弹出系统文件选择框，挑选星语本地模型（.novaplugin 或 .gguf，按文件名/体积自动识别 Lite/Large/Ultra）。
unsafe fn pick_nova_model_file(owner: isize) -> Option<PathBuf> {
    let mut buf = vec![0u16; 4096];
    let filter: Vec<u16> =
        "星语模型 (*.novaplugin;*.gguf)\0*.novaplugin;*.gguf\0所有文件 (*.*)\0*.*\0\0"
            .encode_utf16()
            .collect();
    let title: Vec<u16> = "选择星语模型文件（Nova 内置 / Lite / Large / Ultra）"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut ofn: OpenFileNameW = std::mem::zeroed();
    ofn.l_struct_size = std::mem::size_of::<OpenFileNameW>() as u32;
    ofn.hwnd_owner = owner;
    ofn.lpstr_filter = filter.as_ptr();
    ofn.n_filter_index = 1;
    ofn.lpstr_file = buf.as_mut_ptr();
    ofn.n_max_file = buf.len() as u32;
    ofn.lpstr_title = title.as_ptr();
    // OFN_HIDEREADONLY | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST | OFN_EXPLORER
    ofn.flags = 0x0000_0004 | 0x0000_0008 | 0x0000_0800 | 0x0000_1000 | 0x0008_0000;
    if GetOpenFileNameW(&mut ofn) == 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    if len == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

#[link(name = "gdi32")]
extern "system" {
    fn CreatePen(i_style: i32, c_width: i32, color: u32) -> isize;
    fn RoundRect(hdc: isize, left: i32, top: i32, right: i32, bottom: i32, w: i32, h: i32) -> i32;
    fn Ellipse(hdc: isize, left: i32, top: i32, right: i32, bottom: i32) -> i32;
    fn SetBkColor(hdc: isize, color: u32) -> u32;
}

const WM_SETCURSOR: u32 = 0x0020;
const WM_DRAWITEM: u32 = 0x002B;
const WM_CTLCOLOREDIT: u32 = 0x0133;
const WM_CTLCOLORSTATIC: u32 = 0x0138;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_APP_SETTINGS_REFRESH: u32 = 0x8000 + 44;
const BS_OWNERDRAW: u32 = 0x000B;
const SS_NOPREFIX: u32 = 0x0080;
const EN_SETFOCUS: usize = 0x0100;
const EN_KILLFOCUS: usize = 0x0200;
const BN_CLICKED: usize = 0;
const BN_DOUBLECLICKED: usize = 5;
const GWLP_USERDATA: i32 = -21;
const GWL_EXSTYLE: i32 = -20;
const WS_EX_LAYERED: isize = 0x0008_0000;
const LWA_ALPHA: u32 = 0x2;
const ODS_SELECTED: u32 = 0x0001;
const TME_LEAVE: u32 = 0x0002;
const PS_SOLID: i32 = 0;
const IDC_HAND: usize = 32649;
const DT_CENTER: u32 = 0x0001;
const DT_VCENTER: u32 = 0x0004;
const DT_WORDBREAK: u32 = 0x0010;
const DT_SINGLELINE: u32 = 0x0020;
const DT_NOPREFIX: u32 = 0x0800;
const DT_END_ELLIPSIS: u32 = 0x8000;
/// 单行、垂直居中、超长省略
const T_LINE: u32 = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
const T_CENTER: u32 = DT_SINGLELINE | DT_VCENTER | DT_CENTER;
const WS_MINIMIZEBOX: u32 = 0x0002_0000;
const WS_CLIPCHILDREN: u32 = 0x0200_0000;
const WS_CLIPSIBLINGS: u32 = 0x0400_0000;

// 布局（客户区坐标）
const SET_CW: i32 = 800;
const SET_CH: i32 = 660;
const SIDEBAR_W: i32 = 184;
const FOOTER_Y: i32 = 600;
const CARD_L: i32 = 204;
const CARD_R: i32 = 780;
const IN_L: i32 = 222;
const IN_R: i32 = 762;
const FIELD_L: i32 = 318;
const NAV_Y0: i32 = 92;
const NAV_STEP: i32 = 44;
const NAV_H: i32 = 38;
const ACT_Y: i32 = 418;
const PAGE_ALWAYS: u8 = 255;

const EDIT_ROWS: [(isize, i32, &str); 2] = [
    (ID_EDT_API_BASE, 330, "本机地址"),
    (ID_EDT_MODEL, 374, "模型名称"),
];
// 设置页索引（与 NAV_ITEMS 顺序一致）
const PAGE_INPUT: u8 = 0;
const PAGE_CAND: u8 = 1;
const PAGE_LIB: u8 = 2;
const PAGE_AI: u8 = 3;
const PAGE_DATA: u8 = 4;
const PAGE_SYNC: u8 = 5;
const PAGE_ABOUT: u8 = 6;

/// 侧栏导航：(Segoe MDL2 图标, 名称)
const NAV_ITEMS: [(&str, &str); 7] = [
    ("\u{E8C1}", "输入与纠错"),
    ("\u{E7F4}", "候选与界面"),
    ("\u{E8F1}", "词库"),
    ("\u{E945}", "智能选词"),
    ("\u{E72E}", "数据与隐私"),
    ("\u{E895}", "同步数据"),
    ("\u{E946}", "关于"),
];
const PAGE_HEADERS: [(&str, &str); 7] = [
    ("输入与纠错", "选择拼音方案与容错规则；精确拼写的结果始终优先。"),
    ("候选与界面", "设置候选栏排列方式，并选择输入法接入 Windows 的方式。"),
    ("词库", "查看系统词库规模，管理只保存在本机的个人输入记忆。"),
    ("智能选词", "纯本地离线语义重排，绝不联网上传任何打字内容；关闭时仍由端侧轻量模型辅助选词。"),
    ("数据与隐私", "配置文件与数据目录说明；所有打字内容仅保存在本机。"),
    ("同步数据", "通过 WebDAV 在 Windows 与 iOS 键盘之间端到端加密同步设置、常用语、剪贴板与用户词。"),
    ("关于", "版本信息、快捷键速查与开源许可。"),
];
/// 同步页四行输入框：(控件 ID, 顶部 y, 标签)
/// 行距 34，最后一行「加密口令」的 label 落在 220..252、输入框 226..246，
/// 必须完整落在卡片 1（78..260）内，否则会被后画的卡片 2 遮住。
const SYNC_ROWS: [(isize, i32, &str); 4] = [
    (ID_EDT_SYNC_URL, 118, "网址"),
    (ID_EDT_SYNC_USER, 152, "账号"),
    (ID_EDT_SYNC_PASS, 186, "密码"),
    (ID_EDT_SYNC_ENCRYPTION_PASSPHRASE, 220, "加密口令"),
];
const SHORTCUT_ROWS: [(&str, &str); 10] = [
    ("Shift（单击）", "切换中文 / 英文"),
    ("Ctrl + Space", "切换中文 / 英文"),
    ("空格  /  1 – 9", "上屏高亮候选  /  选择对应候选"),
    ("↑  ↓", "在候选词之间移动高亮"),
    ("←  →", "在拼音音节之间移动光标，可原位改错"),
    ("Backspace / Delete", "删除光标前 / 后的字母"),
    ("Enter", "直接上屏原始字母"),
    ("Esc", "取消当前输入"),
    ("，。？！；：", "整句上屏并输入中文标点"),
    ("Ctrl + Alt + V", "打开 / 收起剪贴板与常用语面板"),
];

#[derive(Clone, Copy)]
struct SettingsRes {
    f_body: isize,
    f_body_bold: isize,
    f_small: isize,
    f_heading: isize,
    f_title: isize,
    f_brand: isize,
    f_icon: isize,
    br_white: isize,
}

static SETTINGS_RES: Mutex<SettingsRes> = Mutex::new(SettingsRes {
    f_body: 0,
    f_body_bold: 0,
    f_small: 0,
    f_heading: 0,
    f_title: 0,
    f_brand: 0,
    f_icon: 0,
    br_white: 0,
});
static SETTINGS_PAGE: AtomicUsize = AtomicUsize::new(0);
/// 上次选中的双拼方案在 `ShuangpinScheme::ALL` 里的下标（切到全拼再切回来时恢复）
static LAST_SHUANGPIN: AtomicUsize = AtomicUsize::new(0);
static NAV_HOVER: AtomicI32 = AtomicI32::new(-1);
static FOCUSED_EDIT: AtomicIsize = AtomicIsize::new(0);
static TSF_REGISTERED: AtomicBool = AtomicBool::new(false);
static TSF_OP_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static TEST_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static SYNC_OP_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
/// WebDAV 密码 / 加密口令当前是否处于「明文显示」态（默认隐藏）
static SYNC_PASS_VISIBLE: AtomicBool = AtomicBool::new(false);
static SYNC_ENC_VISIBLE: AtomicBool = AtomicBool::new(false);
/// 自动同步：每 5 秒检查一次；本地数据变化后延迟 5 秒同步，另外每 5 分钟检查一次远端
const AUTO_SYNC_TIMER_ID: usize = 0x5EF0;
const AUTO_SYNC_TICK_MS: u32 = 5_000;
const AUTO_SYNC_INTERVAL_MS: i64 = 5 * 60 * 1000;
const AUTO_SYNC_DEBOUNCE_MS: u64 = 5_000;
/// 最近一次本地数据变化的时间（单调时钟毫秒，0 = 无待同步变化）
static AUTO_SYNC_DIRTY_AT_MS: AtomicU64 = AtomicU64::new(0);
/// 最近一次自动同步失败的时间与连续失败次数（用于 1/2/5/10 分钟退避）
static AUTO_SYNC_LAST_FAIL_MS: AtomicU64 = AtomicU64::new(0);
static AUTO_SYNC_FAIL_COUNT: AtomicU64 = AtomicU64::new(0);
static LEXICON_ENTRY_COUNT: AtomicUsize = AtomicUsize::new(0);
/// 设置页内容滚动区的顶部（页头下方）与底栏之间的可视区域。
const CONTENT_TOP: i32 = 70;
/// 设置页可滚动内容子窗口句柄（页头/底栏/侧栏固定，内容区独立绘制并可上下滚动）。
static SETTINGS_CONTENT_HWND: AtomicIsize = AtomicIsize::new(0);
/// 设置页内容当前纵向滚动偏移（逻辑像素，>= 0 表示内容向上滚动）。
static SETTINGS_SCROLL_Y: AtomicI32 = AtomicI32::new(0);
/// 设置页内容绘制时的坐标平移（把绝对页面坐标换算到内容窗口本地坐标并应用滚动）。
static SETTINGS_PAINT_DX: AtomicI32 = AtomicI32::new(0);
static SETTINGS_PAINT_DY: AtomicI32 = AtomicI32::new(0);
/// 是否正在拖动设置页滚动条滑块。
static SETTINGS_SCROLL_DRAGGING: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct SettingsCtrlEntry {
    hwnd: isize,
    page: u8,
    tab: u8,
    /// 相对设置窗客户区的逻辑坐标（未滚动时的绝对位置）
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// (控件句柄, 所属页, 所属子页签)。子页签 `TAB_ANY` 表示该控件在本页所有子页签下都显示
static SETTINGS_PAGE_CTRLS: Mutex<Vec<SettingsCtrlEntry>> = Mutex::new(Vec::new());
/// 子页签通配值
const TAB_ANY: u8 = 255;
/// 「候选与界面」当前选中的子页签
static CAND_TAB: AtomicUsize = AtomicUsize::new(0);
/// 「候选与界面」页里正在编辑（尚未保存）的外观参数
static PENDING_APP: Mutex<Option<CandidateAppearance>> = Mutex::new(None);
static SETTINGS_HAND_CTRLS: Mutex<Vec<isize>> = Mutex::new(Vec::new());

// 内置模型卡片状态（0 = 无，1 = 0.5B，2 = 1.5B）。绘制时只读原子量，避免在 WM_DRAWITEM 中争用 GLOBAL_STATE 锁
static ACTIVE_BUILTIN_TIER: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_BUILTIN_ENABLED: AtomicBool = AtomicBool::new(false);
static ACTIVE_LOCAL_MODE: AtomicUsize = AtomicUsize::new(0);
static DOWNLOADING_TIER: AtomicUsize = AtomicUsize::new(0);
static DOWNLOADING_NOVA_TIER: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_NOVA_TIER: AtomicUsize = AtomicUsize::new(0);
static MODEL_TILE_HWNDS: [AtomicIsize; 6] = [
    AtomicIsize::new(0),
    AtomicIsize::new(0),
    AtomicIsize::new(0),
    AtomicIsize::new(0),
    AtomicIsize::new(0),
    AtomicIsize::new(0),
];

fn local_mode_slot(mode: LocalModelMode) -> usize {
    match mode {
        LocalModelMode::Off => 0,
        LocalModelMode::QwenRerank => 1,
        LocalModelMode::NovaGpt2 => 2,
    }
}

fn nova_tier_slot(tier: NovaModelTier) -> usize {
    match tier {
        NovaModelTier::Gpt2V1 => 1,
        NovaModelTier::Gpt2Lite => 2,
        NovaModelTier::Qwen3Large => 3,
        NovaModelTier::Qwen3Ultra => 4,
    }
}

fn nova_tile_tier(id: isize) -> Option<NovaModelTier> {
    match id {
        ID_BTN_PRESET_NOVA_V1 => Some(NovaModelTier::Gpt2V1),
        ID_BTN_PRESET_NOVA_GPT2 => Some(NovaModelTier::Gpt2Lite),
        ID_BTN_PRESET_NOVA_LARGE => Some(NovaModelTier::Qwen3Large),
        ID_BTN_PRESET_NOVA_ULTRA => Some(NovaModelTier::Qwen3Ultra),
        _ => None,
    }
}

fn tier_slot(t: BuiltinModelTier) -> usize {
    match t {
        BuiltinModelTier::Qwen05B => 1,
        BuiltinModelTier::Qwen15B => 2,
    }
}

fn tile_tier(id: isize) -> Option<BuiltinModelTier> {
    match id {
        ID_BTN_PRESET_QWEN05B => Some(BuiltinModelTier::Qwen05B),
        ID_BTN_PRESET_QWEN15B => Some(BuiltinModelTier::Qwen15B),
        _ => None,
    }
}

unsafe fn invalidate_model_tiles() {
    for h in &MODEL_TILE_HWNDS {
        let hw = h.load(Ordering::Relaxed);
        if hw != 0 {
            InvalidateRect(hw, null(), 0);
        }
    }
}

/// 「内置本地模型」卡片按当前模式分组显示：
/// - Qwen 模式（含关闭态）：只显示 Qwen 0.5B / 1.5B 两张卡片；
/// - 星语模式：只显示 Nova 内置 / Lite / Large / Ultra 四张卡片。
/// 可见卡片重新平分整行宽度，避免 6 张挤在一起文字被截断。
unsafe fn layout_model_tiles(mode: LocalModelMode) {
    const TILE_Y: i32 = 218;
    const TILE_H: i32 = 46;
    const TILE_GAP: i32 = 10;
    let show_qwen = mode != LocalModelMode::NovaGpt2;
    let (first_slot, count) = if show_qwen { (0usize, 2usize) } else { (2usize, 4usize) };
    let tile_w = (IN_R - IN_L - TILE_GAP * (count as i32 - 1)) / count as i32;
    // 这些卡片是独立子窗口，保存设置时 refresh_builtin_tier_state 会调用本函数重排。
    // 若当前不在「智能选词」页，必须隐藏：否则 SW_SHOW 会把卡片叠在同步数据/数据隐私页上。
    let on_ai_page = SETTINGS_PAGE.load(Ordering::Relaxed) == PAGE_AI as usize;
    for (slot, atom) in MODEL_TILE_HWNDS.iter().enumerate() {
        let h = atom.load(Ordering::Relaxed);
        if h == 0 {
            continue;
        }
        if on_ai_page && slot >= first_slot && slot < first_slot + count {
            let idx = (slot - first_slot) as i32;
            let x = IN_L + idx * (tile_w + TILE_GAP);
            // 卡片挂在可滚动内容子窗口下：统一走 settings_place_ctrl 记录原始坐标并应用滚动/DPI 换算
            settings_place_ctrl(h, x, TILE_Y, tile_w, TILE_H);
            ShowWindow(h, SW_SHOW);
        } else {
            ShowWindow(h, SW_HIDE);
        }
    }
}

/// 根据当前配置刷新「内置本地模型」卡片的选中态
unsafe fn refresh_builtin_tier_state(cfg: &ImePersistentConfig) {
    ACTIVE_LOCAL_MODE.store(local_mode_slot(cfg.local_model_mode), Ordering::Relaxed);
    layout_model_tiles(cfg.local_model_mode);
    let ai = &cfg.ai_config;
    let qwen_active = cfg.local_model_mode == LocalModelMode::QwenRerank;
    let slot = if qwen_active && ai.provider == AiProvider::LocalQwen && ai.api_base.contains("18434") {
        BuiltinModelTier::from_model_id(&ai.model).map(tier_slot).unwrap_or(0)
    } else {
        0
    };
    ACTIVE_BUILTIN_TIER.store(slot, Ordering::Relaxed);
    ACTIVE_BUILTIN_ENABLED.store(qwen_active && ai.enabled, Ordering::Relaxed);
    let nova_slot = if cfg.local_model_mode == LocalModelMode::NovaGpt2 {
        ManagedLocalLlm::nova_tier_for_config(&cfg.nova_config)
            .map(nova_tier_slot)
            .unwrap_or(1)
    } else {
        0
    };
    ACTIVE_NOVA_TIER.store(nova_slot, Ordering::Relaxed);
    invalidate_model_tiles();
}

unsafe fn apply_local_mode_ui(ctrls: &SettingsControls, mode: LocalModelMode) {
    set_toggle(ctrls.btn_local_off, mode == LocalModelMode::Off);
    set_toggle(ctrls.btn_local_qwen, mode == LocalModelMode::QwenRerank);
    set_toggle(ctrls.btn_local_gpt2, mode == LocalModelMode::NovaGpt2);
    // 模式切换后立即切换内置模型卡片组（Qwen 两张 / 星语四张）
    ACTIVE_LOCAL_MODE.store(local_mode_slot(mode), Ordering::Relaxed);
    layout_model_tiles(mode);
    invalidate_model_tiles();
}

/// 物理核心数（Windows `GetLogicalProcessorInformationEx(RelationProcessorCore)`）。
/// 返回 `None` 时由调用方退回逻辑核数的一半。
unsafe fn physical_core_count() -> Option<i32> {
    const RELATION_PROCESSOR_CORE: u32 = 0;
    let mut len: u32 = 0;
    // 第一次调用只为拿所需缓冲区长度（预期返回 0 且 ERROR_INSUFFICIENT_BUFFER）。
    let _ = GetLogicalProcessorInformationEx(RELATION_PROCESSOR_CORE, std::ptr::null_mut(), &mut len);
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    if GetLogicalProcessorInformationEx(
        RELATION_PROCESSOR_CORE,
        buf.as_mut_ptr() as *mut std::ffi::c_void,
        &mut len,
    ) == 0
    {
        return None;
    }
    // 每条记录头 8 字节：Relationship(u32) + Size(u32)；按 Size 逐条前进计数。
    let mut count = 0i32;
    let mut off = 0usize;
    while off + 8 <= len as usize {
        let size = u32::from_ne_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]) as usize;
        if size < 8 || off + size > len as usize {
            break;
        }
        count += 1;
        off += size;
    }
    (count > 0).then_some(count)
}

/// ggml 推理线程数：按物理核设置（上限 8），避免 8 核 16 线程机器上按 16 线程过订阅。
/// 实测（lite 冷启动 5 句）：16 线程 p50=982ms / p95=12238ms；8 线程 p50=277ms / p95=366ms。
/// `IME_NOVA_THREADS` 可强制覆盖（>0 生效），便于线上调优。
fn nova_worker_threads() -> i32 {
    if let Ok(v) = std::env::var("IME_NOVA_THREADS") {
        if let Ok(n) = v.trim().parse::<i32>() {
            if n > 0 {
                return n;
            }
        }
    }
    let logical = std::thread::available_parallelism()
        .map(|n| n.get() as i32)
        .unwrap_or(1);
    let physical = unsafe { physical_core_count() }.unwrap_or(0);
    let cores = if physical > 0 {
        physical.min(logical)
    } else {
        (logical / 2).max(1)
    };
    cores.clamp(1, 8)
}

/// 构造 Nova 生成器：GPT-2 charmap 路线优先安装进程内前缀树打分器。
/// 本地垫片 / DLL 不可用时保留原 HTTP 回退，不让输入法整体失效。
fn build_nova_generator(config: &NovaConfig, lexicon: &CompiledLexicon) -> Result<NovaGenerator, String> {
    let mut generator = NovaGenerator::new(config.clone(), lexicon)?;
    NOVA_INPROC_ACTIVE.store(false, Ordering::Relaxed);

    if config.engine != NovaEngine::Gpt2Charmap {
        return Ok(generator);
    }
    let Some(model_path) = ManagedLocalLlm::nova_model_path(config) else {
        return Ok(generator);
    };
    let requested = std::env::var("IME_NOVA_BACKEND")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();

    // 星语完整 156 张量模型优先走 tree_lm；没装 nova_tree_shim.dll 时自动回退 llama.cpp。
    if requested != "llama" {
        // 线程数按物理核（上限 8），不能传 0 让 shim 用逻辑核数（SMT 下会严重过订阅）。
        // 4096 兼顾一句内跨击键复用与跨句子不频繁清空。
        let threads = nova_worker_threads();
        match NovaTreeScorer::load(&model_path, threads, 4096) {
            Ok(scorer) => {
                eprintln!(
                    "[nova] in-process backend=tree_lm model={} vocab={} ent={} seg={} threads={}",
                    model_path.display(),
                    scorer.vocab_size(),
                    scorer.has_ent(),
                    scorer.has_seg(),
                    threads
                );
                generator.set_scorer(Some(Arc::new(scorer) as Arc<dyn ime_ai::NovaScorer>));
                NOVA_INPROC_ACTIVE.store(true, Ordering::Relaxed);
                return Ok(generator);
            }
            Err(e) => {
                if requested == "tree" {
                    return Err(e);
                }
                eprintln!("[nova] tree_lm unavailable, fallback to llama.cpp: {e}");
            }
        }
    }

    if !NovaLlmScorer::is_supported() {
        return Ok(generator);
    }
    match NovaLlmScorer::load_for_nova(&model_path, config.beam_width) {
        Ok(scorer) => {
            generator.set_scorer(Some(Arc::new(scorer) as Arc<dyn ime_ai::NovaScorer>));
            NOVA_INPROC_ACTIVE.store(true, Ordering::Relaxed);
        }
        Err(e) => {
            // 进程内后端初始化失败（例如旧安装包未带 ime_llm_shim.dll）：退回 HTTP。
            NOVA_INPROC_ACTIVE.store(false, Ordering::Relaxed);
            eprintln!("[nova] in-process scorer unavailable, fallback to HTTP: {e}");
        }
    }
    Ok(generator)
}

/// 当前是否正在使用进程内 Nova（设置页诊断用）。
fn nova_inproc_active() -> bool {
    NOVA_INPROC_ACTIVE.load(Ordering::Relaxed)
}

/// 模式切换后重建 Nova 调度器；Qwen / 关闭模式下彻底卸载。
unsafe fn sync_nova_generator(st: &mut GlobalImeState) -> Result<(), String> {
    if st.persistent_cfg.local_model_mode != LocalModelMode::NovaGpt2 {
        st.session.set_nova_generator(None);
        NOVA_INPROC_ACTIVE.store(false, Ordering::Relaxed);
        return Ok(());
    }
    let tier = ManagedLocalLlm::nova_tier_for_config(&st.persistent_cfg.nova_config)
        .unwrap_or(NovaModelTier::Gpt2V1);
    ManagedLocalLlm::apply_nova_tier_config(&mut st.persistent_cfg.nova_config, tier)?;
    match build_nova_generator(&st.persistent_cfg.nova_config, &st.lexicon) {
        Ok(generator) => {
            st.session.set_nova_generator(Some(generator));
            Ok(())
        }
        Err(e) => {
            st.session.set_nova_generator(None);
            Err(e)
        }
    }
}

/// 后台下载并启动指定档位的星语模型；返回 false 表示已有下载/启动任务在跑。
unsafe fn start_nova_tier_download(tier: NovaModelTier, lbl: isize) -> bool {
    if DOWNLOAD_IN_PROGRESS.swap(true, Ordering::SeqCst) {
        set_ctrl_text(lbl, "内置模型正在后台下载或启动，请稍候…");
        return false;
    }
    DOWNLOADING_NOVA_TIER.store(nova_tier_slot(tier), Ordering::Relaxed);
    invalidate_model_tiles();
    std::thread::spawn(move || {
        let mut nova_cfg = GLOBAL_STATE
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|st| st.persistent_cfg.nova_config.clone()))
            .unwrap_or_default();
        let res = ManagedLocalLlm::download_and_start_nova_tier(&mut nova_cfg, tier, |m| unsafe {
            set_ctrl_text(lbl, m);
        });
        DOWNLOADING_NOVA_TIER.store(0, Ordering::Relaxed);
        DOWNLOAD_IN_PROGRESS.store(false, Ordering::SeqCst);
        unsafe {
            match res {
                Ok(()) => {
                    let mut generator_ok = true;
                    if let Ok(mut guard) = GLOBAL_STATE.lock() {
                        if let Some(st) = guard.as_mut() {
                            st.persistent_cfg.local_model_mode = LocalModelMode::NovaGpt2;
                            st.persistent_cfg.nova_config = nova_cfg;
                            st.persistent_cfg.normalize_model_mode();
                            st.session.apply_persistent_config(&st.persistent_cfg);
                            if let Err(e) = sync_nova_generator(st) {
                                generator_ok = false;
                                set_ctrl_text(lbl, &format!("模型已下载，但生成器加载失败：{e}"));
                            }
                            let _ = st.persistent_cfg.save();
                        }
                    }
                    refresh_builtin_tier_state(&ImePersistentConfig::load_or_default());
                    sync_ui_windows();
                    if generator_ok {
                        set_ctrl_text(lbl, &format!("已启用 {}。", tier.display_name()));
                    }
                }
                Err(e) => set_ctrl_text(lbl, &format!("{} 下载或启动失败：{e}", tier.display_name())),
            }
        }
    });
    true
}

fn sres() -> SettingsRes {
    *SETTINGS_RES.lock().unwrap_or_else(|e| e.into_inner())
}

fn settings_ctrls_snapshot() -> SettingsControls {
    GLOBAL_STATE
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|st| st.settings_ctrls))
        .unwrap_or_default()
}

fn fmt_thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

unsafe fn create_settings_resources() {
    let ui = to_wide("Microsoft YaHei UI");
    let icon = to_wide("Segoe MDL2 Assets");
    let mk = |h: i32, w: i32, face: &Vec<u16>| CreateFontW(sc_settings(h), 0, 0, 0, w, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
    let res = SettingsRes {
        f_body: mk(-14, 400, &ui),
        f_body_bold: mk(-14, 700, &ui),
        f_small: mk(-12, 400, &ui),
        f_heading: mk(-15, 700, &ui),
        f_title: mk(-22, 700, &ui),
        f_brand: mk(-16, 700, &ui),
        f_icon: mk(-16, 400, &icon),
        br_white: CreateSolidBrush(C_CARD()),
    };
    if let Ok(mut g) = SETTINGS_RES.lock() {
        *g = res;
    }
}

// ---------------------------------------------------------------------------
// 绘图辅助
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// GDI+ 抗锯齿绘图
//
// 圆角卡片、开关、胶囊标签原来都用 GDI 的 RoundRect / Ellipse 画。GDI 的几何图形
// 没有抗锯齿：圆角和斜边是硬阶梯，再被系统按 DPI 拉伸一遍就成了「马赛克」。
// 这里把 s_round / s_ellipse 换成 GDI+ 的 AntiAlias 填充路径 —— 调用点一处不用改，
// 因为全文件的圆角和圆点都只经过这两个函数（36 处圆角、十几处圆点）。
//
// gdiplus.dll 用 LoadLibrary + GetProcAddress 动态取，与上面 enable_win11_round_corners
// 同一套路，不引入链接期依赖；取不到就退回原来的 GDI 实现，不会崩。
// ---------------------------------------------------------------------------

/// Gdiplus::SmoothingModeAntiAlias
const GP_SMOOTHING_ANTIALIAS: i32 = 4;
/// Gdiplus::PixelOffsetModeHalf：让 1px 描边落在像素中心，否则会糊成两条浅线
const GP_PIXEL_OFFSET_HALF: i32 = 4;
/// Gdiplus::UnitPixel
const GP_UNIT_PIXEL: i32 = 2;
/// Gdiplus::FillModeAlternate
const GP_FILL_ALTERNATE: i32 = 0;

#[repr(C)]
struct GdiplusStartupInput {
    gdiplus_version: u32,
    debug_event_callback: *const std::ffi::c_void,
    debug_event_callback_user_data: *const std::ffi::c_void,
    suppress_background_thread: i32,
    suppress_external_codecs: i32,
}

struct GdiPlus {
    startup: unsafe extern "system" fn(*mut usize, *const GdiplusStartupInput, *mut std::ffi::c_void) -> i32,
    create_from_hdc: unsafe extern "system" fn(isize, *mut *mut std::ffi::c_void) -> i32,
    delete_graphics: unsafe extern "system" fn(*mut std::ffi::c_void) -> i32,
    set_smoothing_mode: unsafe extern "system" fn(*mut std::ffi::c_void, i32) -> i32,
    set_pixel_offset_mode: unsafe extern "system" fn(*mut std::ffi::c_void, i32) -> i32,
    create_path: unsafe extern "system" fn(i32, *mut *mut std::ffi::c_void) -> i32,
    add_path_arc: unsafe extern "system" fn(*mut std::ffi::c_void, f32, f32, f32, f32, f32, f32) -> i32,
    add_path_line: unsafe extern "system" fn(*mut std::ffi::c_void, f32, f32, f32, f32) -> i32,
    close_path_figure: unsafe extern "system" fn(*mut std::ffi::c_void) -> i32,
    delete_path: unsafe extern "system" fn(*mut std::ffi::c_void) -> i32,
    create_solid_fill: unsafe extern "system" fn(u32, *mut *mut std::ffi::c_void) -> i32,
    delete_brush: unsafe extern "system" fn(*mut std::ffi::c_void) -> i32,
    fill_path: unsafe extern "system" fn(*mut std::ffi::c_void, *mut std::ffi::c_void, *mut std::ffi::c_void) -> i32,
    create_pen: unsafe extern "system" fn(u32, f32, i32, *mut *mut std::ffi::c_void) -> i32,
    delete_pen: unsafe extern "system" fn(*mut std::ffi::c_void) -> i32,
    draw_path: unsafe extern "system" fn(*mut std::ffi::c_void, *mut std::ffi::c_void, *mut std::ffi::c_void) -> i32,
    fill_ellipse: unsafe extern "system" fn(*mut std::ffi::c_void, *mut std::ffi::c_void, f32, f32, f32, f32) -> i32,
}

/// COLORREF（0x00BBGGRR）→ GDI+ 的 ARGB（0xAARRGGBB）
const fn gp_argb(c: u32) -> u32 {
    0xFF00_0000 | ((c & 0x0000_00FF) << 16) | (c & 0x0000_FF00) | ((c >> 16) & 0x0000_00FF)
}

/// 按名字取导出函数；名字拼错或系统太旧都返回 None
unsafe fn gp_sym<T: Copy>(h_module: isize, name: &str) -> Option<T> {
    let mut bytes = Vec::with_capacity(name.len() + 1);
    bytes.extend_from_slice(name.as_bytes());
    bytes.push(0);
    let p = GetProcAddress(h_module, bytes.as_ptr());
    if p.is_null() {
        return None;
    }
    Some(std::mem::transmute_copy(&p))
}

unsafe fn gdiplus() -> Option<&'static GdiPlus> {
    static API: std::sync::OnceLock<Option<GdiPlus>> = std::sync::OnceLock::new();
    API.get_or_init(|| unsafe {
        let dll = to_wide("gdiplus.dll");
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
            add_path_arc: gp_sym(h, "GdipAddPathArc")?,
            add_path_line: gp_sym(h, "GdipAddPathLine")?,
            close_path_figure: gp_sym(h, "GdipClosePathFigure")?,
            delete_path: gp_sym(h, "GdipDeletePath")?,
            create_solid_fill: gp_sym(h, "GdipCreateSolidFill")?,
            delete_brush: gp_sym(h, "GdipDeleteBrush")?,
            fill_path: gp_sym(h, "GdipFillPath")?,
            create_pen: gp_sym(h, "GdipCreatePen1")?,
            delete_pen: gp_sym(h, "GdipDeletePen")?,
            draw_path: gp_sym(h, "GdipDrawPath")?,
            fill_ellipse: gp_sym(h, "GdipFillEllipse")?,
        };
        let input = GdiplusStartupInput {
            gdiplus_version: 1,
            debug_event_callback: std::ptr::null(),
            debug_event_callback_user_data: std::ptr::null(),
            suppress_background_thread: 0,
            suppress_external_codecs: 0,
        };
        let mut token: usize = 0;
        if (api.startup)(&mut token, &input, std::ptr::null_mut()) != 0 {
            return None;
        }
        // token 不释放：GDI+ 要活到进程结束，释放它反而会让后续绘制失效
        Some(api)
    })
    .as_ref()
}

/// 按 HDC 取一个临时 Graphics，开好抗锯齿
unsafe fn gp_graphics(api: &GdiPlus, hdc: isize) -> Option<*mut std::ffi::c_void> {
    let mut g: *mut std::ffi::c_void = std::ptr::null_mut();
    if (api.create_from_hdc)(hdc, &mut g) != 0 || g.is_null() {
        return None;
    }
    (api.set_smoothing_mode)(g, GP_SMOOTHING_ANTIALIAS);
    (api.set_pixel_offset_mode)(g, GP_PIXEL_OFFSET_HALF);
    Some(g)
}

/// 圆角矩形路径。radius 沿用 GDI RoundRect 的语义（圆角椭圆的直径），所以半径取一半，
/// 这样换成 GDI+ 之后圆角大小与原来一致，只是边缘平滑了
unsafe fn gp_round_rect_path(
    api: &GdiPlus,
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    radius: f32,
) -> *mut std::ffi::c_void {
    let mut path: *mut std::ffi::c_void = std::ptr::null_mut();
    if (api.create_path)(GP_FILL_ALTERNATE, &mut path) != 0 || path.is_null() {
        return std::ptr::null_mut();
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

unsafe fn s_round(hdc: isize, l: i32, t: i32, r: i32, b: i32, radius: i32, fill: u32, border: u32) {
    let dx = SETTINGS_PAINT_DX.load(Ordering::Relaxed);
    let dy = SETTINGS_PAINT_DY.load(Ordering::Relaxed);
    let (l, t, r, b, radius) = (sc(l + dx), sc(t + dy), sc(r + dx), sc(b + dy), sc(radius));
    if let Some(api) = gdiplus() {
        if let Some(g) = gp_graphics(api, hdc) {
            let path = gp_round_rect_path(api, l as f32, t as f32, r as f32, b as f32, radius as f32);
            if !path.is_null() {
                let mut br: *mut std::ffi::c_void = std::ptr::null_mut();
                if (api.create_solid_fill)(gp_argb(fill), &mut br) == 0 && !br.is_null() {
                    (api.fill_path)(g, br, path);
                    (api.delete_brush)(br);
                }
                // 描边与填充同色时画了也看不出来，省掉一次路径绘制
                if border != fill {
                    let mut pen: *mut std::ffi::c_void = std::ptr::null_mut();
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
    // gdiplus.dll 取不到：退回原来的 GDI 实现
    let br = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, border);
    let ob = SelectObject(hdc, br);
    let op = SelectObject(hdc, pen);
    RoundRect(hdc, l, t, r, b, radius, radius);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    DeleteObject(br);
    DeleteObject(pen);
}

unsafe fn s_ellipse(hdc: isize, l: i32, t: i32, r: i32, b: i32, fill: u32) {
    let dx = SETTINGS_PAINT_DX.load(Ordering::Relaxed);
    let dy = SETTINGS_PAINT_DY.load(Ordering::Relaxed);
    let (l, t, r, b) = (sc(l + dx), sc(t + dy), sc(r + dx), sc(b + dy));
    if let Some(api) = gdiplus() {
        if let Some(g) = gp_graphics(api, hdc) {
            let mut br: *mut std::ffi::c_void = std::ptr::null_mut();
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
    // gdiplus.dll 取不到：退回原来的 GDI 实现
    let br = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, fill);
    let ob = SelectObject(hdc, br);
    let op = SelectObject(hdc, pen);
    Ellipse(hdc, l, t, r, b);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    DeleteObject(br);
    DeleteObject(pen);
}

unsafe fn s_text(hdc: isize, font: isize, color: u32, l: i32, t: i32, r: i32, b: i32, s: &str, flags: u32) {
    let old = SelectObject(hdc, font);
    SetTextColor(hdc, color);
    let dx = SETTINGS_PAINT_DX.load(Ordering::Relaxed);
    let dy = SETTINGS_PAINT_DY.load(Ordering::Relaxed);
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut rc = RECT {
        left: sc(l + dx),
        top: sc(t + dy),
        right: sc(r + dx),
        bottom: sc(b + dy),
    };
    DrawTextW(hdc, w.as_ptr(), w.len() as i32, &mut rc, flags | DT_NOPREFIX);
    SelectObject(hdc, old);
}

unsafe fn s_card(hdc: isize, t: i32, b: i32) {
    s_round(hdc, CARD_L, t, CARD_R, b, 12, C_CARD(), C_BORDER());
}

/// 小号胶囊标签（如「免管理员」「当前使用」）
unsafe fn s_pill(hdc: isize, l: i32, t: i32, r: i32, b: i32, text: &str, fill: u32, fg: u32, dot: bool) {
    let res = sres();
    s_round(hdc, l, t, r, b, b - t, fill, fill);
    if dot {
        let cy = (t + b) / 2;
        s_ellipse(hdc, l + 10, cy - 3, l + 17, cy + 4, fg);
        s_text(hdc, res.f_small, fg, l + 20, t, r - 4, b, text, T_CENTER);
    } else {
        s_text(hdc, res.f_small, fg, l, t, r, b, text, T_CENTER);
    }
}

fn nav_hit(x: i32, y: i32) -> Option<usize> {
    if !(12..SIDEBAR_W - 12).contains(&x) || y < NAV_Y0 {
        return None;
    }
    let idx = ((y - NAV_Y0) / NAV_STEP) as usize;
    if idx < NAV_ITEMS.len() && (y - NAV_Y0) % NAV_STEP < NAV_H {
        Some(idx)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// 窗口整体绘制（双缓冲）
// ---------------------------------------------------------------------------

unsafe fn paint_settings(hwnd: isize) {
    // 这一整段按设置窗的 DPI 缩放绘制；退出前复位，别影响同一线程上候选框与状态栏的绘制
    let prev_scale = ui_scale();
    set_ui_scale(settings_scale());
    SETTINGS_PAINT_DX.store(0, Ordering::Relaxed);
    SETTINGS_PAINT_DY.store(0, Ordering::Relaxed);
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc_screen = BeginPaint(hwnd, &mut ps);
    let hdc = CreateCompatibleDC(hdc_screen);
    let hbm = CreateCompatibleBitmap(hdc_screen, sc(SET_CW), sc(SET_CH));
    let old_bm = SelectObject(hdc, hbm);
    SetBkMode(hdc, TRANSPARENT);
    let r = sres();
    let page = SETTINGS_PAGE.load(Ordering::Relaxed).min(NAV_ITEMS.len() - 1);
    let reg = TSF_REGISTERED.load(Ordering::Relaxed);

    fill_rect_color(hdc, 0, 0, SET_CW, SET_CH, C_BG());

    // ---- 侧栏 ----
    fill_rect_color(hdc, 0, 0, SIDEBAR_W, SET_CH, C_SIDEBAR());
    fill_rect_color(hdc, SIDEBAR_W - 1, 0, SIDEBAR_W, SET_CH, C_BORDER());
    s_round(hdc, 20, 22, 52, 54, 10, C_ACCENT(), C_ACCENT());
    s_text(hdc, r.f_heading, C_CARD(), 20, 22, 52, 54, "拼", T_CENTER);
    s_text(hdc, r.f_brand, C_TEXT(), 62, 20, SIDEBAR_W - 8, 40, "Rust AI 拼音", T_LINE);
    s_text(hdc, r.f_small, C_MUTED(), 62, 39, SIDEBAR_W - 8, 57, "设置中心", T_LINE);

    let hover = NAV_HOVER.load(Ordering::Relaxed);
    for (i, (icon, label)) in NAV_ITEMS.iter().enumerate() {
        let t = NAV_Y0 + i as i32 * NAV_STEP;
        let (l, rr, b) = (12, SIDEBAR_W - 12, t + NAV_H);
        let selected = i == page;
        if selected {
            s_round(hdc, l, t, rr, b, 10, C_CARD(), C_BORDER());
            s_round(hdc, l + 5, t + 11, l + 9, b - 11, 4, C_ACCENT(), C_ACCENT());
        } else if hover == i as i32 {
            s_round(hdc, l, t, rr, b, 10, C_HOVER(), C_HOVER());
        }
        let icon_col = if selected { C_ACCENT() } else { C_TEXT2() };
        s_text(hdc, r.f_icon, icon_col, l + 18, t, l + 42, b, icon, T_LINE);
        s_text(
            hdc,
            if selected { r.f_body_bold } else { r.f_body },
            if selected { C_TEXT() } else { C_TEXT2() },
            l + 46,
            t,
            rr - 6,
            b,
            label,
            T_LINE,
        );
    }

    s_text(hdc, r.f_small, C_MUTED(), 24, SET_CH - 78, SIDEBAR_W - 10, SET_CH - 60, "当前输入模式", T_LINE);
    s_ellipse(hdc, 24, SET_CH - 51, 32, SET_CH - 43, C_GREEN());
    s_text(
        hdc,
        r.f_body,
        C_TEXT(),
        40,
        SET_CH - 58,
        SIDEBAR_W - 10,
        SET_CH - 36,
        if reg { "系统 TSF 输入法" } else { "全局钩子模式" },
        T_LINE,
    );
    s_text(
        hdc,
        r.f_small,
        C_MUTED(),
        24,
        SET_CH - 32,
        SIDEBAR_W - 10,
        SET_CH - 14,
        &format!("版本 {}", env!("CARGO_PKG_VERSION")),
        T_LINE,
    );

    // ---- 页头 ----
    let (title, sub) = PAGE_HEADERS[page];
    s_text(hdc, r.f_title, C_TEXT(), CARD_L, 16, CARD_R, 48, title, T_LINE);
    s_text(hdc, r.f_small, C_TEXT2(), CARD_L, 50, CARD_R, 70, sub, T_LINE);

    // 页内容由独立的内容子窗口绘制（见 paint_settings_content），这里只画固定不动的页头/侧栏/底栏

    // ---- 底栏 ----
    fill_rect_color(hdc, SIDEBAR_W, FOOTER_Y, SET_CW, SET_CH, C_CARD());
    fill_rect_color(hdc, SIDEBAR_W, FOOTER_Y, SET_CW, FOOTER_Y + 1, C_BORDER());

    BitBlt(hdc_screen, 0, 0, sc(SET_CW), sc(SET_CH), hdc, 0, 0, SRCCOPY);
    SelectObject(hdc, old_bm);
    DeleteObject(hbm);
    DeleteDC(hdc);
    EndPaint(hwnd, &ps);
    SETTINGS_PAINT_DX.store(0, Ordering::Relaxed);
    SETTINGS_PAINT_DY.store(0, Ordering::Relaxed);
    set_ui_scale(prev_scale);
}

/// 设置页可滚动内容区（页头与底栏之间）的绘制。
unsafe fn paint_settings_content(hwnd: isize) {
    let prev_scale = ui_scale();
    set_ui_scale(settings_scale());
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc_screen = BeginPaint(hwnd, &mut ps);
    let cw = SET_CW - SIDEBAR_W;
    let ch = FOOTER_Y - CONTENT_TOP;
    let hdc = CreateCompatibleDC(hdc_screen);
    let hbm = CreateCompatibleBitmap(hdc_screen, sc(cw), sc(ch));
    let old_bm = SelectObject(hdc, hbm);
    SetBkMode(hdc, TRANSPARENT);
    let r = sres();
    let page = SETTINGS_PAGE.load(Ordering::Relaxed).min(NAV_ITEMS.len() - 1);
    let reg = TSF_REGISTERED.load(Ordering::Relaxed);
    let scroll = SETTINGS_SCROLL_Y.load(Ordering::Relaxed);

    SETTINGS_PAINT_DX.store(0, Ordering::Relaxed);
    SETTINGS_PAINT_DY.store(0, Ordering::Relaxed);
    fill_rect_color(hdc, 0, 0, cw, ch, C_BG());

    // 页面绘制函数使用设置窗客户区绝对坐标；平移到内容窗口本地坐标并减去滚动偏移。
    SETTINGS_PAINT_DX.store(-SIDEBAR_W, Ordering::Relaxed);
    SETTINGS_PAINT_DY.store(-CONTENT_TOP - scroll, Ordering::Relaxed);
    match page as u8 {
        PAGE_INPUT => paint_page_input(hdc, &r),
        PAGE_CAND => paint_page_cand(hdc, &r, reg),
        PAGE_LIB => paint_page_lib(hdc, &r),
        PAGE_AI => paint_page_ai(hdc, &r),
        PAGE_DATA => paint_page_data(hdc, &r),
        PAGE_SYNC => paint_page_sync(hdc, &r),
        PAGE_ABOUT => paint_page_about(hdc, &r),
        _ => paint_page_about(hdc, &r),
    }
    SETTINGS_PAINT_DX.store(0, Ordering::Relaxed);
    SETTINGS_PAINT_DY.store(0, Ordering::Relaxed);

    // 滚动条：内容超出可视区时在右侧画一条细滚动条（滑块位置反映当前偏移）
    let content_h = settings_content_height(page, CAND_TAB.load(Ordering::Relaxed));
    let viewport_h = ch;
    if content_h > viewport_h {
        let max_scroll = (content_h - viewport_h).max(1);
        let track_l = cw - 9;
        let track_r = cw - 4;
        s_round(hdc, track_l, 4, track_r, viewport_h - 4, 5, C_SCROLL_TRACK(), C_SCROLL_TRACK());
        let thumb_h = ((viewport_h - 8) as f64 * viewport_h as f64 / content_h as f64)
            .round()
            .max(36.0) as i32;
        let thumb_y = 4 + (((viewport_h - 8 - thumb_h) as f64 * scroll as f64 / max_scroll as f64)
            .round() as i32);
        s_round(hdc, track_l, thumb_y, track_r, thumb_y + thumb_h, 5, C_SCROLL_THUMB(), C_SCROLL_THUMB());
    }

    BitBlt(hdc_screen, 0, 0, sc(cw), sc(ch), hdc, 0, 0, SRCCOPY);
    SelectObject(hdc, old_bm);
    DeleteObject(hbm);
    DeleteDC(hdc);
    EndPaint(hwnd, &ps);
    set_ui_scale(prev_scale);
}

unsafe fn paint_page_ai(hdc: isize, r: &SettingsRes) {
    // 卡片 1：本地模型模式，三选一
    s_card(hdc, 78, 138);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 90, IN_L + 122, 118, "本地模型模式", T_LINE);

    // 卡片 2：内置本地模型（一键下载并运行于 127.0.0.1:18434）
    s_card(hdc, 146, 272);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 158, IN_L + 110, 180, "内置本地模型", T_LINE);
    s_pill(hdc, IN_L + 104, 159, IN_L + 204, 179, "免安装 Ollama", C_GREEN_SOFT(), C_GREEN(), false);
    s_pill(hdc, IN_L + 212, 159, IN_L + 300, 179, "纯本地离线", C_ACCENT_SOFT(), C_ACCENT(), false);
    // 说明文字按当前模式分组：Qwen 模式只介绍 Qwen 两张卡片，星语模式介绍 Nova 四档
    let nova_mode =
        ACTIVE_LOCAL_MODE.load(Ordering::Relaxed) == local_mode_slot(LocalModelMode::NovaGpt2);
    let model_hint = if nova_mode {
        "星语 Nova 内置 / Lite / Large / Ultra 走整句重选；同一时刻只运行一个模型，共用 127.0.0.1:18434"
    } else {
        "Qwen 走候选重排（0.5B / 1.5B）；同一时刻只运行一个模型，共用 127.0.0.1:18434"
    };
    s_text(
        hdc,
        r.f_small,
        C_MUTED(),
        IN_L,
        182,
        IN_R,
        214,
        model_hint,
        DT_WORDBREAK,
    );

    // 卡片 3：本机推理服务配置（仅允许回环地址，支持内置 / Ollama / llama.cpp / LM Studio）
    s_card(hdc, 282, 526);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 294, IN_L + 116, 316, "本机推理服务", T_LINE);
    s_text(
        hdc,
        r.f_small,
        C_ACCENT(),
        IN_L + 118,
        295,
        IN_R,
        316,
        "支持内置 (18434) / Ollama (11434) / llama.cpp (8080) / LM Studio (1234)",
        T_LINE,
    );
    let focused = FOCUSED_EDIT.load(Ordering::Relaxed);
    for (id, y, label) in EDIT_ROWS {
        s_text(hdc, r.f_body, C_TEXT2(), IN_L, y, FIELD_L - 8, y + 32, label, T_LINE);
        if focused == id {
            s_round(hdc, FIELD_L, y, IN_R, y + 32, 8, C_CARD(), C_ACCENT());
            s_round(hdc, FIELD_L + 1, y + 1, IN_R - 1, y + 31, 7, C_CARD(), C_ACCENT());
        } else {
            s_round(hdc, FIELD_L, y, IN_R, y + 32, 8, C_CARD(), C_INPUT_BORDER());
        }
    }
    s_text(hdc, r.f_body, C_TEXT2(), IN_L, ACT_Y, FIELD_L - 8, ACT_Y + 30, "连接检测", T_LINE);

    // 本地模式隐私与选型说明框
    s_round(hdc, IN_L, 460, IN_R, 514, 6, C_BG(), C_BORDER());
    s_text(
        hdc,
        r.f_small,
        C_TEXT2(),
        IN_L + 8,
        463,
        IN_R - 8,
        479,
        "星语模式推荐 Nova-1 Large/Ultra（Qwen3），Lite 为轻量 GPT-2；各模型互斥，同一时刻只运行一个",
        T_LINE,
    );
    s_text(
        hdc,
        r.f_small,
        C_TEXT2(),
        IN_L + 8,
        479,
        IN_R - 8,
        495,
        "隐私安全保证 · 仅允许连接本机回环地址（127.0.0.1 / localhost），绝不联网发送打字内容",
        T_LINE,
    );
    s_text(
        hdc,
        r.f_small,
        C_MUTED(),
        IN_L + 8,
        495,
        IN_R - 8,
        511,
        "性能提示 · 请选择轻量级指令/续写模型（0.5B~3B），避免思考类模型造成选词延迟",
        T_LINE,
    );
}

unsafe fn paint_page_input(hdc: isize, r: &SettingsRes) {
    let sp_on = get_toggle(settings_ctrls_snapshot().btn_scheme_sp);

    // 栏 1：输入方案（全拼 / 双拼）
    s_card(hdc, 78, 150);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 88, IN_R, 108, "输入方案", T_LINE);

    // 栏 2：双拼方案（7 个方案，全拼时整栏置灰）
    s_card(hdc, 158, 274);
    s_text(
        hdc,
        r.f_heading,
        if sp_on { C_TEXT() } else { C_MUTED() },
        IN_L,
        168,
        IN_R,
        190,
        if sp_on {
            "双拼方案"
        } else {
            "双拼方案 · 当前为全拼，不可选"
        },
        T_LINE,
    );

    // 栏 3：模糊音（4 个开关）
    s_card(hdc, 282, 494);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 292, IN_R, 312, "模糊音", T_LINE);
    for i in 1..4 {
        let y = 318 + i * 42 - 2;
        fill_rect_color(hdc, IN_L, y, IN_R, y + 1, C_BORDER());
    }

    // 栏 4：按键纠错 + 成对符号（2 个开关）
    s_card(hdc, 502, 646);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 512, IN_R, 532, "按键纠错", T_LINE);
    // 两个开关之间的分隔线（对齐上方模糊音卡片的分隔样式）
    fill_rect_color(hdc, IN_L, 584, IN_R, 585, C_BORDER());
}

unsafe fn paint_page_cand(hdc: isize, r: &SettingsRes, reg: bool) {
    let tab = CAND_TAB.load(Ordering::Relaxed).min(CAND_TAB_COUNT - 1);

    // 页签条下方的分隔线
    fill_rect_color(hdc, IN_L, 118, IN_R, 119, C_BORDER());

    match tab {
        CAND_TAB_LAYOUT => {
            s_card(hdc, 126, 214);
            s_text(hdc, r.f_heading, C_TEXT(), IN_L, 134, IN_R, 154, "候选栏模式", T_LINE);
            s_card(hdc, 224, 312);
            s_text(hdc, r.f_heading, C_TEXT(), IN_L, 232, IN_R, 252, "候选词排列方式", T_LINE);
            s_card(hdc, 322, 430);
            s_text(
                hdc,
                r.f_small,
                C_MUTED(),
                IN_L,
                388,
                IN_R,
                412,
                "传统模式为原有候选列表；整句输入模式显示星语式字母行 + 词块 + 备选分支",
                T_LINE,
            );
        }
        CAND_TAB_FONT => {
            s_card(hdc, 126, 214);
            s_text(hdc, r.f_heading, C_TEXT(), IN_L, 134, IN_R, 154, "候选词字体", T_LINE);
            s_card(hdc, 224, 330);
            s_text(
                hdc,
                r.f_small,
                C_MUTED(),
                IN_L,
                292,
                IN_R,
                314,
                "字号同时影响候选窗宽度与高度，可选 12 – 26 px",
                T_LINE,
            );
        }
        CAND_TAB_WINDOW => {
            s_card(hdc, 126, 404);
            s_text(hdc, r.f_heading, C_TEXT(), IN_L, 134, IN_R, 154, "窗口样式", T_LINE);
            for y in [206, 260, 314] {
                fill_rect_color(hdc, IN_L, y, IN_R, y + 1, C_BORDER());
            }
            s_text(
                hdc,
                r.f_small,
                C_MUTED(),
                IN_L,
                372,
                IN_R,
                394,
                "圆角为 0 时跟随 Windows 11 系统圆角；自定义半径时改用窗口区域裁切。",
                T_LINE,
            );
        }
        CAND_TAB_PREEDIT => {
            s_card(hdc, 126, 222);
            s_card(hdc, 232, 404);
            s_text(hdc, r.f_heading, C_TEXT(), IN_L, 240, IN_R, 262, "预编辑区显示内容", T_LINE);
            s_text(
                hdc,
                r.f_small,
                C_MUTED(),
                IN_L,
                372,
                IN_R,
                394,
                "双拼下「原始按键」显示 xn hd，「拼音编码」显示 xian hai；全拼模式下两者相同。",
                T_LINE,
            );
        }
        CAND_TAB_NOVA => {
            s_card(hdc, 126, 558);
            s_text(hdc, r.f_heading, C_TEXT(), IN_L, 134, IN_R, 154, "整句面板样式", T_LINE);
            s_text(
                hdc,
                r.f_small,
                C_MUTED(),
                IN_L,
                158,
                IN_R,
                200,
                "整句输入模式下，字母行、词块、备选格与分支线的字号、圆角、留白、间距和颜色都可以自定义（与星语主题字段一一对应）；也可直接编辑配置目录下的 ime_theme.json。",
                DT_WORDBREAK,
            );
            // 预览底板：星语主题编辑器的预览卡用深色底（0.18 灰）
            s_round(hdc, IN_L, 206, IN_R, 456, 12, 0x002E2E2E, C_BORDER());
            let theme = cand_theme();
            let app = cand_app();
            let scale_pct = (settings_scale() * 100.0).round().max(100.0) as i32;
            let dx = SETTINGS_PAINT_DX.load(Ordering::Relaxed);
            let dy = SETTINGS_PAINT_DY.load(Ordering::Relaxed);
            cand_ui::paint_nova_theme_preview(
                hdc,
                sc(IN_L + 12 + dx),
                sc(216 + dy),
                &theme,
                scale_pct,
                app.font_size,
                sc(IN_R - IN_L - 24),
            );
        }
        _ => {
            // 接入方式：全局钩子 / 系统 TSF / 切换说明
            s_card(hdc, 126, 232);
            s_text(hdc, r.f_heading, C_TEXT(), IN_L, 136, IN_L + 100, 158, "全局钩子模式", T_LINE);
            s_pill(hdc, IN_L + 106, 137, IN_L + 178, 157, "免管理员", C_ACCENT_SOFT(), C_ACCENT(), false);
            s_text(
                hdc,
                r.f_small,
                C_TEXT2(),
                IN_L,
                164,
                IN_R - 136,
                224,
                "启动即可在所有窗口中打字，无需注册或管理员权限。通过低级键盘钩子拦截按键并模拟输入上屏；以管理员身份运行的窗口可能无法输入。",
                DT_WORDBREAK,
            );
            if !reg {
                s_pill(hdc, IN_R - 112, 152, IN_R, 184, "当前使用", C_GREEN_SOFT(), C_GREEN(), true);
            }

            s_card(hdc, 240, 346);
            s_text(hdc, r.f_heading, C_TEXT(), IN_L, 250, IN_L + 120, 272, "系统 TSF 输入法", T_LINE);
            s_pill(hdc, IN_L + 126, 251, IN_L + 216, 271, "Win + Space", C_ACCENT_SOFT(), C_ACCENT(), false);
            s_text(
                hdc,
                r.f_small,
                C_TEXT2(),
                IN_L,
                278,
                IN_R - 136,
                338,
                "注册为 Windows 正式输入法，出现在系统语言栏。使用 TSF 原生接口获取光标位置并直接写入文本，兼容性最好。首次注册需要一次管理员授权。",
                DT_WORDBREAK,
            );
            if reg {
                s_pill(hdc, IN_R - 112, 266, IN_R, 298, "当前使用", C_GREEN_SOFT(), C_GREEN(), true);
            }

            s_card(hdc, 354, 500);
            s_text(hdc, r.f_heading, C_TEXT(), IN_L, 364, IN_R, 386, "切换说明", T_LINE);
            s_text(
                hdc,
                r.f_small,
                C_TEXT2(),
                IN_L,
                392,
                IN_R,
                490,
                "两种模式共用同一套词库、个人输入记忆与 AI 设置。注册 TSF 后，按 Win + Space 在系统输入法列表中选择「Rust AI 拼音输入法」即可使用；此时全局钩子会自动停用，避免按键被重复处理。",
                DT_WORDBREAK,
            );
        }
    }
}

unsafe fn paint_page_lib(hdc: isize, r: &SettingsRes) {
    // 卡片 A：系统词库
    s_card(hdc, 78, 190);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 88, IN_R, 108, "系统词库", T_LINE);
    let count = LEXICON_ENTRY_COUNT.load(Ordering::Relaxed);
    s_text(
        hdc,
        r.f_body,
        C_TEXT(),
        IN_L,
        116,
        IN_R,
        136,
        &format!("词条 {} 条（中文 + 英文混输）", fmt_thousands(count)),
        T_LINE,
    );
    s_text(
        hdc,
        r.f_small,
        C_TEXT2(),
        IN_L,
        140,
        IN_R,
        160,
        "来源：雾凇拼音 + 白霜词库 + 万象 Bigram + 英文词典",
        T_LINE,
    );
    s_text(
        hdc,
        r.f_small,
        C_MUTED(),
        IN_L,
        162,
        IN_R,
        182,
        "格式 AIMELX03 · 只读加载，随安装包分发",
        T_LINE,
    );

    // 卡片 B：个人输入记忆
    s_card(hdc, 200, 360);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 210, IN_R - 130, 232, "个人输入记忆", T_LINE);
    s_text(
        hdc,
        r.f_small,
        C_TEXT2(),
        IN_L,
        238,
        IN_R - 130,
        300,
        "常选的字词会自动提升为首选，并记住词语搭配习惯。\n数据仅保存在本机 user_dict.json，不上传云端；清空后不可恢复。",
        DT_WORDBREAK,
    );

    // 卡片 C：词库文件
    s_card(hdc, 370, 474);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 380, IN_R - 140, 402, "词库文件", T_LINE);
    s_text(
        hdc,
        r.f_small,
        C_MUTED(),
        IN_L,
        406,
        IN_R - 140,
        424,
        &lexicon_dir().display().to_string(),
        T_LINE,
    );
}

unsafe fn paint_page_data(hdc: isize, r: &SettingsRes) {
    // 卡片 A：数据目录
    s_card(hdc, 78, 200);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 88, IN_R - 140, 110, "数据目录", T_LINE);
    s_text(
        hdc,
        r.f_small,
        C_TEXT2(),
        IN_L,
        116,
        IN_R - 140,
        136,
        &settings_data_dir().display().to_string(),
        T_LINE,
    );
    s_text(
        hdc,
        r.f_small,
        C_MUTED(),
        IN_L,
        142,
        IN_R - 140,
        190,
        "配置 ime_config.json 与个人词库 user_dict.json 都保存在这里。\n卸载程序不会自动删除该目录。",
        DT_WORDBREAK,
    );

    // 卡片 B：隐私说明
    s_card(hdc, 212, 360);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 222, IN_R, 244, "隐私说明", T_LINE);
    for (i, line) in [
        "· 打字内容、候选与个人记忆仅保存在本机，不上传云端。",
        "· 智能选词只允许连接本机回环地址（127.0.0.1 / localhost）。",
        "· 词库随安装包分发，运行时不联网更新。",
        "· 卸载后如需彻底清理，请手动删除上面的数据目录。",
    ]
    .iter()
    .enumerate()
    {
        let y = 252 + i as i32 * 24;
        s_text(hdc, r.f_small, C_TEXT2(), IN_L, y, IN_R, y + 22, line, T_LINE);
    }

    // 卡片 C：重置
    s_card(hdc, 372, 470);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 382, IN_R - 140, 404, "重置全部设置", T_LINE);
    s_text(
        hdc,
        r.f_small,
        C_MUTED(),
        IN_L,
        410,
        IN_R - 140,
        458,
        "把双拼方案、候选栏样式、模糊音、按键纠错与智能选词恢复默认。\n个人输入记忆不受影响，需要时请到「词库」页清空。",
        DT_WORDBREAK,
    );
}

unsafe fn paint_page_sync(hdc: isize, r: &SettingsRes) {
    // 卡片 1：WebDAV 账号（加高到 260，容纳第 4 行「加密口令」输入框）
    s_card(hdc, 78, 260);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 88, IN_L + 110, 110, "WebDAV 账号", T_LINE);
    s_text(
        hdc,
        r.f_small,
        C_MUTED(),
        IN_L + 112,
        90,
        IN_R,
        110,
        "支持坚果云、Nextcloud、群晖等；远端目录固定为 aipinyin-sync/",
        T_LINE,
    );
    let focused = FOCUSED_EDIT.load(Ordering::Relaxed);
    for (id, y, label) in SYNC_ROWS {
        s_text(hdc, r.f_body, C_TEXT2(), IN_L, y, FIELD_L - 8, y + 32, label, T_LINE);
        if focused == id {
            s_round(hdc, FIELD_L, y, IN_R, y + 32, 8, C_CARD(), C_ACCENT());
            s_round(hdc, FIELD_L + 1, y + 1, IN_R - 1, y + 31, 7, C_CARD(), C_ACCENT());
        } else {
            s_round(hdc, FIELD_L, y, IN_R, y + 32, 8, C_CARD(), C_INPUT_BORDER());
        }
    }

    // 卡片 2：同步内容（整体下移，避开加高后的卡片 1）
    s_card(hdc, 270, 514);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 280, IN_L + 90, 302, "同步内容", T_LINE);
    s_text(
        hdc,
        r.f_small,
        C_MUTED(),
        IN_L + 92,
        282,
        IN_R,
        302,
        "与 iOS 键盘共用同一份远端数据，按条目合并，删除会同步到其他设备",
        T_LINE,
    );

    // 卡片 3：操作。说明文字拆两行，避免长文本被 T_LINE 的省略号截断。
    s_card(hdc, 522, 590);
    s_text(
        hdc,
        r.f_small,
        C_MUTED(),
        IN_L,
        532,
        IN_R - 240,
        580,
        "账号、密码与加密口令仅保存在本机；\n云端只保存密文，两端口令必须一致",
        DT_WORDBREAK,
    );
}

unsafe fn paint_page_about(hdc: isize, r: &SettingsRes) {
    s_card(hdc, 86, 206);
    s_round(hdc, IN_L, 104, IN_L + 52, 156, 14, C_ACCENT(), C_ACCENT());
    s_text(hdc, r.f_title, C_CARD(), IN_L, 104, IN_L + 52, 156, "拼", T_CENTER);
    let tx = IN_L + 70;
    s_text(hdc, r.f_brand, C_TEXT(), tx, 100, IN_R, 124, "Rust AI 拼音输入法", T_LINE);
    s_text(
        hdc,
        r.f_small,
        C_TEXT2(),
        tx,
        128,
        IN_R,
        146,
        &format!(
            "版本 {} · Rust 原生实现 · 纯本地运行，打字内容绝不上传云端",
            env!("CARGO_PKG_VERSION")
        ),
        T_LINE,
    );
    s_text(
        hdc,
        r.f_small,
        C_MUTED(),
        tx,
        150,
        IN_R,
        168,
        "开源许可 · GNU General Public License v3.0",
        T_LINE,
    );
    s_text(
        hdc,
        r.f_small,
        C_MUTED(),
        tx,
        172,
        IN_R,
        190,
        "词库与个人记忆见「词库」页，数据目录见「数据与隐私」页",
        T_LINE,
    );

    s_card(hdc, 218, 556);
    s_text(hdc, r.f_heading, C_TEXT(), IN_L, 230, IN_R, 254, "快捷键", T_LINE);
    for (i, (key, action)) in SHORTCUT_ROWS.iter().enumerate() {
        let y = 264 + i as i32 * 28;
        s_round(hdc, IN_L, y, IN_L + 150, y + 22, 6, C_BG(), C_BORDER());
        s_text(hdc, r.f_small, C_TEXT(), IN_L, y, IN_L + 150, y + 22, key, T_CENTER);
        s_text(hdc, r.f_body, C_TEXT2(), IN_L + 168, y, IN_R, y + 22, action, T_LINE);
    }
}

// ---------------------------------------------------------------------------
// 自绘控件（开关 / 分段选择器 / 按钮）
// ---------------------------------------------------------------------------

fn is_toggle_id(id: isize) -> bool {
    matches!(
        id,
        ID_CHK_AI_ENABLED
            | ID_CHK_Z_ZH
            | ID_CHK_AN_ANG
            | ID_CHK_TYPO
            | ID_CHK_N_L
            | ID_CHK_F_H
            | ID_CHK_PAIRED_SYMBOLS
            | ID_CHK_SHOW_PREEDIT
            | ID_CHK_NOVA_SHOW_SHARE
            | ID_CHK_SYNC_SETTINGS
            | ID_CHK_SYNC_PHRASES
            | ID_CHK_SYNC_CLIPBOARD
            | ID_CHK_SYNC_USER_WORDS
            | ID_CHK_SYNC_AUTO
    )
}

unsafe fn set_toggle(hwnd_ctrl: isize, on: bool) {
    if hwnd_ctrl != 0 {
        SetWindowLongPtrW(hwnd_ctrl, GWLP_USERDATA, on as isize);
        InvalidateRect(hwnd_ctrl, null(), 0);
    }
}

unsafe fn get_toggle(hwnd_ctrl: isize) -> bool {
    hwnd_ctrl != 0 && GetWindowLongPtrW(hwnd_ctrl, GWLP_USERDATA) != 0
}

/// 输入方案选中态：全拼 / 双拼 两个分段按钮的 USERDATA 各存布尔值；
/// 双拼方案按钮同样存布尔值，全拼时整栏置灰不可点。
unsafe fn apply_scheme_ui(ctrls: &SettingsControls, scheme: ShuangpinScheme) {
    let sp_on = scheme != ShuangpinScheme::None;
    if let Some(idx) = ShuangpinScheme::ALL.iter().position(|s| *s == scheme) {
        LAST_SHUANGPIN.store(idx, Ordering::Relaxed);
    }
    set_toggle(ctrls.btn_scheme_full, !sp_on);
    set_toggle(ctrls.btn_scheme_sp, sp_on);
    for (i, &hwnd) in ctrls.btn_schemes.iter().enumerate() {
        set_toggle(hwnd, ShuangpinScheme::ALL.get(i).copied() == Some(scheme));
    }
    sync_scheme_enabled(ctrls);
}

/// 全拼时把「双拼方案」整栏置灰：按钮禁用（点不动）+ 重绘成灰色。
/// 切页后也要重新应用一次，否则新建的按钮会保持默认的可用状态。
unsafe fn sync_scheme_enabled(ctrls: &SettingsControls) {
    let sp_on = get_toggle(ctrls.btn_scheme_sp);
    for &hwnd in ctrls.btn_schemes.iter() {
        if hwnd != 0 {
            EnableWindow(hwnd, sp_on as i32);
            InvalidateRect(hwnd, null(), 0);
        }
    }
}

unsafe fn get_scheme_from_ctrls(ctrls: &SettingsControls) -> ShuangpinScheme {
    if !get_toggle(ctrls.btn_scheme_sp) {
        return ShuangpinScheme::None;
    }
    for (i, &hwnd) in ctrls.btn_schemes.iter().enumerate() {
        if get_toggle(hwnd) {
            if let Some(scheme) = ShuangpinScheme::ALL.get(i) {
                return *scheme;
            }
        }
    }
    ShuangpinScheme::ALL[0]
}

unsafe fn get_window_text_string(h: isize) -> String {
    let len = GetWindowTextLengthW(h);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 2];
    let n = GetWindowTextW(h, buf.as_mut_ptr(), len + 1);
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

unsafe fn settings_draw_item(dis: &DRAWITEMSTRUCT) {
    // 自绘控件上报的 rcItem 是物理像素（设置窗是 PER_MONITOR_AWARE_V2），
    // 而下面的排版全部按 96 DPI 的逻辑像素写 —— 22px 行高、18px 副标题、右侧留 64px。
    // 两者直接混用就是上一版的裁剪 bug：200% 下字体已经是 28px，行高却还是 22px。
    //
    // 这里统一换成逻辑坐标，并把绘制上下文切到设置窗的比例，
    // 由 s_round / s_ellipse / s_text / fill_rect_struct 负责放大回物理像素。
    let prev_scale = ui_scale();
    set_ui_scale(settings_scale());
    let rc = RECT {
        left: to_logical(dis.rc_item.left),
        top: to_logical(dis.rc_item.top),
        right: to_logical(dis.rc_item.right),
        bottom: to_logical(dis.rc_item.bottom),
    };
    settings_draw_item_inner(dis, &rc);
    set_ui_scale(prev_scale);
}

/// 真正画一个自绘控件。`rc` 是逻辑坐标（96 DPI 基准）
/// 统一的「可选卡片」外观：选中时强调色描边 + 浅底 + 强调色文字，右侧一枚圆形对钩。
///
/// 分段按钮（全拼/双拼）、双拼方案项、候选排列方式、模型档位都用它，
/// 保证整个设置界面里「选中」永远是同一个样子。
unsafe fn s_choice_card(
    hdc: isize,
    r: &SettingsRes,
    rc: &RECT,
    label: &str,
    selected: bool,
    enabled: bool,
    font: isize,
    radius: i32,
) {
    let (fill, border, fg) = if !enabled {
        (C_DISABLED_BG(), C_BORDER(), C_DISABLED())
    } else if selected {
        (C_ACCENT_SOFT(), C_ACCENT(), C_ACCENT())
    } else {
        (C_CARD(), C_INPUT_BORDER(), C_TEXT())
    };
    s_round(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, fill, border);
    if selected && enabled {
        // 2px 描边：再套一圈 1px 内缩的同色边
        s_round(
            hdc,
            rc.left + 1,
            rc.top + 1,
            rc.right - 1,
            rc.bottom - 1,
            (radius - 1).max(1),
            fill,
            border,
        );
    }
    let badge = if selected && enabled { 26 } else { 0 };
    s_text(
        hdc,
        if selected { r.f_body_bold } else { font },
        fg,
        rc.left + 14,
        rc.top,
        rc.right - 8 - badge,
        rc.bottom,
        label,
        T_LINE,
    );
    if selected && enabled {
        let cy = (rc.top + rc.bottom) / 2;
        let cx = rc.right - 18;
        s_ellipse(hdc, cx - 8, cy - 8, cx + 8, cy + 8, C_ACCENT());
        s_text(hdc, r.f_small, C_CARD(), cx - 8, cy - 8, cx + 8, cy + 8, "✓", T_CENTER);
    }
}

unsafe fn settings_draw_item_inner(dis: &DRAWITEMSTRUCT, rc: &RECT) {
    let r = sres();
    let hdc = dis.hdc;
    let rc = *rc;
    let id = dis.ctl_id as isize;
    let pressed = dis.item_state & ODS_SELECTED != 0;
    let enabled = IsWindowEnabled(dis.hwnd_item) != 0;
    let text = get_window_text_string(dis.hwnd_item);
    let h = rc.bottom - rc.top;

    SetBkMode(hdc, TRANSPARENT);
    fill_rect_struct(hdc, &rc, C_CARD());

    if is_toggle_id(id) {
        let on = get_toggle(dis.hwnd_item);
        let (title, desc) = text.split_once('\n').unwrap_or((text.as_str(), ""));
        // 紧凑行（h < 48）改用小字号，避免两行文字被 40px 行高裁掉
        let (title_font, title_h) = if h >= 48 { (r.f_body, 22) } else { (r.f_small, 18) };
        let ty = rc.top + ((h - (title_h + 18)) / 2).max(1);
        s_text(hdc, title_font, C_TEXT(), rc.left, ty, rc.right - 64, ty + title_h, title, T_LINE);
        s_text(hdc, r.f_small, C_MUTED(), rc.left, ty + title_h, rc.right - 64, ty + title_h + 18, desc, T_LINE);
        let (sw, sh) = (44, 24);
        let sx = rc.right - sw;
        let sy = rc.top + (h - sh) / 2;
        let track = if on { C_ACCENT() } else { C_TOGGLE_OFF() };
        s_round(hdc, sx, sy, sx + sw, sy + sh, sh, track, track);
        let kx = if on { sx + sw - 21 } else { sx + 3 };
        s_ellipse(hdc, kx, sy + 3, kx + 18, sy + 21, C_CARD());
        return;
    }

    // 分段按钮（全拼 / 双拼）：与方案项共用同一套选中样式，文字居中
    if matches!(id, ID_BTN_SCHEME_FULL | ID_BTN_SCHEME_SP) {
        let on = get_toggle(dis.hwnd_item);
        let (fill, border, fg) = if !enabled {
            (C_DISABLED_BG(), C_BORDER(), C_DISABLED())
        } else if on {
            (C_ACCENT_SOFT(), C_ACCENT(), C_ACCENT())
        } else {
            (C_CARD(), C_INPUT_BORDER(), C_TEXT())
        };
        s_round(hdc, rc.left, rc.top, rc.right, rc.bottom, 8, fill, border);
        if on && enabled {
            s_round(hdc, rc.left + 1, rc.top + 1, rc.right - 1, rc.bottom - 1, 7, fill, border);
        }
        s_text(
            hdc,
            if on { r.f_body_bold } else { r.f_body },
            fg,
            rc.left + 4,
            rc.top,
            rc.right - 4,
            rc.bottom,
            &text,
            T_CENTER,
        );
        return;
    }

    // 双拼方案项：统一的「可选卡片」
    if (ID_BTN_SCHEME_BASE..ID_BTN_SCHEME_BASE + SCHEME_BTN_COUNT as isize).contains(&id) {
        let on = get_toggle(dis.hwnd_item);
        s_choice_card(hdc, &r, &rc, &text, on, enabled, r.f_body, 8);
        return;
    }

    // 候选与界面：子页签（选中项加粗 + 底部强调色下划线）
    if (ID_BTN_CANDTAB_BASE..ID_BTN_CANDTAB_BASE + CAND_TAB_COUNT as isize).contains(&id) {
        let on = get_toggle(dis.hwnd_item);
        if on {
            s_round(hdc, rc.left + 6, rc.top + 2, rc.right - 6, rc.bottom - 2, 8, C_ACCENT_SOFT(), C_ACCENT_SOFT());
            fill_rect_color(hdc, rc.left + 12, rc.bottom - 4, rc.right - 12, rc.bottom - 1, C_ACCENT());
        } else if pressed {
            s_round(hdc, rc.left + 6, rc.top + 2, rc.right - 6, rc.bottom - 2, 8, C_PRESSED(), C_PRESSED());
        }
        s_text(
            hdc,
            if on { r.f_body_bold } else { r.f_body },
            if on { C_ACCENT() } else { C_TEXT2() },
            rc.left,
            rc.top,
            rc.right,
            rc.bottom,
            &text,
            T_CENTER,
        );
        return;
    }

    // 候选与界面：候选栏模式 / 横排纵向、字体、预编辑显示方式（统一的可选卡片，支持两行说明）
    if matches!(
        id,
        ID_BTN_MODE_TRAD
            | ID_BTN_MODE_SENT
            | ID_BTN_LAYOUT_H
            | ID_BTN_LAYOUT_V
            | ID_BTN_PREEDIT_RAW
            | ID_BTN_PREEDIT_PINYIN
            | ID_BTN_LOCAL_OFF
            | ID_BTN_LOCAL_QWEN
            | ID_BTN_LOCAL_GPT2
    ) || (ID_BTN_FONT_BASE..ID_BTN_FONT_BASE + 4).contains(&id)
    {
        let on = get_toggle(dis.hwnd_item);
        let (fill, border, fg) = if on {
            (C_ACCENT_SOFT(), C_ACCENT(), C_ACCENT())
        } else {
            (C_CARD(), C_INPUT_BORDER(), C_TEXT())
        };
        s_round(hdc, rc.left, rc.top, rc.right, rc.bottom, 8, fill, border);
        if on {
            s_round(hdc, rc.left + 1, rc.top + 1, rc.right - 1, rc.bottom - 1, 7, fill, border);
        }
        let (title, desc) = text.split_once('\n').unwrap_or((text.as_str(), ""));
        // 选中时右侧要留出对钩徽标的位置，避免文字被徽标压住
        let text_r = if on { rc.right - 30 } else { rc.right - 4 };
        if desc.is_empty() {
            s_text(
                hdc,
                if on { r.f_body_bold } else { r.f_body },
                fg,
                rc.left + 4,
                rc.top,
                text_r,
                rc.bottom,
                title,
                T_CENTER,
            );
        } else {
            // 两行卡片：标题与说明各占一行，避免 20px 行高下两段文字相互压边
            s_text(hdc, r.f_body, fg, rc.left + 12, rc.top + 2, text_r, rc.top + 20, title, T_LINE);
            s_text(hdc, r.f_small, C_MUTED(), rc.left + 12, rc.top + 21, text_r, rc.bottom - 2, desc, T_LINE);
        }
        if on {
            let cy = rc.top + 16;
            let cx = rc.right - 16;
            s_ellipse(hdc, cx - 8, cy - 8, cx + 8, cy + 8, C_ACCENT());
            s_text(hdc, r.f_small, C_CARD(), cx - 8, cy - 8, cx + 8, cy + 8, "✓", T_CENTER);
        }
        return;
    }

    // 步进器的「−」「+」小方块
    if matches!(
        id,
        ID_BTN_PAGE_SIZE_DEC
            | ID_BTN_PAGE_SIZE_INC
            | ID_BTN_FONT_SIZE_DEC
            | ID_BTN_FONT_SIZE_INC
            | ID_BTN_OPACITY_DEC
            | ID_BTN_OPACITY_INC
            | ID_BTN_RADIUS_DEC
            | ID_BTN_RADIUS_INC
            | ID_BTN_ROW_H_DEC
            | ID_BTN_ROW_H_INC
            | ID_BTN_ROW_GAP_DEC
            | ID_BTN_ROW_GAP_INC
            | ID_BTN_PREEDIT_SIZE_DEC
            | ID_BTN_PREEDIT_SIZE_INC
    ) {
        let (fill, border) = if pressed {
            (C_PRESSED(), C_INPUT_BORDER())
        } else {
            (C_CARD(), C_INPUT_BORDER())
        };
        s_round(hdc, rc.left, rc.top, rc.right, rc.bottom, 8, fill, border);
        s_text(hdc, r.f_body_bold, C_TEXT(), rc.left, rc.top, rc.right, rc.bottom, &text, T_CENTER);
        return;
    }

    if let Some(tier) = nova_tile_tier(id) {
        let slot = nova_tier_slot(tier);
        let mode_selected =
            ACTIVE_LOCAL_MODE.load(Ordering::Relaxed) == local_mode_slot(LocalModelMode::NovaGpt2);
        let downloading = DOWNLOADING_NOVA_TIER.load(Ordering::Relaxed) == slot;
        let downloaded = ManagedLocalLlm::is_nova_tier_downloaded(tier);
        let active = mode_selected && ACTIVE_NOVA_TIER.load(Ordering::Relaxed) == slot && downloaded;
        let (fill, border, title_col, title_font) = if active || downloading {
            (C_ACCENT_SOFT(), C_ACCENT(), C_ACCENT(), r.f_body_bold)
        } else if pressed {
            (C_PRESSED(), C_INPUT_BORDER(), C_TEXT(), r.f_body_bold)
        } else {
            (C_CARD(), C_INPUT_BORDER(), C_TEXT(), r.f_body_bold)
        };
        s_round(hdc, rc.left, rc.top, rc.right, rc.bottom, 10, fill, border);
        if active || downloading {
            s_round(hdc, rc.left + 1, rc.top + 1, rc.right - 1, rc.bottom - 1, 9, fill, border);
        }
        let (sub, sub_col) = if downloading {
            ("下载中…".to_string(), C_ACCENT())
        } else if active {
            ("使用中".to_string(), C_GREEN())
        } else if downloaded {
            ("已下载 · 切换".to_string(), C_MUTED())
        } else {
            (format!("下载 {}", tier.approx_size()), C_MUTED())
        };
        s_text(hdc, title_font, title_col, rc.left + 8, rc.top + 5, rc.right - 6, rc.top + 24, &text, T_LINE);
        s_text(hdc, r.f_small, sub_col, rc.left + 8, rc.top + 24, rc.right - 6, rc.bottom - 5, &sub, T_LINE);
        if active {
            let cy = rc.top + 14;
            let cx = rc.right - 14;
            s_ellipse(hdc, cx - 7, cy - 7, cx + 7, cy + 7, C_ACCENT());
            s_text(hdc, r.f_small, C_CARD(), cx - 7, cy - 7, cx + 7, cy + 7, "✓", T_CENTER);
        }
        return;
    }

    if let Some(tier) = tile_tier(id) {
        let slot = tier_slot(tier);
        let active = ACTIVE_BUILTIN_TIER.load(Ordering::Relaxed) == slot;
        let enabled = ACTIVE_BUILTIN_ENABLED.load(Ordering::Relaxed);
        let downloading = DOWNLOADING_TIER.load(Ordering::Relaxed) == slot;
        let downloaded = ManagedLocalLlm::is_tier_downloaded(tier);
        let size_txt = match tier {
            BuiltinModelTier::Qwen05B => "398 MB",
            BuiltinModelTier::Qwen15B => "986 MB",
        };

        let (fill, border, title_col, title_font) = if active || downloading {
            (C_ACCENT_SOFT(), C_ACCENT(), C_ACCENT(), r.f_body_bold)
        } else if pressed {
            (C_PRESSED(), C_INPUT_BORDER(), C_TEXT(), r.f_body_bold)
        } else {
            (C_CARD(), C_INPUT_BORDER(), C_TEXT(), r.f_body_bold)
        };
        s_round(hdc, rc.left, rc.top, rc.right, rc.bottom, 10, fill, border);
        if active || downloading {
            // 选中态使用 2px 强调色描边
            s_round(hdc, rc.left + 1, rc.top + 1, rc.right - 1, rc.bottom - 1, 9, fill, border);
        }

        let (sub, sub_col) = if downloading {
            ("正在下载 / 启动…".to_string(), C_ACCENT())
        } else if active && enabled {
            ("使用中 · GPU 加速".to_string(), C_GREEN())
        } else if active {
            ("已选择 · 本地大模型未开启".to_string(), C_TEXT2())
        } else if downloaded {
            ("已下载 · 点击切换到此模型".to_string(), C_MUTED())
        } else {
            (format!("点击下载并启用 · {size_txt}"), C_MUTED())
        };

        let badge_w = if active { 30 } else { 0 };
        s_text(hdc, title_font, title_col, rc.left + 14, rc.top + 5, rc.right - 10 - badge_w, rc.top + 24, &text, T_LINE);
        s_text(hdc, r.f_small, sub_col, rc.left + 14, rc.top + 24, rc.right - 10 - badge_w, rc.bottom - 5, &sub, T_LINE);

        if active {
            // 右侧圆形勾选徽标
            let cy = (rc.top + rc.bottom) / 2;
            let cx = rc.right - 22;
            let badge_col = if enabled { C_ACCENT() } else { C_TOGGLE_OFF() };
            s_ellipse(hdc, cx - 10, cy - 10, cx + 10, cy + 10, badge_col);
            s_text(hdc, r.f_body_bold, C_CARD(), cx - 10, cy - 10, cx + 10, cy + 10, "✓", T_CENTER);
        }
        return;
    }

    let primary = matches!(
        id,
        ID_BTN_SAVE | ID_BTN_REG_TSF | ID_BTN_SYNC_NOW | ID_BTN_USER_WORD_ADD
    );
    let (fill, border, fg) = match (primary, pressed) {
        (true, false) => (C_ACCENT(), C_ACCENT(), C_CARD()),
        (true, true) => (C_ACCENT_DARK(), C_ACCENT_DARK(), C_CARD()),
        (false, false) => (C_CARD(), C_INPUT_BORDER(), C_TEXT()),
        (false, true) => (C_PRESSED(), C_INPUT_BORDER(), C_TEXT()),
    };
    s_round(hdc, rc.left, rc.top, rc.right, rc.bottom, 8, fill, border);
    s_text(
        hdc,
        if primary { r.f_body_bold } else { r.f_body },
        fg,
        rc.left + 4,
        rc.top,
        rc.right - 4,
        rc.bottom,
        &text,
        T_CENTER,
    );
}

// ---------------------------------------------------------------------------
// 设置值 <-> 控件
// ---------------------------------------------------------------------------

unsafe fn populate_settings_controls(ctrls: &SettingsControls, cfg: &ImePersistentConfig) {
    refresh_builtin_tier_state(cfg);
    apply_local_mode_ui(ctrls, cfg.local_model_mode);
    set_ctrl_text(ctrls.edt_api_base, &cfg.ai_config.api_base);
    // 星语模式下的模型名称由当前 Nova 档位决定，不能继续显示 Qwen 的内置模型名
    let model_text = if cfg.local_model_mode == LocalModelMode::NovaGpt2 {
        let base = ManagedLocalLlm::nova_tier_for_config(&cfg.nova_config)
            .unwrap_or(NovaModelTier::Gpt2V1)
            .model_id()
            .to_string();
        if nova_inproc_active() {
            format!("{base}（进程内）")
        } else {
            base
        }
    } else {
        cfg.ai_config.model.clone()
    };
    set_ctrl_text(ctrls.edt_model, &model_text);

    let f = &cfg.fuzzy_config;
    set_toggle(ctrls.chk_z_zh, f.z_zh && f.c_ch && f.s_sh);
    set_toggle(ctrls.chk_an_ang, f.an_ang && f.en_eng && f.in_ing);
    set_toggle(ctrls.chk_typo, f.typo_correction);
    set_toggle(ctrls.chk_n_l, f.n_l);
    set_toggle(ctrls.chk_f_h, f.f_h);
    set_toggle(ctrls.chk_paired_symbols, cfg.paired_symbols);
    apply_scheme_ui(ctrls, cfg.shuangpin);
    // 候选与界面：外观暂存 + 控件回填
    let app = cfg.candidate_appearance.clone();
    store_pending_app(&app);
    sync_cand_controls(&ctrls.cand, &app);
    set_toggle(
        ctrls.cand.layout_h,
        cfg.candidate_layout == CandidateLayout::Horizontal,
    );
    set_toggle(
        ctrls.cand.layout_v,
        cfg.candidate_layout == CandidateLayout::Vertical,
    );
    set_toggle(
        ctrls.btn_mode_trad,
        cfg.candidate_mode == CandidateMode::Traditional,
    );
    set_toggle(
        ctrls.btn_mode_sent,
        cfg.candidate_mode == CandidateMode::Sentence,
    );
    let tab = CAND_TAB.load(Ordering::Relaxed).min(CAND_TAB_COUNT - 1);
    for (i, &h) in ctrls.cand.tabs.iter().enumerate() {
        set_toggle(h, i == tab);
    }

    // 同步页：WebDAV 配置与勾选项（只读本机 sync_config.json）
    let sc = ime_tsf_win::sync::SyncConfig::load();
    set_ctrl_text(ctrls.edt_sync_url, &sc.url);
    set_ctrl_text(ctrls.edt_sync_user, &sc.username);
    set_ctrl_text(ctrls.edt_sync_pass, &sc.password);
    set_ctrl_text(ctrls.edt_sync_encryption_passphrase, &sc.encryption_passphrase);
    set_toggle(ctrls.chk_sync_settings, sc.sync_settings);
    set_toggle(ctrls.chk_sync_phrases, sc.sync_phrases);
    set_toggle(ctrls.chk_sync_clipboard, sc.sync_clipboard);
    set_toggle(ctrls.chk_sync_user_words, sc.sync_user_words);
    set_toggle(ctrls.chk_sync_auto, sc.auto_sync);
}

/// 读取同步页输入框与勾选项，保留 base 中已有的上次同步信息
unsafe fn collect_sync_config(
    ctrls: &SettingsControls,
    base: &ime_tsf_win::sync::SyncConfig,
) -> ime_tsf_win::sync::SyncConfig {
    let mut cfg = base.clone();
    cfg.url = get_ctrl_text(ctrls.edt_sync_url).trim().to_string();
    cfg.username = get_ctrl_text(ctrls.edt_sync_user).trim().to_string();
    cfg.password = get_ctrl_text(ctrls.edt_sync_pass);
    cfg.encryption_passphrase = get_ctrl_text(ctrls.edt_sync_encryption_passphrase);
    cfg.sync_settings = get_toggle(ctrls.chk_sync_settings);
    cfg.sync_phrases = get_toggle(ctrls.chk_sync_phrases);
    cfg.sync_clipboard = get_toggle(ctrls.chk_sync_clipboard);
    cfg.sync_user_words = get_toggle(ctrls.chk_sync_user_words);
    cfg.auto_sync = get_toggle(ctrls.chk_sync_auto);
    cfg
}

/// 同步页底部状态栏默认文案（进入同步页时显示）
fn sync_status_line() -> String {
    let cfg = ime_tsf_win::sync::SyncConfig::load();
    if !cfg.last_result.is_empty() {
        if cfg.last_result.starts_with("同步失败") {
            format!("上次{}", cfg.last_result)
        } else {
            format!("上次同步：{}", cfg.last_result)
        }
    } else if cfg.is_valid() {
        if cfg.auto_sync {
            "自动同步已开启（数据变化、打开剪贴板/常用语面板或每 5 分钟）；也可点「立即同步」。".to_string()
        } else {
            "点击「测试连接」检查账号，或直接点击「立即同步」。".to_string()
        }
    } else {
        "填写 WebDAV 网址、账号和密码，勾选要同步的数据后点击「立即同步」。".to_string()
    }
}

/// 标记本地数据有变化：自动同步会在 5 秒防抖后静默执行
fn mark_auto_sync_dirty() {
    AUTO_SYNC_DIRTY_AT_MS.store(mono_ms().max(1), Ordering::Relaxed);
}

/// 把同步结果里的设置与用户词应用到全局状态，返回用于刷新设置页控件的快照
unsafe fn apply_sync_outcome_global(
    outcome: &ime_tsf_win::sync::SyncOutcome,
) -> Option<(SettingsControls, ImePersistentConfig)> {
    let mut updated: Option<(SettingsControls, ImePersistentConfig)> = None;
    if let Ok(mut guard) = GLOBAL_STATE.lock() {
        if let Some(st) = guard.as_mut() {
            if let Some(settings) = outcome.settings.as_ref() {
                settings.apply_to(&mut st.persistent_cfg);
                st.session.apply_persistent_config(&st.persistent_cfg);
                if let Err(e) = sync_nova_generator(st) {
                    eprintln!("[nova] 同步后重建 Nova 调度器失败：{e}");
                }
                refresh_builtin_tier_state(&st.persistent_cfg);
                let _ = st.persistent_cfg.save();
            }
            if !outcome.user_words_remove.is_empty() || !outcome.user_words_add.is_empty() {
                for (code, text) in &outcome.user_words_remove {
                    let _ = st.session.core.forget_user_word(code, text);
                }
                for (code, text) in &outcome.user_words_add {
                    let _ = st.session.core.add_user_word(code, text);
                }
                st.session.core.flush_user_dict();
            }
            updated = Some((st.settings_ctrls, st.persistent_cfg.clone()));
        }
    }
    updated
}

/// 在后台线程执行一次同步，并把结果写回设置页、候选与剪贴板/常用语面板。
/// 调用方负责保证 `SYNC_OP_IN_PROGRESS` 未被占用。
unsafe fn spawn_auto_sync(cfg: ime_tsf_win::sync::SyncConfig) {
    if SYNC_OP_IN_PROGRESS.swap(true, Ordering::SeqCst) {
        return;
    }
    AUTO_SYNC_DIRTY_AT_MS.store(0, Ordering::Relaxed);
    let (persistent, words, hwnd_settings) = match GLOBAL_STATE.lock() {
        Ok(g) => match g.as_ref() {
            Some(st) => (
                st.persistent_cfg.clone(),
                st.session
                    .core
                    .list_user_words()
                    .into_iter()
                    .map(|(c, t, _)| (c, t))
                    .collect::<Vec<_>>(),
                st.hwnd_settings,
            ),
            None => (ImePersistentConfig::default(), Vec::new(), 0),
        },
        Err(_) => (ImePersistentConfig::default(), Vec::new(), 0),
    };
    std::thread::spawn(move || unsafe {
        let res = ime_tsf_win::sync::sync(&cfg, &persistent, &words);
        SYNC_OP_IN_PROGRESS.store(false, Ordering::SeqCst);
        match res {
            Ok(outcome) => {
                AUTO_SYNC_FAIL_COUNT.store(0, Ordering::Relaxed);
                AUTO_SYNC_LAST_FAIL_MS.store(0, Ordering::Relaxed);
                let _ = apply_sync_outcome_global(&outcome);
                let mut final_cfg = ime_tsf_win::sync::SyncConfig::load();
                final_cfg.last_sync_at = now_wall_ms();
                final_cfg.last_result = outcome.summary.clone();
                let _ = final_cfg.save();
                if hwnd_settings != 0 {
                    if IsWindowVisible(hwnd_settings) != 0
                        && SETTINGS_PAGE.load(Ordering::Relaxed) == PAGE_SYNC as usize
                    {
                        let ctrls = settings_ctrls_snapshot();
                        set_ctrl_text(ctrls.lbl_status, &format!("自动{}", outcome.summary));
                    }
                    PostMessageW(hwnd_settings, WM_APP_SETTINGS_REFRESH, 0, 0);
                }
                sync_ui_windows();
                let panel = PANEL_HWND.load(Ordering::Relaxed);
                if panel != 0 {
                    PostMessageW(panel, WM_APP_PANEL_REFRESH, 0, 0);
                }
            }
            Err(e) => {
                AUTO_SYNC_FAIL_COUNT.fetch_add(1, Ordering::Relaxed);
                AUTO_SYNC_LAST_FAIL_MS.store(mono_ms().max(1), Ordering::Relaxed);
                let mut final_cfg = ime_tsf_win::sync::SyncConfig::load();
                final_cfg.last_result = format!("同步失败：{e}");
                let _ = final_cfg.save();
                if hwnd_settings != 0
                    && IsWindowVisible(hwnd_settings) != 0
                    && SETTINGS_PAGE.load(Ordering::Relaxed) == PAGE_SYNC as usize
                {
                    let ctrls = settings_ctrls_snapshot();
                    set_ctrl_text(ctrls.lbl_status, &format!("自动同步失败：{e}"));
                }
            }
        }
    });
}

/// 打开剪贴板/常用语面板时立即触发一次自动同步：
/// 不受「数据变化 5 秒防抖」和「5 分钟周期」限制，让面板打开就能看到另一台设备刚同步的数据。
unsafe fn trigger_sync_on_panel_open() {
    if SYNC_OP_IN_PROGRESS.load(Ordering::SeqCst) {
        return;
    }
    let cfg = ime_tsf_win::sync::SyncConfig::load();
    if !cfg.auto_sync || !cfg.is_valid() || !cfg.has_any_category() {
        return;
    }
    spawn_auto_sync(cfg);
}

/// 自动同步定时检查：配置有效且开启自动同步时，按「数据变化防抖 / 5 分钟周期 / 失败退避」触发后台同步
unsafe fn auto_sync_tick() {
    if SYNC_OP_IN_PROGRESS.load(Ordering::SeqCst) {
        return;
    }
    let cfg = ime_tsf_win::sync::SyncConfig::load();
    if !cfg.auto_sync || !cfg.is_valid() || !cfg.has_any_category() {
        return;
    }
    let now_mono = mono_ms();
    let dirty_at = AUTO_SYNC_DIRTY_AT_MS.load(Ordering::Relaxed);
    let dirty_due = dirty_at != 0 && now_mono.saturating_sub(dirty_at) >= AUTO_SYNC_DEBOUNCE_MS;
    let now_wall = now_wall_ms();
    let periodic_due =
        cfg.last_sync_at <= 0 || now_wall.saturating_sub(cfg.last_sync_at) >= AUTO_SYNC_INTERVAL_MS;
    if !dirty_due && !periodic_due {
        return;
    }
    let fails = AUTO_SYNC_FAIL_COUNT.load(Ordering::Relaxed);
    if fails > 0 {
        let backoff = match fails {
            1 => 60_000,
            2 => 120_000,
            3 => 300_000,
            _ => 600_000,
        };
        if now_mono.saturating_sub(AUTO_SYNC_LAST_FAIL_MS.load(Ordering::Relaxed)) < backoff {
            return;
        }
    }
    spawn_auto_sync(cfg);
}

unsafe fn read_settings_controls_into_cfg(ctrls: &SettingsControls, cfg: &mut ImePersistentConfig) {
    cfg.local_model_mode = if get_toggle(ctrls.btn_local_gpt2) {
        LocalModelMode::NovaGpt2
    } else if get_toggle(ctrls.btn_local_qwen) {
        LocalModelMode::QwenRerank
    } else {
        LocalModelMode::Off
    };
    cfg.normalize_model_mode();
    cfg.ai_config.provider = AiProvider::LocalQwen;
    cfg.ai_config.api_base = get_ctrl_text(ctrls.edt_api_base);
    // 星语模式下「模型名称」只是当前档位的展示值，不覆盖 Qwen 侧的配置，切回 Qwen 时仍保留原模型名
    if cfg.local_model_mode != LocalModelMode::NovaGpt2 {
        cfg.ai_config.model = get_ctrl_text(ctrls.edt_model);
    }

    let z_zh = get_toggle(ctrls.chk_z_zh);
    let an_ang = get_toggle(ctrls.chk_an_ang);
    cfg.fuzzy_config.z_zh = z_zh;
    cfg.fuzzy_config.c_ch = z_zh;
    cfg.fuzzy_config.s_sh = z_zh;
    cfg.fuzzy_config.an_ang = an_ang;
    cfg.fuzzy_config.en_eng = an_ang;
    cfg.fuzzy_config.in_ing = an_ang;
    cfg.fuzzy_config.typo_correction = get_toggle(ctrls.chk_typo);
    cfg.fuzzy_config.n_l = get_toggle(ctrls.chk_n_l);
    cfg.fuzzy_config.f_h = get_toggle(ctrls.chk_f_h);
    cfg.paired_symbols = get_toggle(ctrls.chk_paired_symbols);
    cfg.shuangpin = get_scheme_from_ctrls(ctrls);
    cfg.candidate_layout = if get_toggle(ctrls.cand.layout_v) {
        CandidateLayout::Vertical
    } else {
        CandidateLayout::Horizontal
    };
    cfg.candidate_mode = if get_toggle(ctrls.btn_mode_sent) {
        CandidateMode::Sentence
    } else {
        CandidateMode::Traditional
    };

    // 候选外观：数值在步进器里直接改 `PENDING_APP`，这里只补上「按钮式」的开关项
    let mut app = pending_app();
    app.show_preedit = get_toggle(ctrls.cand.show_preedit);
    app.preedit_mode = if get_toggle(ctrls.cand.preedit_pinyin) {
        PreeditMode::Pinyin
    } else {
        PreeditMode::RawKeys
    };
    app.clamp();
    cfg.candidate_appearance = app;
}

// ---------------------------------------------------------------------------
// 候选与界面：暂存值 ↔ 控件 的双向同步
// ---------------------------------------------------------------------------

/// 用户在这一页改了但还没保存的候选外观（步进器直接改这里，保存时读走）
fn pending_app() -> CandidateAppearance {
    PENDING_APP
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(cand_app)
}

fn store_pending_app(app: &CandidateAppearance) {
    if let Ok(mut g) = PENDING_APP.lock() {
        *g = Some(app.clone());
    }
}

/// 把一份 `CandidateAppearance` 灌进控件：选中态（USERDATA）+ 各数值文本
unsafe fn sync_cand_controls(ctrls: &CandCtrls, app: &CandidateAppearance) {
    for (i, &h) in ctrls.fonts.iter().enumerate() {
        let fam = CAND_FONT_FAMILIES.get(i).map(|(_, f)| *f).unwrap_or("");
        set_toggle(h, app.font_family.eq_ignore_ascii_case(fam));
    }
    set_toggle(ctrls.show_preedit, app.show_preedit);
    set_toggle(ctrls.preedit_pinyin, app.preedit_mode == PreeditMode::Pinyin);
    set_toggle(ctrls.preedit_raw, app.preedit_mode == PreeditMode::RawKeys);
    set_toggle(ctrls.nova_show_share, cand_theme().show_share);

    set_ctrl_text(ctrls.page_size_val, &format!("{} 个", app.page_size));
    set_ctrl_text(ctrls.font_size_val, &format!("{} px", app.font_size));
    set_ctrl_text(ctrls.opacity_val, &format!("{}%", app.opacity));
    let radius_text = if app.corner_radius == 0 {
        "跟随系统".to_string()
    } else {
        format!("{} px", app.corner_radius)
    };
    set_ctrl_text(ctrls.radius_val, &radius_text);
    set_ctrl_text(ctrls.row_h_val, &format!("{} px", app.row_height));
    set_ctrl_text(ctrls.row_gap_val, &format!("{} px", app.row_spacing));
    set_ctrl_text(ctrls.preedit_size_val, &format!("{} px", app.preedit_font_size));
}

/// 改一项暂存值后立即回写控件，供步进器的「−」「+」使用
unsafe fn bump_pending_app(ctrls: &CandCtrls, f: impl FnOnce(&mut CandidateAppearance)) {
    let mut app = pending_app();
    f(&mut app);
    app.clamp();
    store_pending_app(&app);
    sync_cand_controls(ctrls, &app);
}

/// 使用 GDI 渲染带圆角蓝底与白色「拼」字的 32 位 BGRA 图标像素（Top-Down）
unsafe fn render_ime_icon_bgra(size: i32) -> Vec<u32> {
    let bmi = BITMAPINFOHEADER {
        bi_size: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        bi_width: size,
        bi_height: -size, // Top-down DIB
        bi_planes: 1,
        bi_bit_count: 32,
        bi_compression: 0,
        bi_size_image: (size * size * 4) as u32,
        bi_x_pels_per_meter: 0,
        bi_y_pels_per_meter: 0,
        bi_clr_used: 0,
        bi_clr_important: 0,
    };
    let hdc = CreateCompatibleDC(0);
    let mut bits_ptr: *mut u32 = std::ptr::null_mut();
    let hbm = CreateDIBSection(hdc, &bmi, 0, &mut bits_ptr, 0, 0);
    if hbm == 0 || bits_ptr.is_null() {
        if hdc != 0 {
            DeleteDC(hdc);
        }
        return vec![0xFF25_63EB; (size * size) as usize];
    }
    let old_bm = SelectObject(hdc, hbm);
    let count = (size * size) as usize;
    let slice = std::slice::from_raw_parts_mut(bits_ptr, count);
    slice.fill(0);

    let font_face = to_wide("Microsoft YaHei UI");
    let font_h = -((size * 68) / 100).max(11);
    let h_font = CreateFontW(font_h, 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 0, font_face.as_ptr());
    let old_f = SelectObject(hdc, h_font);
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, rgb(255, 255, 255));
    let mut rc_txt = RECT {
        left: 0,
        top: 0,
        right: size,
        bottom: size,
    };
    let wide_pin: Vec<u16> = OsStr::new("拼").encode_wide().collect();
    DrawTextW(
        hdc,
        wide_pin.as_ptr(),
        wide_pin.len() as i32,
        &mut rc_txt,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
    GdiFlush();

    let rad = (size as f32) * 0.22;
    let half = (size as f32) * 0.5;
    let box_ext = half - rad - 0.5;
    let mut out = vec![0u32; count];

    for y in 0..size {
        let fy = (y as f32 + 0.5 - half).abs() - box_ext;
        // 白色键帽底（与 assets/rust_ai_ime.ico 方案一致）：顶部纯白 → 底部 #EEF1FA
        let t_grad = (y as u32 * 255) / (size.max(1) as u32);
        let bg_r = (255 * (255 - t_grad) + 238 * t_grad) / 255;
        let bg_g = (255 * (255 - t_grad) + 241 * t_grad) / 255;
        let bg_b = (255 * (255 - t_grad) + 250 * t_grad) / 255;

        for x in 0..size {
            let fx = (x as f32 + 0.5 - half).abs() - box_ext;
            let dist = (fx.max(0.0).powi(2) + fy.max(0.0).powi(2)).sqrt()
                + fx.max(fy).min(0.0)
                - rad;
            if dist >= 0.5 {
                out[(y * size + x) as usize] = 0;
                continue;
            }
            let edge_alpha = if dist <= -0.5 {
                255u32
            } else {
                ((0.5 - dist) * 255.0).clamp(0.0, 255.0) as u32
            };
            let raw = slice[(y * size + x) as usize];
            let lum = ((raw & 0xFF)
                .max((raw >> 8) & 0xFF)
                .max((raw >> 16) & 0xFF))
                .min(255);
            // 「拼」字蓝→紫对角渐变：#2F6BFF → #9B3CF0
            let t_diag = ((x + y) as u32 * 255) / ((2 * size).max(1) as u32);
            let fg_r = (47 * (255 - t_diag) + 155 * t_diag) / 255;
            let fg_g = (107 * (255 - t_diag) + 60 * t_diag) / 255;
            let fg_b = (255 * (255 - t_diag) + 240 * t_diag) / 255;
            // 键帽描边 #C9D0E6
            let (bg_r, bg_g, bg_b) = if dist > -1.5 { (201, 208, 230) } else { (bg_r, bg_g, bg_b) };
            let r = (bg_r * (255 - lum) + fg_r * lum) / 255;
            let g = (bg_g * (255 - lum) + fg_g * lum) / 255;
            let b = (bg_b * (255 - lum) + fg_b * lum) / 255;
            // Premultiplied / straight ARGB in BGRA little-endian u32: 0xAARRGGBB
            out[(y * size + x) as usize] = (edge_alpha << 24) | (r << 16) | (g << 8) | b;
        }
    }

    SelectObject(hdc, old_f);
    DeleteObject(h_font);
    SelectObject(hdc, old_bm);
    DeleteObject(hbm);
    DeleteDC(hdc);
    out
}

/// 创建窗口标题栏与任务栏使用的 Win32 `HICON`（蓝底圆角「拼」字图标）
unsafe fn create_ime_hicon(size: i32) -> isize {
    let pixels = render_ime_icon_bgra(size);
    let bmi = BITMAPINFOHEADER {
        bi_size: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        bi_width: size,
        bi_height: -size,
        bi_planes: 1,
        bi_bit_count: 32,
        bi_compression: 0,
        bi_size_image: (size * size * 4) as u32,
        bi_x_pels_per_meter: 0,
        bi_y_pels_per_meter: 0,
        bi_clr_used: 0,
        bi_clr_important: 0,
    };
    let hdc = CreateCompatibleDC(0);
    let mut bits_ptr: *mut u32 = std::ptr::null_mut();
    let hbm_color = CreateDIBSection(hdc, &bmi, 0, &mut bits_ptr, 0, 0);
    if hbm_color == 0 || bits_ptr.is_null() {
        if hdc != 0 {
            DeleteDC(hdc);
        }
        return 0;
    }
    std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits_ptr, pixels.len());
    let hbm_mask = CreateBitmap(size, size, 1, 1, null());
    let ii = ICONINFO {
        f_icon: 1,
        x_hotspot: 0,
        y_hotspot: 0,
        hbm_mask,
        hbm_color,
    };
    let h_icon = CreateIconIndirect(&ii);
    if hbm_mask != 0 {
        DeleteObject(hbm_mask);
    }
    DeleteObject(hbm_color);
    DeleteDC(hdc);
    h_icon
}

/// 内置多尺寸（16~256px）输入法图标，与构建脚本嵌入 exe 资源的图标为同一文件
const EMBEDDED_IME_ICO: &[u8] = include_bytes!("../../assets/rust_ai_ime.ico");

/// 写出供 Windows TSF 语言栏 (`Win + Space`) 使用的多尺寸 `.ico` 图标文件（内容未变化时不重复写入）
unsafe fn ensure_ime_ico_file(target_dir: &std::path::Path) -> Option<PathBuf> {
    let ico_path = target_dir.join("rust_ai_ime.ico");
    if std::fs::read(&ico_path).map(|b| b == EMBEDDED_IME_ICO).unwrap_or(false) {
        return Some(ico_path);
    }
    std::fs::write(&ico_path, EMBEDDED_IME_ICO).ok().map(|_| ico_path)
}

/// 从 exe 内嵌资源（图标 ID 1）加载指定尺寸的 HICON；若资源缺失则回退到 GDI 实时绘制
unsafe fn load_ime_hicon(size: i32) -> isize {
    const IMAGE_ICON: u32 = 1;
    let h = LoadImageW(GetModuleHandleW(null()), 1 as *const u16, IMAGE_ICON, size, size, 0);
    if h != 0 {
        h
    } else {
        create_ime_hicon(size)
    }
}

/// 查找并确保 `ime_tsf_win.dll` 及图标已部署到 `%LOCALAPPDATA%\RustAiPinyinIME\`
///
/// 但**安装器装过就别动**：Inno Setup 会把组件装进 `System32\IME\RustAIPinyin` 并注册，
/// 这里若照旧复制到用户目录再注册，等于把安装器的成果覆盖掉，
/// 而且会把 DLL 指回用户可写路径 —— 管理员进程和 UWP/AppContainer 宿主就加载不到了。
fn ensure_tsf_dll_installed() -> Option<PathBuf> {
    // 注册表已指向一个「不在 %LOCALAPPDATA% 下、且确实存在」的 DLL → 这是安装器部署的，
    // 直接用，不复制、不改注册表。用户目录里那份是旧行为留下的：见到它仍按老路覆盖升级。
    if let Some(registered) = registered_tip_dll_path() {
        let path = PathBuf::from(&registered);
        let under_local_app_data = std::env::var_os("LOCALAPPDATA")
            .map(|p| path.starts_with(PathBuf::from(p)))
            .unwrap_or(false);
        if path.exists() && !under_local_app_data {
            return Some(path);
        }
    }
    let target_dir = std::env::var("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("RustAiPinyinIME"))
        .unwrap_or_else(|_| PathBuf::from("."));
    let _ = std::fs::create_dir_all(&target_dir);
    ensure_appcontainer_dir_acl(&target_dir);
    unsafe {
        let _ = ensure_ime_ico_file(&target_dir);
    }
    let installed_dll = target_dir.join("ime_tsf_win.dll");

    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("ime_tsf_win.dll"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("ime_tsf_win.dll"));
        candidates.push(cwd.join("dist").join("ime_tsf_win.dll"));
    }

    for src in candidates {
        if src.exists() {
            if src != installed_dll {
                if std::fs::copy(&src, &installed_dll).is_err() {
                    // 若旧版 DLL 已被宿主进程加载占用，在 NTFS 下可先将其重命名为 .old 再写入新 DLL
                    let old_bak = target_dir.join(format!(
                        "ime_tsf_win.{}.old",
                        std::process::id()
                    ));
                    let _ = std::fs::remove_file(&old_bak);
                    let _ = std::fs::rename(&installed_dll, &old_bak);
                    let _ = std::fs::copy(&src, &installed_dll);
                }
            }
            if installed_dll.exists() {
                return Some(installed_dll);
            }
            return Some(src);
        }
    }
    if installed_dll.exists() {
        Some(installed_dll)
    } else {
        None
    }
}

/// 查找并部署 32 位 TSF 组件 `ime_tsf_win_x86.dll`（WPS Office 等 32 位程序只能加载 32 位 TSF DLL，
/// 需使用 `SysWOW64\regsvr32.exe` 注册到 `HKCR\WOW6432Node\CLSID`）
fn ensure_tsf_x86_dll_installed() -> Option<PathBuf> {
    // 同 ensure_tsf_dll_installed：安装器部署过 32 位组件（SysWOW64\IME）就直接用那份
    if let Some(registered) = registered_tip_dll_path_x86() {
        let path = PathBuf::from(&registered);
        let under_local_app_data = std::env::var_os("LOCALAPPDATA")
            .map(|p| path.starts_with(PathBuf::from(p)))
            .unwrap_or(false);
        if path.exists() && !under_local_app_data {
            return Some(path);
        }
    }
    let target_dir = std::env::var("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("RustAiPinyinIME"))
        .unwrap_or_else(|_| PathBuf::from("."));
    let installed_dll = target_dir.join("ime_tsf_win_x86.dll");
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("ime_tsf_win_x86.dll"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("ime_tsf_win_x86.dll"));
        candidates.push(cwd.join("dist").join("ime_tsf_win_x86.dll"));
    }
    for src in candidates {
        if src.exists() && src != installed_dll {
            if std::fs::copy(&src, &installed_dll).is_err() {
                let old_bak = target_dir.join(format!("ime_tsf_win_x86.{}.old", std::process::id()));
                let _ = std::fs::remove_file(&old_bak);
                let _ = std::fs::rename(&installed_dll, &old_bak);
                let _ = std::fs::copy(&src, &installed_dll);
            }
            break;
        }
    }
    if installed_dll.exists() {
        Some(installed_dll)
    } else {
        None
    }
}

/// 词库文件所在目录（用于「打开词库目录」）
fn lexicon_dir() -> PathBuf {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            roots.push(d.to_path_buf());
            if let Some(p) = d.parent() {
                roots.push(p.to_path_buf());
            }
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("RustAiPinyinIME"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    for root in roots {
        for rel in ["data/compiled/merged_lexicon.bin", "merged_lexicon.bin"] {
            let p = root.join(rel);
            if p.exists() {
                return p.parent().map(|d| d.to_path_buf()).unwrap_or(root);
            }
        }
    }
    settings_data_dir().join("data").join("compiled")
}

/// 配置文件与个人数据目录
fn settings_data_dir() -> PathBuf {
    ImePersistentConfig::default_config_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn open_folder(path: &std::path::Path) {
    let _ = std::process::Command::new("explorer").arg(path).spawn();
}

/// 当前页/子页签下可滚动内容的总高度（逻辑像素，含底部留白）。
unsafe fn settings_content_height(page: usize, tab: usize) -> i32 {
    let mut bottom = 0i32;
    if let Ok(g) = SETTINGS_PAGE_CTRLS.lock() {
        for e in g.iter() {
            if e.page == PAGE_ALWAYS {
                continue;
            }
            if e.page as usize == page && (e.tab == TAB_ANY || e.tab as usize == tab) {
                bottom = bottom.max(e.y + e.h);
            }
        }
    }
    let painted = match page as u8 {
        PAGE_INPUT => 646,
        PAGE_CAND => {
            if tab == CAND_TAB_NOVA as usize {
                558
            } else {
                500
            }
        }
        PAGE_LIB => 474,
        PAGE_AI => 526,
        PAGE_DATA => 470,
        PAGE_SYNC => 590,
        PAGE_ABOUT => 556,
        _ => 0,
    };
    let content_bottom = bottom.max(painted) + 10;
    (content_bottom - CONTENT_TOP).max(FOOTER_Y - CONTENT_TOP)
}

/// 应用纵向滚动偏移：同步所有页内子控件的位置并重绘内容区。
unsafe fn settings_apply_scroll(y: i32) {
    let content = SETTINGS_CONTENT_HWND.load(Ordering::Relaxed);
    if content == 0 {
        return;
    }
    let page = SETTINGS_PAGE.load(Ordering::Relaxed).min(NAV_ITEMS.len() - 1);
    let tab = CAND_TAB.load(Ordering::Relaxed);
    let viewport_h = FOOTER_Y - CONTENT_TOP;
    let content_h = settings_content_height(page, tab);
    let max_scroll = (content_h - viewport_h).max(0);
    let y = y.clamp(0, max_scroll);
    SETTINGS_SCROLL_Y.store(y, Ordering::Relaxed);
    let list = SETTINGS_PAGE_CTRLS
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    // 设置窗是 PER_MONITOR_AWARE_V2 窗口而主线程默认未感知 DPI：SetWindowPos 前必须切上下文，
    // 否则 sc_settings 算好的物理坐标会被系统再按缩放乘一遍（与 layout_model_tiles 同理）。
    let prev_dpi = set_thread_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    for e in list {
        if e.page == PAGE_ALWAYS {
            continue;
        }
        SetWindowPos(
            e.hwnd,
            0,
            sc_settings(e.x - SIDEBAR_W),
            sc_settings(e.y - CONTENT_TOP - y),
            sc_settings(e.w),
            sc_settings(e.h),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    if prev_dpi != 0 {
        set_thread_dpi_context(prev_dpi);
    }
    InvalidateRect(content, null(), 0);
    UpdateWindow(content);
}

unsafe fn settings_scroll_by(delta: i32) {
    let cur = SETTINGS_SCROLL_Y.load(Ordering::Relaxed);
    settings_apply_scroll(cur + delta);
}

/// 设置窗内按控件 ID 查找子控件（页内控件挂在可滚动内容子窗口下，不再直属设置窗）。
unsafe fn settings_dlg_item(hwnd: isize, id: i32) -> isize {
    let content = SETTINGS_CONTENT_HWND.load(Ordering::Relaxed);
    if content != 0 {
        let h = GetDlgItem(content, id);
        if h != 0 {
            return h;
        }
    }
    GetDlgItem(hwnd, id)
}

/// 重绘设置窗固定区域与可滚动内容区。
unsafe fn settings_redraw_all(hwnd: isize) {
    InvalidateRect(hwnd, null(), 0);
    let content = SETTINGS_CONTENT_HWND.load(Ordering::Relaxed);
    if content != 0 {
        InvalidateRect(content, null(), 0);
    }
}

/// 以未滚动的绝对逻辑坐标摆放页内控件（记录原始位置，滚动时按偏移重排）。
unsafe fn settings_place_ctrl(h: isize, x: i32, y: i32, w: i32, hgt: i32) {
    if h == 0 {
        return;
    }
    if let Ok(mut g) = SETTINGS_PAGE_CTRLS.lock() {
        if let Some(e) = g.iter_mut().find(|e| e.hwnd == h) {
            e.x = x;
            e.y = y;
            e.w = w;
            e.h = hgt;
        }
    }
    let scroll = SETTINGS_SCROLL_Y.load(Ordering::Relaxed);
    let prev_dpi = set_thread_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    SetWindowPos(
        h,
        0,
        sc_settings(x - SIDEBAR_W),
        sc_settings(y - CONTENT_TOP - scroll),
        sc_settings(w),
        sc_settings(hgt),
        SWP_NOZORDER | SWP_NOACTIVATE,
    );
    if prev_dpi != 0 {
        set_thread_dpi_context(prev_dpi);
    }
}

/// 切换设置页：只显示属于当前页（以及当前子页签）的子控件，并按 TSF 注册状态显示对应的模式按钮
unsafe fn set_settings_page(hwnd: isize, page: usize) {
    let page = page.min(NAV_ITEMS.len() - 1);
    SETTINGS_PAGE.store(page, Ordering::Relaxed);
    let reg = TSF_REGISTERED.load(Ordering::Relaxed);
    let ctrls = settings_ctrls_snapshot();
    let tab = CAND_TAB.load(Ordering::Relaxed);
    let list = SETTINGS_PAGE_CTRLS
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    for e in list {
        let h = e.hwnd;
        let p = e.page;
        let t = e.tab;
        let mut visible = p == PAGE_ALWAYS || (p as usize == page && (t == TAB_ANY || t as usize == tab));
        if h == ctrls.btn_reg_tsf {
            visible &= !reg;
        }
        if h == ctrls.btn_unreg_tsf {
            visible &= reg;
        }
        // 内置模型卡片按当前本地模型模式分组显示：Qwen 组前 2 张、星语组后 4 张
        if let Some(slot) = MODEL_TILE_HWNDS
            .iter()
            .position(|a| a.load(Ordering::Relaxed) == h)
        {
            let show_qwen = ACTIVE_LOCAL_MODE.load(Ordering::Relaxed)
                != local_mode_slot(LocalModelMode::NovaGpt2);
            visible &= if show_qwen { slot < 2 } else { slot >= 2 };
        }
        ShowWindow(h, if visible { SW_SHOW } else { SW_HIDE });
    }
    // 输入与纠错页：全拼时「双拼方案」整栏置灰
    if page == PAGE_INPUT as usize {
        sync_scheme_enabled(&ctrls);
    }
    // 切页/切子页签回到顶部，并同步内容区控件位置与绘制
    SETTINGS_SCROLL_Y.store(0, Ordering::Relaxed);
    settings_apply_scroll(0);
    settings_redraw_all(hwnd);
}

unsafe fn show_settings_window() {
    let mut hwnd_settings = 0;
    let mut ctrls = SettingsControls::default();
    let mut cfg_snapshot = ImePersistentConfig::default();

    if let Ok(guard) = GLOBAL_STATE.lock() {
        if let Some(st) = guard.as_ref() {
            hwnd_settings = st.hwnd_settings;
            ctrls = st.settings_ctrls;
            cfg_snapshot = st.persistent_cfg.clone();
        }
    }
    if hwnd_settings != 0 {
        TSF_REGISTERED.store(is_tsf_com_registered(), Ordering::Relaxed);
        populate_settings_controls(&ctrls, &cfg_snapshot);
        set_settings_page(hwnd_settings, SETTINGS_PAGE.load(Ordering::Relaxed));
        ShowWindow(hwnd_settings, SW_SHOW);
        BringWindowToTop(hwnd_settings);
        SetForegroundWindow(hwnd_settings);
    }
}

/// 在后台线程中以管理员权限执行 regsvr32（注册或注销 TSF 组件），完成后通知设置窗口刷新
unsafe fn run_tsf_registration(hwnd: isize, ctrls: SettingsControls, register: bool) {
    if TSF_OP_IN_PROGRESS.swap(true, Ordering::SeqCst) {
        set_ctrl_text(ctrls.lbl_status, "正在处理上一次的注册请求，请稍候…");
        return;
    }
    let Some(dll_path) = ensure_tsf_dll_installed() else {
        TSF_OP_IN_PROGRESS.store(false, Ordering::SeqCst);
        set_ctrl_text(ctrls.lbl_status, "未找到 ime_tsf_win.dll，请确认安装目录中包含该组件。");
        return;
    };
    set_ctrl_text(
        ctrls.lbl_status,
        if register {
            "正在请求管理员权限注册系统输入法，请在弹出的 UAC 窗口中点击「是」…"
        } else {
            "正在请求管理员权限注销系统输入法，请在弹出的 UAC 窗口中点击「是」…"
        },
    );
    let dll32_path = ensure_tsf_x86_dll_installed();
    std::thread::spawn(move || unsafe {
        let dll_str = dll_path.to_string_lossy().replace('\'', "''");
        let args = if register {
            format!("'/s','\"{dll_str}\"'")
        } else {
            format!("'/u','/s','\"{dll_str}\"'")
        };
        let mut ps_cmd = format!("Start-Process regsvr32.exe -ArgumentList {args} -Verb RunAs -Wait");
        // 同时注册 / 注销 32 位组件（WPS Office 等 32 位程序），使用 SysWOW64 下的 32 位 regsvr32；
        // 写入临时脚本后以管理员权限执行一次，只弹出一个 UAC 确认
        if let Some(p32) = dll32_path.as_ref() {
            let u = if register { "" } else { "/u " };
            let script = format!(
                "Start-Process \"$env:windir\\System32\\regsvr32.exe\" -ArgumentList '{u}/s \"{d64}\"' -Wait\r\nStart-Process \"$env:windir\\SysWOW64\\regsvr32.exe\" -ArgumentList '{u}/s \"{d32}\"' -Wait\r\n",
                d64 = dll_path.to_string_lossy().replace('\'', "''"),
                d32 = p32.to_string_lossy().replace('\'', "''"),
            );
            let script_path = std::env::temp_dir().join("rust_ai_ime_tsf_register.ps1");
            // 带 UTF-8 BOM，避免 Windows PowerShell 5.1 以 GBK 解析含中文用户名的路径
            let mut bytes = vec![0xEF, 0xBB, 0xBF];
            bytes.extend_from_slice(script.as_bytes());
            if std::fs::write(&script_path, &bytes).is_ok() {
                let sp = script_path.to_string_lossy().replace('\'', "''");
                ps_cmd = format!(
                    "Start-Process powershell.exe -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','\"{sp}\"'"
                );
            }
        }
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_cmd])
            .status();

        let registered = is_tsf_com_registered();
        if registered {
            let _ = activate_tsf_profile_for_current_user();
        }
        TSF_REGISTERED.store(registered, Ordering::Relaxed);
        TSF_MODE_ACTIVE.store(registered, Ordering::Relaxed);
        let mut hwnd_cand = 0;
        if let Ok(mut guard) = GLOBAL_STATE.lock() {
            if let Some(st) = guard.as_mut() {
                st.tsf_mode_active = registered;
                hwnd_cand = st.hwnd_cand;
            }
        }
        let msg = match (register, registered) {
            (true, true) => "已注册为系统输入法。按 Win + Space 选择「Rust AI 拼音输入法」即可使用，全局钩子已自动停用。",
            (true, false) => "注册未完成（可能取消了管理员授权），继续使用全局钩子模式。",
            (false, false) => "已切换回全局钩子模式，无需切换系统输入法即可直接打字。",
            (false, true) => "注销未完成（可能取消了管理员授权），系统输入法仍处于注册状态。",
        };
        set_ctrl_text(ctrls.lbl_status, msg);
        TSF_OP_IN_PROGRESS.store(false, Ordering::SeqCst);
        PostMessageW(hwnd, WM_APP_SETTINGS_REFRESH, 0, 0);
        if hwnd_cand != 0 {
            PostMessageW(hwnd_cand, WM_APP_TSF_SYNC, 0, 0);
        }
    });
}

/// 根据光标在内容区内的逻辑 y 坐标把滚动条拖到对应偏移（以滑块中心跟随光标）。
unsafe fn settings_scroll_from_thumb_y(ly: i32) {
    let viewport_h = FOOTER_Y - CONTENT_TOP;
    let page = SETTINGS_PAGE.load(Ordering::Relaxed).min(NAV_ITEMS.len() - 1);
    let content_h = settings_content_height(page, CAND_TAB.load(Ordering::Relaxed));
    let max_scroll = (content_h - viewport_h).max(0);
    if max_scroll == 0 {
        return;
    }
    let thumb_h = (((viewport_h - 8) as f64 * viewport_h as f64 / content_h as f64)
        .round()
        .max(36.0) as i32)
        .min(viewport_h - 8);
    let track_span = (viewport_h - 8 - thumb_h).max(1);
    let ratio = ((ly - 4 - thumb_h / 2) as f64 / track_span as f64).clamp(0.0, 1.0);
    settings_apply_scroll((ratio * max_scroll as f64).round() as i32);
}

/// 可滚动内容子窗口的窗口过程：负责页内容绘制、滚动条拖动/滚轮，并把子控件的
/// WM_COMMAND / WM_DRAWITEM / 颜色消息转发给设置窗统一处理。
unsafe extern "system" fn wnd_proc_settings_content(
    hwnd: isize,
    msg: u32,
    w_param: usize,
    l_param: isize,
) -> isize {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint_settings_content(hwnd);
            0
        }
        0x0111 /* WM_COMMAND */
        | 0x002B /* WM_DRAWITEM */
        | 0x0138 /* WM_CTLCOLORSTATIC */
        | 0x0133 /* WM_CTLCOLOREDIT */ => {
            let parent = GetParent(hwnd);
            if parent != 0 {
                SendMessageW(parent, msg, w_param, l_param)
            } else {
                DefWindowProcW(hwnd, msg, w_param, l_param)
            }
        }
        0x0020 /* WM_SETCURSOR */ => {
            let child = w_param as isize;
            if child != hwnd {
                // 子控件（按钮等）的鼠标指针交给设置窗统一判定（手型光标）
                let parent = GetParent(hwnd);
                if parent != 0 {
                    return SendMessageW(parent, msg, w_param, l_param);
                }
            } else {
                let viewport_h = FOOTER_Y - CONTENT_TOP;
                let cw = SET_CW - SIDEBAR_W;
                let page = SETTINGS_PAGE.load(Ordering::Relaxed).min(NAV_ITEMS.len() - 1);
                let content_h = settings_content_height(page, CAND_TAB.load(Ordering::Relaxed));
                if content_h > viewport_h {
                    let prev = set_thread_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                    let mut pt = POINT { x: 0, y: 0 };
                    GetCursorPos(&mut pt);
                    ScreenToClient(hwnd, &mut pt);
                    if prev != 0 {
                        set_thread_dpi_context(prev);
                    }
                    let lx = to_logical(pt.x);
                    let ly = to_logical(pt.y);
                    if lx >= cw - 16 && ly >= 0 && ly <= viewport_h {
                        SetCursor(LoadCursorW(0, IDC_HAND as *const u16));
                        return 1;
                    }
                }
            }
            DefWindowProcW(hwnd, msg, w_param, l_param)
        }
        0x0201 /* WM_LBUTTONDOWN */ => {
            let lx = to_logical((l_param & 0xFFFF) as i16 as i32);
            let ly = to_logical(((l_param >> 16) & 0xFFFF) as i16 as i32);
            let viewport_h = FOOTER_Y - CONTENT_TOP;
            let cw = SET_CW - SIDEBAR_W;
            let page = SETTINGS_PAGE.load(Ordering::Relaxed).min(NAV_ITEMS.len() - 1);
            let content_h = settings_content_height(page, CAND_TAB.load(Ordering::Relaxed));
            if content_h > viewport_h && lx >= cw - 16 && ly >= 0 && ly <= viewport_h {
                SETTINGS_SCROLL_DRAGGING.store(true, Ordering::Relaxed);
                SetCapture(hwnd);
                settings_scroll_from_thumb_y(ly);
                return 0;
            }
            0
        }
        0x0200 /* WM_MOUSEMOVE */ => {
            if SETTINGS_SCROLL_DRAGGING.load(Ordering::Relaxed) {
                let ly = to_logical(((l_param >> 16) & 0xFFFF) as i16 as i32);
                settings_scroll_from_thumb_y(ly);
            }
            0
        }
        0x0202 /* WM_LBUTTONUP */ => {
            if SETTINGS_SCROLL_DRAGGING.swap(false, Ordering::Relaxed) {
                ReleaseCapture();
            }
            0
        }
        0x0215 /* WM_CAPTURECHANGED */ => {
            SETTINGS_SCROLL_DRAGGING.store(false, Ordering::Relaxed);
            0
        }
        0x020A /* WM_MOUSEWHEEL */ => {
            let delta = (((w_param >> 16) & 0xFFFF) as i16) as i32;
            if delta != 0 {
                let notches = if delta.abs() >= 120 { delta / 120 } else if delta > 0 { 1 } else { -1 };
                settings_scroll_by(-notches * 48);
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

/// 设置窗口过程
unsafe extern "system" fn wnd_proc_settings(
    hwnd: isize,
    msg: u32,
    w_param: usize,
    l_param: isize,
) -> isize {
    match msg {
        WM_CREATE => {
            create_settings_resources();
            let r = sres();
            let h_inst = GetModuleHandleW(null());

            // 可滚动内容子窗口：覆盖页头下方到底栏上方，页内控件都是它的子窗口（超出部分被裁剪）。
            let content_class = to_wide("RustAiGlobalImeSettingsContentV1");
            let content = CreateWindowExW(
                0x0001_0000, /* WS_EX_CONTROLPARENT：让 IsDialogMessage 的 Tab 顺序进入嵌套控件 */
                content_class.as_ptr(),
                to_wide("").as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                sc_settings(SIDEBAR_W),
                sc_settings(CONTENT_TOP),
                sc_settings(SET_CW - SIDEBAR_W),
                sc_settings(FOOTER_Y - CONTENT_TOP),
                hwnd,
                0,
                h_inst,
                null(),
            );
            SETTINGS_CONTENT_HWND.store(content, Ordering::Relaxed);
            SETTINGS_SCROLL_Y.store(0, Ordering::Relaxed);
            if let Ok(mut g) = SETTINGS_PAGE_CTRLS.lock() {
                g.clear();
            }

            let mk = |cls: &str, text: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: isize, page: u8, font: isize| -> isize {
                let c_w = to_wide(cls);
                let t_w = to_wide(text);
                // 页内控件挂在可滚动内容窗口下（坐标换算为内容窗口本地坐标）；底栏等常驻控件仍直属设置窗。
                let (parent, px, py) = if page == PAGE_ALWAYS {
                    (hwnd, x, y)
                } else {
                    (content, x - SIDEBAR_W, y - CONTENT_TOP)
                };
                let hc = CreateWindowExW(0, c_w.as_ptr(), t_w.as_ptr(), WS_CHILD | style, sc_settings(px), sc_settings(py), sc_settings(w), sc_settings(h), parent, id, h_inst, null());
                SendMessageW(hc, WM_SETFONT, font as usize, 0);
                if let Ok(mut g) = SETTINGS_PAGE_CTRLS.lock() {
                    g.push(SettingsCtrlEntry { hwnd: hc, page, tab: TAB_ANY, x, y, w, h });
                }
                if cls == "BUTTON" {
                    if let Ok(mut g) = SETTINGS_HAND_CTRLS.lock() {
                        g.push(hc);
                    }
                }
                hc
            };
            let btn = |text: &str, x: i32, y: i32, w: i32, h: i32, id: isize, page: u8| -> isize {
                mk("BUTTON", text, BS_OWNERDRAW | WS_TABSTOP, x, y, w, h, id, page, r.f_body)
            };
            let edit = |y: i32, id: isize, page: u8| -> isize {
                mk("EDIT", "", ES_AUTOHSCROLL | WS_TABSTOP, FIELD_L + 10, y + 6, IN_R - FIELD_L - 20, 20, id, page, r.f_body)
            };

            // ---- 第 1 页：输入与纠错 ----
            // 栏 1「输入方案」：全拼 / 双拼 分段选择
            let seg_w = (IN_R - IN_L - 8) / 2;
            let btn_scheme_full = btn("全拼", IN_L, 112, seg_w, 32, ID_BTN_SCHEME_FULL, PAGE_INPUT);
            let btn_scheme_sp = btn(
                "双拼",
                IN_L + seg_w + 8,
                112,
                seg_w,
                32,
                ID_BTN_SCHEME_SP,
                PAGE_INPUT,
            );

            // 栏 2「双拼方案」：4 列排列（8 个方案正好 4×2）；全拼时整栏置灰
            let mut btn_schemes = [0isize; SCHEME_BTN_COUNT];
            {
                let cols = 4i32;
                let gap = 8i32;
                let cell_w = (IN_R - IN_L - gap * (cols - 1)) / cols;
                for (i, scheme) in ShuangpinScheme::ALL.iter().enumerate() {
                    let col = i as i32 % cols;
                    let row = i as i32 / cols;
                    let x = IN_L + col * (cell_w + gap);
                    let y = 196 + row * 38;
                    btn_schemes[i] = btn(
                        scheme.label(),
                        x,
                        y,
                        cell_w,
                        32,
                        ID_BTN_SCHEME_BASE + i as isize,
                        PAGE_INPUT,
                    );
                }
            }

            // 模糊音：4 个开关
            let fuzzy_rows: [(&str, isize, i32); 4] = [
                ("平翘舌模糊（z / c / s 与 zh / ch / sh）\n例：zidao → 知道，sihou → 时候", ID_CHK_Z_ZH, 318),
                ("前后鼻音模糊（an / en / in 与 ang / eng / ing）\n例：zengde → 真的，cenxu → 程序", ID_CHK_AN_ANG, 360),
                ("鼻边音模糊（n 与 l）\n方言区可选；默认关闭，避免输入 ni 时混入「李」", ID_CHK_N_L, 402),
                ("唇齿音 / 舌根音模糊（f 与 h）\n方言区可选；默认关闭", ID_CHK_F_H, 444),
            ];
            let mut fuzzy_hwnds = [0isize; 4];
            for (i, (text, id, y)) in fuzzy_rows.iter().enumerate() {
                fuzzy_hwnds[i] = btn(text, IN_L, *y, IN_R - IN_L, 40, *id, PAGE_INPUT);
            }
            // 按键纠错：1 个开关
            let chk_typo = btn(
                "常见按键手误纠正\n自动纠正 ign → ing、agn → ang、uei → ui 等，例：beijign → 北京",
                IN_L,
                538,
                IN_R - IN_L,
                44,
                ID_CHK_TYPO,
                PAGE_INPUT,
            );
            // 成对符号：1 个开关
            let chk_paired_symbols = btn(
                "成对符号自动补全\n中文标点输入单边引号/括号时补出一对、光标居中；选中文本时输入符号包裹选区",
                IN_L,
                590,
                IN_R - IN_L,
                44,
                ID_CHK_PAIRED_SYMBOLS,
                PAGE_INPUT,
            );

            // ---- 第 2 页：候选与界面（5 个子页签） ----
            // 子页签条：控件本身永远显示，组内控件按当前页签显隐
            let mut cand = CandCtrls::default();
            {
                let gap = 6;
                let tab_w = (IN_R - IN_L - gap * (CAND_TAB_COUNT as i32 - 1)) / CAND_TAB_COUNT as i32;
                for i in 0..CAND_TAB_COUNT {
                    cand.tabs[i] = btn(
                        CAND_TAB_NAMES[i],
                        IN_L + i as i32 * (tab_w + gap),
                        80,
                        tab_w,
                        30,
                        ID_BTN_CANDTAB_BASE + i as isize,
                        PAGE_CAND,
                    );
                }
            }
            // 行内「标签 + − 数值 +」的通用构造
            let tag_tab = |h: isize, tab: u8| {
                if let Ok(mut g) = SETTINGS_PAGE_CTRLS.lock() {
                    if let Some(last) = g.last_mut() {
                        if last.hwnd == h {
                            last.tab = tab;
                        }
                    }
                }
                h
            };
            let stepper = |label: &str,
                           y: i32,
                           tab: u8,
                           as_title: bool,
                           dec_id: isize,
                           inc_id: isize,
                           val_id: isize,
                           out: &mut (isize, isize, isize)| {
                let l = mk(
                    "STATIC",
                    label,
                    SS_NOPREFIX,
                    IN_L,
                    y + if as_title { 5 } else { 6 },
                    IN_R - 172 - IN_L,
                    if as_title { 24 } else { 22 },
                    0,
                    PAGE_CAND,
                    if as_title { r.f_heading } else { r.f_body },
                );
                tag_tab(l, tab);
                let d = btn("−", IN_R - 164, y, 30, 32, dec_id, PAGE_CAND);
                tag_tab(d, tab);
                let v = mk(
                    "STATIC",
                    "",
                    SS_NOPREFIX | 0x0000_0001 /* SS_CENTER */,
                    IN_R - 130,
                    y + 6,
                    90,
                    22,
                    0,
                    PAGE_CAND,
                    r.f_body,
                );
                tag_tab(v, tab);
                let i = btn("+", IN_R - 36, y, 30, 32, inc_id, PAGE_CAND);
                tag_tab(i, tab);
                *out = (d, i, v);
                let _ = val_id;
            };

            // 页签 0：候选栏模式 + 排列方式
            let btn_mode_trad = btn(
                "传统模式",
                IN_L,
                162,
                (IN_R - IN_L - 8) / 2,
                36,
                ID_BTN_MODE_TRAD,
                PAGE_CAND,
            );
            tag_tab(btn_mode_trad, CAND_TAB_LAYOUT as u8);
            let btn_mode_sent = btn(
                "整句输入模式",
                IN_L + (IN_R - IN_L - 8) / 2 + 8,
                162,
                (IN_R - IN_L - 8) / 2,
                36,
                ID_BTN_MODE_SENT,
                PAGE_CAND,
            );
            tag_tab(btn_mode_sent, CAND_TAB_LAYOUT as u8);
            let mut layout_h = btn("横向", IN_L, 258, (IN_R - IN_L - 8) / 2, 36, ID_BTN_LAYOUT_H, PAGE_CAND);
            tag_tab(layout_h, CAND_TAB_LAYOUT as u8);
            let mut layout_v = btn(
                "纵向",
                IN_L + (IN_R - IN_L - 8) / 2 + 8,
                258,
                (IN_R - IN_L - 8) / 2,
                36,
                ID_BTN_LAYOUT_V,
                PAGE_CAND,
            );
            tag_tab(layout_v, CAND_TAB_LAYOUT as u8);
            let mut ps = (0isize, 0isize, 0isize);
            stepper(
                "每页候选词数量",
                328,
                CAND_TAB_LAYOUT as u8,
                true,
                ID_BTN_PAGE_SIZE_DEC,
                ID_BTN_PAGE_SIZE_INC,
                ID_STATIC_PAGE_SIZE,
                &mut ps,
            );

            // 页签 1：字体与大小
            let mut fonts = [0isize; 4];
            {
                let gap = 8;
                let fw = (IN_R - IN_L - gap * 3) / 4;
                for (i, (label, _)) in CAND_FONT_FAMILIES.iter().enumerate() {
                    let h = btn(
                        label,
                        IN_L + i as i32 * (fw + gap),
                        162,
                        fw,
                        36,
                        ID_BTN_FONT_BASE + i as isize,
                        PAGE_CAND,
                    );
                    fonts[i] = tag_tab(h, CAND_TAB_FONT as u8);
                }
            }
            let mut fs = (0isize, 0isize, 0isize);
            stepper(
                "候选词字号",
                240,
                CAND_TAB_FONT as u8,
                true,
                ID_BTN_FONT_SIZE_DEC,
                ID_BTN_FONT_SIZE_INC,
                ID_STATIC_FONT_SIZE,
                &mut fs,
            );

            // 页签 2：窗口样式
            let mut op = (0isize, 0isize, 0isize);
            stepper("窗口不透明度", 168, CAND_TAB_WINDOW as u8, false, ID_BTN_OPACITY_DEC, ID_BTN_OPACITY_INC, ID_STATIC_OPACITY, &mut op);
            let mut rd = (0isize, 0isize, 0isize);
            stepper("圆角半径", 222, CAND_TAB_WINDOW as u8, false, ID_BTN_RADIUS_DEC, ID_BTN_RADIUS_INC, ID_STATIC_RADIUS, &mut rd);
            let mut rh = (0isize, 0isize, 0isize);
            stepper("候选行高", 276, CAND_TAB_WINDOW as u8, false, ID_BTN_ROW_H_DEC, ID_BTN_ROW_H_INC, ID_STATIC_ROW_H, &mut rh);
            let mut rg = (0isize, 0isize, 0isize);
            stepper("候选行距", 330, CAND_TAB_WINDOW as u8, false, ID_BTN_ROW_GAP_DEC, ID_BTN_ROW_GAP_INC, ID_STATIC_ROW_GAP, &mut rg);

            // 页签 3：预编辑
            let mut pz = (0isize, 0isize, 0isize);
            stepper(
                "预编辑区字号",
                160,
                CAND_TAB_PREEDIT as u8,
                true,
                ID_BTN_PREEDIT_SIZE_DEC,
                ID_BTN_PREEDIT_SIZE_INC,
                ID_STATIC_PREEDIT_SIZE,
                &mut pz,
            );
            let mut chk_show_preedit = btn(
                "显示预编辑区\n关闭后只显示候选词，窗口更紧凑",
                IN_L,
                268,
                IN_R - IN_L,
                44,
                ID_CHK_SHOW_PREEDIT,
                PAGE_CAND,
            );
            tag_tab(chk_show_preedit, CAND_TAB_PREEDIT as u8);
            let mut preedit_raw = btn(
                "原始按键\n双拼下显示 xn hd",
                IN_L,
                320,
                (IN_R - IN_L - 8) / 2,
                44,
                ID_BTN_PREEDIT_RAW,
                PAGE_CAND,
            );
            tag_tab(preedit_raw, CAND_TAB_PREEDIT as u8);
            let mut preedit_pinyin = btn(
                "拼音编码\n双拼下显示 xian hai",
                IN_L + (IN_R - IN_L - 8) / 2 + 8,
                320,
                (IN_R - IN_L - 8) / 2,
                44,
                ID_BTN_PREEDIT_PINYIN,
                PAGE_CAND,
            );
            tag_tab(preedit_pinyin, CAND_TAB_PREEDIT as u8);

            // 页签 4：整句样式（预览底板 206..456，开关与按钮排在预览下方，互不遮挡）
            let chk_nova_show_share = btn(
                "显示概率\n关闭后词块和备选格都不显示百分比",
                IN_L,
                462,
                IN_R - IN_L,
                44,
                ID_CHK_NOVA_SHOW_SHARE,
                PAGE_CAND,
            );
            tag_tab(chk_nova_show_share, CAND_TAB_NOVA as u8);
            let open_nova = btn(
                "编辑整句面板样式…",
                IN_L,
                514,
                176,
                34,
                ID_BTN_OPEN_NOVA_EDITOR,
                PAGE_CAND,
            );
            tag_tab(open_nova, CAND_TAB_NOVA as u8);
            let reset_nova = btn(
                "恢复默认整句样式",
                IN_L + 188,
                514,
                152,
                34,
                ID_BTN_RESET_NOVA_THEME,
                PAGE_CAND,
            );
            tag_tab(reset_nova, CAND_TAB_NOVA as u8);

            // 页签 5：接入方式
            let mut btn_unreg_tsf = btn("切换到此模式", IN_R - 112, 150, 112, 32, ID_BTN_UNREG_TSF, PAGE_CAND);
            tag_tab(btn_unreg_tsf, CAND_TAB_ACCESS as u8);
            let mut btn_reg_tsf = btn("注册并启用", IN_R - 112, 268, 112, 32, ID_BTN_REG_TSF, PAGE_CAND);
            tag_tab(btn_reg_tsf, CAND_TAB_ACCESS as u8);

            cand.layout_h = layout_h;
            cand.layout_v = layout_v;
            cand.page_size_dec = ps.0;
            cand.page_size_inc = ps.1;
            cand.page_size_val = ps.2;
            cand.fonts = fonts;
            cand.font_size_dec = fs.0;
            cand.font_size_inc = fs.1;
            cand.font_size_val = fs.2;
            cand.opacity_dec = op.0;
            cand.opacity_inc = op.1;
            cand.opacity_val = op.2;
            cand.radius_dec = rd.0;
            cand.radius_inc = rd.1;
            cand.radius_val = rd.2;
            cand.row_h_dec = rh.0;
            cand.row_h_inc = rh.1;
            cand.row_h_val = rh.2;
            cand.row_gap_dec = rg.0;
            cand.row_gap_inc = rg.1;
            cand.row_gap_val = rg.2;
            cand.preedit_size_dec = pz.0;
            cand.preedit_size_inc = pz.1;
            cand.preedit_size_val = pz.2;
            cand.show_preedit = chk_show_preedit;
            cand.preedit_raw = preedit_raw;
            cand.preedit_pinyin = preedit_pinyin;
            cand.nova_show_share = chk_nova_show_share;
            let _ = (&mut layout_h, &mut layout_v, &mut chk_show_preedit, &mut preedit_raw, &mut preedit_pinyin, &mut btn_unreg_tsf, &mut btn_reg_tsf);

            // ---- 第 3 页：词库 ----
            let _btn_manage_user_words = btn("管理用户词…", IN_L, 310, 140, 32, ID_BTN_OPEN_USER_WORDS, PAGE_LIB);
            let _btn_clear_mem = btn("清空记忆", IN_R - 112, 310, 112, 32, ID_BTN_CLEAR_MEM, PAGE_LIB);
            let _btn_open_lex_dir = btn("打开词库目录", IN_R - 128, 408, 128, 32, ID_BTN_OPEN_LEX_DIR, PAGE_LIB);

            // ---- 第 4 页：智能选词 ----
            let mode_left = IN_L + 130;
            let mode_w = (IN_R - mode_left - 16) / 3;
            let btn_local_off = btn("关闭", mode_left, 90, mode_w, 36, ID_BTN_LOCAL_OFF, PAGE_AI);
            let btn_local_qwen = btn(
                "Qwen 重排",
                mode_left + mode_w + 8,
                90,
                mode_w,
                36,
                ID_BTN_LOCAL_QWEN,
                PAGE_AI,
            );
            let btn_local_gpt2 = btn(
                "星语模型",
                mode_left + (mode_w + 8) * 2,
                90,
                mode_w,
                36,
                ID_BTN_LOCAL_GPT2,
                PAGE_AI,
            );
            // 6 张模型卡片全部创建，按当前本地模型模式分组显示（见 `layout_model_tiles`）：
            // Qwen 组 2 张、星语组 4 张；这里先按 Qwen 组摆位，打开设置窗后会按配置刷新。
            let tile_05 = btn("Qwen 0.5B", IN_L, 218, 265, 46, ID_BTN_PRESET_QWEN05B, PAGE_AI);
            let tile_15 = btn("Qwen 1.5B", IN_L + 275, 218, 265, 46, ID_BTN_PRESET_QWEN15B, PAGE_AI);
            let tile_nova_v1 = btn("Nova 内置", IN_L, 218, 127, 46, ID_BTN_PRESET_NOVA_V1, PAGE_AI);
            let tile_nova_lite = btn("Nova Lite", IN_L + 137, 218, 127, 46, ID_BTN_PRESET_NOVA_GPT2, PAGE_AI);
            let tile_nova_large = btn("Nova Large", IN_L + 274, 218, 127, 46, ID_BTN_PRESET_NOVA_LARGE, PAGE_AI);
            let tile_nova_ultra = btn("Nova Ultra", IN_L + 411, 218, 127, 46, ID_BTN_PRESET_NOVA_ULTRA, PAGE_AI);
            MODEL_TILE_HWNDS[0].store(tile_05, Ordering::Relaxed);
            MODEL_TILE_HWNDS[1].store(tile_15, Ordering::Relaxed);
            MODEL_TILE_HWNDS[2].store(tile_nova_v1, Ordering::Relaxed);
            MODEL_TILE_HWNDS[3].store(tile_nova_lite, Ordering::Relaxed);
            MODEL_TILE_HWNDS[4].store(tile_nova_large, Ordering::Relaxed);
            MODEL_TILE_HWNDS[5].store(tile_nova_ultra, Ordering::Relaxed);
            layout_model_tiles(LocalModelMode::QwenRerank);
            btn(
                "本地导入…",
                IN_R - 112,
                155,
                112,
                28,
                ID_BTN_IMPORT_NOVA_GPT2,
                PAGE_AI,
            );
            let edt_api_base = edit(EDIT_ROWS[0].1, ID_EDT_API_BASE, PAGE_AI);
            let edt_model = edit(EDIT_ROWS[1].1, ID_EDT_MODEL, PAGE_AI);
            btn("探测本机服务", FIELD_L, ACT_Y, 128, 30, ID_BTN_PROBE_LOCAL, PAGE_AI);
            btn("测试本地连接", FIELD_L + 138, ACT_Y, 128, 30, ID_BTN_TEST_CONN, PAGE_AI);

            // ---- 第 5 页：数据与隐私 ----
            let _btn_open_data_dir = btn("打开数据目录", IN_R - 128, 128, 128, 32, ID_BTN_OPEN_DATA_DIR, PAGE_DATA);
            let _btn_reset_all = btn("重置全部设置", IN_R - 128, 404, 128, 32, ID_BTN_RESET_ALL, PAGE_DATA);

            // ---- 第 6 页：同步数据（WebDAV） ----
            let sync_edit = |y: i32, id: isize, extra: u32| -> isize {
                mk(
                    "EDIT",
                    "",
                    ES_AUTOHSCROLL | WS_TABSTOP | extra,
                    FIELD_L + 10,
                    y + 6,
                    IN_R - FIELD_L - 20,
                    20,
                    id,
                    PAGE_SYNC,
                    r.f_body,
                )
            };
            let edt_sync_url = sync_edit(SYNC_ROWS[0].1, ID_EDT_SYNC_URL, 0);
            let edt_sync_user = sync_edit(SYNC_ROWS[1].1, ID_EDT_SYNC_USER, 0);
            // 密码 / 加密口令输入框右侧留一个「显示」按钮，输入框相应缩短
            let show_btn_w: i32 = 44;
            let secret_edit = |y: i32, id: isize| -> isize {
                mk(
                    "EDIT",
                    "",
                    ES_AUTOHSCROLL | WS_TABSTOP | ES_PASSWORD,
                    FIELD_L + 10,
                    y + 6,
                    IN_R - FIELD_L - 20 - show_btn_w,
                    20,
                    id,
                    PAGE_SYNC,
                    r.f_body,
                )
            };
            let edt_sync_pass = secret_edit(SYNC_ROWS[2].1, ID_EDT_SYNC_PASS);
            let edt_sync_encryption_passphrase = secret_edit(
                SYNC_ROWS[3].1,
                ID_EDT_SYNC_ENCRYPTION_PASSPHRASE,
            );
            // 切换按钮盖在输入框右端内侧，与输入框同高
            let show_btn_x = IN_R - 10 - show_btn_w;
            btn("显示", show_btn_x, SYNC_ROWS[2].1 + 4, show_btn_w, 24,
                ID_BTN_SYNC_SHOW_PASS, PAGE_SYNC);
            btn("显示", show_btn_x, SYNC_ROWS[3].1 + 4, show_btn_w, 24,
                ID_BTN_SYNC_SHOW_ENC, PAGE_SYNC);
            let chk_sync_settings = btn(
                "同步设置\n双拼方案、模糊音、候选排列与外观等输入设置（不含 API Key）",
                IN_L,
                308,
                IN_R - IN_L,
                38,
                ID_CHK_SYNC_SETTINGS,
                PAGE_SYNC,
            );
            let chk_sync_phrases = btn(
                "同步常用语\n与 iOS 键盘共享常用语，最多 200 条",
                IN_L,
                348,
                IN_R - IN_L,
                38,
                ID_CHK_SYNC_PHRASES,
                PAGE_SYNC,
            );
            let chk_sync_clipboard = btn(
                "同步剪贴板\n与 iOS 键盘共享剪贴板记录，最多 60 条",
                IN_L,
                388,
                IN_R - IN_L,
                38,
                ID_CHK_SYNC_CLIPBOARD,
                PAGE_SYNC,
            );
            let chk_sync_user_words = btn(
                "同步用户词\n手动添加的个人词条，在 Windows 与 iOS 间保持一致",
                IN_L,
                428,
                IN_R - IN_L,
                38,
                ID_CHK_SYNC_USER_WORDS,
                PAGE_SYNC,
            );
            let chk_sync_auto = btn(
                "自动同步\n数据变化后自动同步，并每 5 分钟检查一次（后台静默执行）",
                IN_L,
                468,
                IN_R - IN_L,
                40,
                ID_CHK_SYNC_AUTO,
                PAGE_SYNC,
            );
            btn("测试连接", IN_R - 232, 528, 112, 32, ID_BTN_SYNC_TEST, PAGE_SYNC);
            btn("立即同步", IN_R - 112, 528, 112, 32, ID_BTN_SYNC_NOW, PAGE_SYNC);

            // ---- 底栏（所有页面共享） ----
            let lbl_status = mk(
                "STATIC",
                "修改设置后，点击「保存设置」立即生效。",
                // 双拼方案说明较长，允许折成两行显示，不再用省略号截断
                SS_NOPREFIX | 0x2000 /* SS_EDITCONTROL */,
                CARD_L,
                FOOTER_Y + 11,
                CARD_R - 200 - CARD_L - 14,
                40,
                ID_LBL_STATUS,
                PAGE_ALWAYS,
                r.f_small,
            );
            btn("关闭", CARD_R - 200, FOOTER_Y + 14, 96, 32, ID_BTN_CLOSE, PAGE_ALWAYS);
            btn("保存设置", CARD_R - 96, FOOTER_Y + 14, 96, 32, ID_BTN_SAVE, PAGE_ALWAYS);

            let ctrls = SettingsControls {
                btn_local_off,
                btn_local_qwen,
                btn_local_gpt2,
                edt_api_base,
                edt_model,
                chk_z_zh: fuzzy_hwnds[0],
                chk_an_ang: fuzzy_hwnds[1],
                chk_n_l: fuzzy_hwnds[2],
                chk_f_h: fuzzy_hwnds[3],
                chk_paired_symbols,
                chk_typo,
                btn_scheme_full,
                btn_scheme_sp,
                btn_schemes,
                cand,
                btn_mode_trad,
                btn_mode_sent,
                lbl_status,
                btn_reg_tsf,
                btn_unreg_tsf,
                edt_sync_url,
                edt_sync_user,
                edt_sync_pass,
                edt_sync_encryption_passphrase,
                chk_sync_settings,
                chk_sync_phrases,
                chk_sync_clipboard,
                chk_sync_user_words,
                chk_sync_auto,
            };

            let mut init_cfg = ImePersistentConfig::default();
            if let Ok(mut guard) = GLOBAL_STATE.lock() {
                if let Some(st) = guard.as_mut() {
                    st.settings_ctrls = ctrls;
                    init_cfg = st.persistent_cfg.clone();
                }
            }
            TSF_REGISTERED.store(is_tsf_com_registered(), Ordering::Relaxed);
            populate_settings_controls(&ctrls, &init_cfg);
            set_settings_page(hwnd, 0);
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint_settings(hwnd);
            0
        }
        WM_DRAWITEM => {
            if l_param != 0 {
                settings_draw_item(&*(l_param as *const DRAWITEMSTRUCT));
            }
            1
        }
        WM_CTLCOLORSTATIC => {
            SetBkColor(w_param as isize, C_CARD());
            SetTextColor(w_param as isize, C_TEXT2());
            sres().br_white
        }
        WM_CTLCOLOREDIT => {
            SetBkColor(w_param as isize, C_CARD());
            SetTextColor(w_param as isize, C_TEXT());
            sres().br_white
        }
        WM_SETCURSOR => {
            let child = w_param as isize;
            let over_button = SETTINGS_HAND_CTRLS
                .lock()
                .map(|g| g.contains(&child))
                .unwrap_or(false);
            let mut over_nav = false;
            if child == hwnd {
                // ScreenToClient 的结果取决于线程的 DPI 上下文。设置窗是 PER_MONITOR_AWARE_V2，
                // 而线程默认是未感知的，这里要临时切过去才能拿到物理客户区坐标
                let prev = set_thread_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                ScreenToClient(hwnd, &mut pt);
                if prev != 0 {
                    set_thread_dpi_context(prev);
                }
                over_nav = nav_hit(to_logical(pt.x), to_logical(pt.y)).is_some();
            }
            if over_button || over_nav {
                SetCursor(LoadCursorW(0, IDC_HAND as *const u16));
                1
            } else {
                DefWindowProcW(hwnd, msg, w_param, l_param)
            }
        }
        WM_MOUSEMOVE => {
            // 设置窗是按物理像素渲染的，鼠标消息给的是物理坐标；命中测试用逻辑坐标
            let x = to_logical((l_param & 0xFFFF) as i16 as i32);
            let y = to_logical(((l_param >> 16) & 0xFFFF) as i16 as i32);
            let hover = nav_hit(x, y).map(|i| i as i32).unwrap_or(-1);
            if NAV_HOVER.swap(hover, Ordering::Relaxed) != hover {
                let rc = RECT {
                    left: 0,
                    top: 0,
                    right: sc_settings(SIDEBAR_W),
                    bottom: sc_settings(SET_CH),
                };
                InvalidateRect(hwnd, &rc, 0);
            }
            let mut tme = TRACKMOUSEEVENT {
                cb_size: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dw_flags: TME_LEAVE,
                hwnd_track: hwnd,
                dw_hover_time: 0,
            };
            TrackMouseEvent(&mut tme);
            0
        }
        WM_MOUSELEAVE => {
            if NAV_HOVER.swap(-1, Ordering::Relaxed) != -1 {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_LBUTTONDOWN => {
            LAST_OWN_UI_CLICK_MS.store(mono_ms(), Ordering::Relaxed);
            let x = to_logical((l_param & 0xFFFF) as i16 as i32);
            let y = to_logical(((l_param >> 16) & 0xFFFF) as i16 as i32);
            if let Some(idx) = nav_hit(x, y) {
                if idx != SETTINGS_PAGE.load(Ordering::Relaxed) {
                    set_settings_page(hwnd, idx);
                    if idx == PAGE_SYNC as usize && !SYNC_OP_IN_PROGRESS.load(Ordering::SeqCst) {
                        let ctrls = settings_ctrls_snapshot();
                        set_ctrl_text(ctrls.lbl_status, &sync_status_line());
                    }
                }
            }
            0
        }
        WM_APP_SETTINGS_REFRESH => {
            set_settings_page(hwnd, SETTINGS_PAGE.load(Ordering::Relaxed));
            0
        }
        WM_COMMAND => {
            let id = (w_param & 0xFFFF) as isize;
            let notify_code = (w_param >> 16) & 0xFFFF;
            let ctrls = settings_ctrls_snapshot();

            // 输入框获得 / 失去焦点：刷新高亮描边
            if matches!(
                id,
                ID_EDT_API_BASE
                    | ID_EDT_MODEL
                    | ID_EDT_SYNC_URL
                    | ID_EDT_SYNC_USER
                    | ID_EDT_SYNC_PASS
                    | ID_EDT_SYNC_ENCRYPTION_PASSPHRASE
            ) {
                if notify_code == EN_SETFOCUS {
                    FOCUSED_EDIT.store(id, Ordering::Relaxed);
                    settings_redraw_all(hwnd);
                } else if notify_code == EN_KILLFOCUS {
                    let _ = FOCUSED_EDIT.compare_exchange(id, 0, Ordering::Relaxed, Ordering::Relaxed);
                    settings_redraw_all(hwnd);
                }
                return 0;
            }

            // WebDAV 密码 / 加密口令「显示 / 隐藏」：切换 EDIT 的密码掩码字符并改按钮文字
            if id == ID_BTN_SYNC_SHOW_PASS || id == ID_BTN_SYNC_SHOW_ENC {
                if notify_code == BN_CLICKED || notify_code == BN_DOUBLECLICKED {
                    const EM_SETPASSWORDCHAR: u32 = 0x00CC;
                    let (edit_id, flag) = if id == ID_BTN_SYNC_SHOW_PASS {
                        (ID_EDT_SYNC_PASS, &SYNC_PASS_VISIBLE)
                    } else {
                        (ID_EDT_SYNC_ENCRYPTION_PASSPHRASE, &SYNC_ENC_VISIBLE)
                    };
                    let now_visible = !flag.load(Ordering::Relaxed);
                    flag.store(now_visible, Ordering::Relaxed);
                    let he = settings_dlg_item(hwnd, edit_id as i32);
                    if he != 0 {
                        // 明文时掩码字符设为 0，隐藏时设为 '*'
                        SendMessageW(he, EM_SETPASSWORDCHAR, if now_visible { 0 } else { '*' as usize }, 0);
                        InvalidateRect(he, null(), 1);
                    }
                    let label = if now_visible { "隐藏" } else { "显示" };
                    let t = to_wide(label);
                    SetWindowTextW(l_param, t.as_ptr());
                    InvalidateRect(l_param, null(), 1);
                }
                return 0;
            }

            // 开关：单击 / 快速连击都切换一次
            if is_toggle_id(id) {
                if notify_code == BN_CLICKED || notify_code == BN_DOUBLECLICKED {
                    let h = l_param;
                    set_toggle(h, !get_toggle(h));
                    if id == ID_CHK_SHOW_PREEDIT {
                        set_ctrl_text(
                            ctrls.lbl_status,
                            if get_toggle(h) {
                                "预编辑区已开启，点击「保存设置」后生效。"
                            } else {
                                "预编辑区已关闭，候选窗只显示候选词，点击「保存设置」后生效。"
                            },
                        );
                    }
                    if id == ID_CHK_NOVA_SHOW_SHARE {
                        let mut theme = cand_theme();
                        theme.show_share = get_toggle(h);
                        apply_cand_theme(theme);
                        sync_ui_windows();
                        set_ctrl_text(
                            ctrls.lbl_status,
                            if get_toggle(h) {
                                "整句面板概率显示已开启。"
                            } else {
                                "整句面板概率显示已关闭，面板更紧凑。"
                            },
                        );
                        settings_redraw_all(hwnd);
                    }
                }
                return 0;
            }

            if notify_code != BN_CLICKED {
                return 0;
            }

            match id {
                ID_BTN_SCHEME_FULL => {
                    apply_scheme_ui(&ctrls, ShuangpinScheme::None);
                    set_ctrl_text(
                        ctrls.lbl_status,
                        "输入方案已切换为全拼，点击「保存设置」后生效。",
                    );
                    settings_redraw_all(hwnd);
                }
                ID_BTN_SCHEME_SP => {
                    // 切回双拼时沿用上次选的方案（`ALL` 里的下标），没选过就用第一个
                    let idx = LAST_SHUANGPIN.load(Ordering::Relaxed);
                    let next = ShuangpinScheme::ALL
                        .get(idx)
                        .copied()
                        .unwrap_or(ShuangpinScheme::ALL[0]);
                    apply_scheme_ui(&ctrls, next);
                    set_ctrl_text(
                        ctrls.lbl_status,
                        &format!("输入方案已选择{}，点击「保存设置」后生效。", next.label()),
                    );
                    settings_redraw_all(hwnd);
                }
                id if (ID_BTN_SCHEME_BASE..ID_BTN_SCHEME_BASE + SCHEME_BTN_COUNT as isize).contains(&id) => {
                    let idx = (id - ID_BTN_SCHEME_BASE) as usize;
                    let Some(next) = ShuangpinScheme::ALL.get(idx).copied() else {
                        return 0;
                    };
                    LAST_SHUANGPIN.store(idx, Ordering::Relaxed);
                    apply_scheme_ui(&ctrls, next);
                    set_ctrl_text(
                        ctrls.lbl_status,
                        &format!("{} · {}，点击「保存设置」后生效。", next.label(), next.note()),
                    );
                    settings_redraw_all(hwnd);
                }
                // ---- 候选与界面：子页签切换 ----
                id if (ID_BTN_CANDTAB_BASE..ID_BTN_CANDTAB_BASE + CAND_TAB_COUNT as isize)
                    .contains(&id) =>
                {
                    let idx = (id - ID_BTN_CANDTAB_BASE) as usize;
                    CAND_TAB.store(idx, Ordering::Relaxed);
                    for (i, &h) in ctrls.cand.tabs.iter().enumerate() {
                        set_toggle(h, i == idx);
                    }
                    set_settings_page(hwnd, PAGE_CAND as usize);
                }
                // ---- 候选与界面：候选栏模式 ----
                ID_BTN_MODE_TRAD | ID_BTN_MODE_SENT => {
                    let sentence = id == ID_BTN_MODE_SENT;
                    set_toggle(ctrls.btn_mode_trad, !sentence);
                    set_toggle(ctrls.btn_mode_sent, sentence);
                    InvalidateRect(ctrls.btn_mode_trad, null(), 0);
                    InvalidateRect(ctrls.btn_mode_sent, null(), 0);
                    set_ctrl_text(
                        ctrls.lbl_status,
                        &format!(
                            "候选栏模式已改为{}，点击「保存设置」后生效。",
                            if sentence { "整句输入模式" } else { "传统模式" }
                        ),
                    );
                }
                // ---- 候选与界面：排列方式 ----
                ID_BTN_LAYOUT_H | ID_BTN_LAYOUT_V => {
                    let horizontal = id == ID_BTN_LAYOUT_H;
                    set_toggle(ctrls.cand.layout_h, horizontal);
                    set_toggle(ctrls.cand.layout_v, !horizontal);
                    InvalidateRect(ctrls.cand.layout_h, null(), 0);
                    InvalidateRect(ctrls.cand.layout_v, null(), 0);
                    set_ctrl_text(
                        ctrls.lbl_status,
                        &format!(
                            "候选词排列方式已改为{}，点击「保存设置」后生效。",
                            if horizontal { "横向" } else { "纵向" }
                        ),
                    );
                }
                // ---- 候选与界面：字体 ----
                id if (ID_BTN_FONT_BASE..ID_BTN_FONT_BASE + CAND_FONT_FAMILIES.len() as isize)
                    .contains(&id) =>
                {
                    let idx = (id - ID_BTN_FONT_BASE) as usize;
                    let Some((label, family)) = CAND_FONT_FAMILIES.get(idx).copied() else {
                        return 0;
                    };
                    let mut app = pending_app();
                    app.font_family = family.to_string();
                    app.clamp();
                    store_pending_app(&app);
                    sync_cand_controls(&ctrls.cand, &app);
                    set_ctrl_text(
                        ctrls.lbl_status,
                        &format!("候选词字体已选择「{label}」，点击「保存设置」后生效。"),
                    );
                }
                // ---- 候选与界面：预编辑显示内容 ----
                ID_BTN_PREEDIT_RAW | ID_BTN_PREEDIT_PINYIN => {
                    let raw = id == ID_BTN_PREEDIT_RAW;
                    let mut app = pending_app();
                    app.preedit_mode = if raw {
                        PreeditMode::RawKeys
                    } else {
                        PreeditMode::Pinyin
                    };
                    store_pending_app(&app);
                    sync_cand_controls(&ctrls.cand, &app);
                    set_ctrl_text(
                        ctrls.lbl_status,
                        &format!(
                            "预编辑区将显示{}，点击「保存设置」后生效。",
                            if raw { "原始输入按键" } else { "候选词的拼音编码" }
                        ),
                    );
                }
                // ---- 候选与界面：各步进器 ----
                ID_BTN_PAGE_SIZE_DEC => bump_pending_app(&ctrls.cand, |a| {
                    a.page_size = a.page_size.saturating_sub(1).max(1)
                }),
                ID_BTN_PAGE_SIZE_INC => {
                    bump_pending_app(&ctrls.cand, |a| a.page_size = a.page_size.saturating_add(1))
                }
                ID_BTN_FONT_SIZE_DEC => {
                    bump_pending_app(&ctrls.cand, |a| a.font_size = a.font_size.saturating_sub(1))
                }
                ID_BTN_FONT_SIZE_INC => {
                    bump_pending_app(&ctrls.cand, |a| a.font_size = a.font_size.saturating_add(1))
                }
                ID_BTN_OPACITY_DEC => {
                    bump_pending_app(&ctrls.cand, |a| a.opacity = a.opacity.saturating_sub(5))
                }
                ID_BTN_OPACITY_INC => {
                    bump_pending_app(&ctrls.cand, |a| a.opacity = a.opacity.saturating_add(5))
                }
                ID_BTN_RADIUS_DEC => {
                    bump_pending_app(&ctrls.cand, |a| a.corner_radius = a.corner_radius.saturating_sub(2))
                }
                ID_BTN_RADIUS_INC => {
                    bump_pending_app(&ctrls.cand, |a| a.corner_radius = a.corner_radius.saturating_add(2))
                }
                ID_BTN_ROW_H_DEC => {
                    bump_pending_app(&ctrls.cand, |a| a.row_height = a.row_height.saturating_sub(2))
                }
                ID_BTN_ROW_H_INC => {
                    bump_pending_app(&ctrls.cand, |a| a.row_height = a.row_height.saturating_add(2))
                }
                ID_BTN_ROW_GAP_DEC => {
                    bump_pending_app(&ctrls.cand, |a| a.row_spacing = a.row_spacing.saturating_sub(2))
                }
                ID_BTN_ROW_GAP_INC => {
                    bump_pending_app(&ctrls.cand, |a| a.row_spacing = a.row_spacing.saturating_add(2))
                }
                ID_BTN_PREEDIT_SIZE_DEC => bump_pending_app(&ctrls.cand, |a| {
                    a.preedit_font_size = a.preedit_font_size.saturating_sub(1)
                }),
                ID_BTN_PREEDIT_SIZE_INC => bump_pending_app(&ctrls.cand, |a| {
                    a.preedit_font_size = a.preedit_font_size.saturating_add(1)
                }),
                // ---- 候选与界面：整句面板样式 ----
                ID_BTN_OPEN_USER_WORDS => {
                    open_user_words_window(hwnd);
                }
                ID_BTN_OPEN_NOVA_EDITOR => {
                    open_nova_theme_editor(hwnd);
                }
                ID_BTN_RESET_NOVA_THEME => {
                    let ok = reset_cand_theme_file();
                    sync_ui_windows();
                    settings_redraw_all(hwnd);
                    set_ctrl_text(
                        ctrls.lbl_status,
                        if ok {
                            "整句面板样式已恢复为默认（已删除 ime_theme.json）。"
                        } else {
                            "恢复默认失败：无法删除 ime_theme.json，请检查文件权限。"
                        },
                    );
                }
                ID_BTN_LOCAL_OFF => {
                    apply_local_mode_ui(&ctrls, LocalModelMode::Off);
                    settings_redraw_all(hwnd);
                }
                ID_BTN_LOCAL_QWEN => {
                    apply_local_mode_ui(&ctrls, LocalModelMode::QwenRerank);
                    let model = GLOBAL_STATE
                        .lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|st| st.persistent_cfg.ai_config.model.clone()))
                        .unwrap_or_default();
                    if !model.trim().is_empty() {
                        set_ctrl_text(ctrls.edt_model, &model);
                    }
                    settings_redraw_all(hwnd);
                }
                ID_BTN_LOCAL_GPT2 => {
                    apply_local_mode_ui(&ctrls, LocalModelMode::NovaGpt2);
                    let tier = GLOBAL_STATE
                        .lock()
                        .ok()
                        .and_then(|g| {
                            g.as_ref()
                                .and_then(|st| ManagedLocalLlm::nova_tier_for_config(&st.persistent_cfg.nova_config))
                        })
                        .unwrap_or(NovaModelTier::Gpt2V1);
                    set_ctrl_text(ctrls.edt_api_base, MANAGED_LLM_BASE_URL);
                    set_ctrl_text(ctrls.edt_model, tier.model_id());
                    settings_redraw_all(hwnd);
                }
                ID_BTN_PRESET_NOVA_V1
                | ID_BTN_PRESET_NOVA_GPT2
                | ID_BTN_PRESET_NOVA_LARGE
                | ID_BTN_PRESET_NOVA_ULTRA => {
                    let tier = nova_tile_tier(id).unwrap_or(NovaModelTier::Gpt2V1);
                    apply_local_mode_ui(&ctrls, LocalModelMode::NovaGpt2);
                    set_ctrl_text(ctrls.edt_api_base, MANAGED_LLM_BASE_URL);
                    set_ctrl_text(ctrls.edt_model, tier.model_id());
                    if ACTIVE_LOCAL_MODE.load(Ordering::Relaxed) == local_mode_slot(LocalModelMode::NovaGpt2)
                        && ACTIVE_NOVA_TIER.load(Ordering::Relaxed) == nova_tier_slot(tier)
                        && ManagedLocalLlm::is_server_running()
                    {
                        set_ctrl_text(
                            ctrls.lbl_status,
                            &format!("{} 已启用，无需重复下载。", tier.display_name()),
                        );
                        return 0;
                    }
                    start_nova_tier_download(tier, ctrls.lbl_status);
                }
                ID_BTN_IMPORT_NOVA_GPT2 => {
                    let Some(path) = pick_nova_model_file(hwnd) else {
                        return 0;
                    };
                    if DOWNLOAD_IN_PROGRESS.swap(true, Ordering::SeqCst) {
                        set_ctrl_text(ctrls.lbl_status, "内置模型正在后台下载或启动，请稍候…");
                        return 0;
                    }
                    let tier = ManagedLocalLlm::detect_nova_tier_from_name(&path)
                        .unwrap_or(NovaModelTier::Gpt2V1);
                    DOWNLOADING_NOVA_TIER.store(nova_tier_slot(tier), Ordering::Relaxed);
                    invalidate_model_tiles();
                    apply_local_mode_ui(&ctrls, LocalModelMode::NovaGpt2);
                    let lbl = ctrls.lbl_status;
                    set_ctrl_text(lbl, &format!("正在导入本地星语模型（{}）…", tier.display_name()));
                    std::thread::spawn(move || {
                        let mut nova_cfg = GLOBAL_STATE
                            .lock()
                            .ok()
                            .and_then(|g| g.as_ref().map(|st| st.persistent_cfg.nova_config.clone()))
                            .unwrap_or_default();
                        let res = (|| -> Result<(), String> {
                            ManagedLocalLlm::import_nova_model_local(&path, tier)?;
                            ManagedLocalLlm::apply_nova_tier_config(&mut nova_cfg, tier)?;
                            // GPT 档位走进程内 tree_lm / shim 直读 GGUF，由 sync_nova_generator
                            // 加载，不需要 llama-server.exe；只有 Qwen 档位才需要 HTTP 服务。
                            if tier.is_gpt2() {
                                return Ok(());
                            }
                            unsafe {
                                set_ctrl_text(lbl, "正在启动星语整句模型…");
                            }
                            ManagedLocalLlm::start_server_for_nova(&nova_cfg)
                        })();
                        DOWNLOADING_NOVA_TIER.store(0, Ordering::Relaxed);
                        DOWNLOAD_IN_PROGRESS.store(false, Ordering::SeqCst);
                        unsafe {
                            match res {
                                Ok(()) => {
                                    let mut generator_ok = true;
                                    if let Ok(mut guard) = GLOBAL_STATE.lock() {
                                        if let Some(st) = guard.as_mut() {
                                            st.persistent_cfg.local_model_mode = LocalModelMode::NovaGpt2;
                                            st.persistent_cfg.nova_config = nova_cfg;
                                            st.persistent_cfg.normalize_model_mode();
                                            st.session.apply_persistent_config(&st.persistent_cfg);
                                            if let Err(e) = sync_nova_generator(st) {
                                                generator_ok = false;
                                                set_ctrl_text(
                                                    lbl,
                                                    &format!("模型已导入，但生成器加载失败：{e}"),
                                                );
                                            }
                                            let _ = st.persistent_cfg.save();
                                        }
                                    }
                                    refresh_builtin_tier_state(&ImePersistentConfig::load_or_default());
                                    sync_ui_windows();
                                    if generator_ok {
                                        set_ctrl_text(
                                            lbl,
                                            &format!("已从本地导入并启用 {}。", tier.display_name()),
                                        );
                                    }
                                }
                                Err(e) => set_ctrl_text(lbl, &format!("本地导入失败：{e}")),
                            }
                        }
                    });
                }
                ID_BTN_PRESET_QWEN15B | ID_BTN_PRESET_QWEN05B => {
                    let tier = if id == ID_BTN_PRESET_QWEN15B {
                        BuiltinModelTier::Qwen15B
                    } else {
                        BuiltinModelTier::Qwen05B
                    };
                    if ACTIVE_BUILTIN_TIER.load(Ordering::Relaxed) == tier_slot(tier)
                        && ACTIVE_BUILTIN_ENABLED.load(Ordering::Relaxed)
                        && ManagedLocalLlm::is_server_running()
                    {
                        set_ctrl_text(
                            ctrls.lbl_status,
                            &format!("当前正在使用 {}，无需重复启用。", tier.short_name()),
                        );
                        return 0;
                    }
                    if DOWNLOAD_IN_PROGRESS.swap(true, Ordering::SeqCst) {
                        set_ctrl_text(ctrls.lbl_status, "内置模型正在后台下载或启动，请稍候…");
                        return 0;
                    }
                    DOWNLOADING_TIER.store(tier_slot(tier), Ordering::Relaxed);
                    invalidate_model_tiles();
                    set_ctrl_text(ctrls.edt_api_base, MANAGED_LLM_BASE_URL);
                    set_ctrl_text(ctrls.edt_model, tier.model_id());
                    apply_local_mode_ui(&ctrls, LocalModelMode::QwenRerank);

                    let lbl = ctrls.lbl_status;
                    std::thread::spawn(move || {
                        let res = ManagedLocalLlm::download_and_start(tier, |m| unsafe {
                            set_ctrl_text(lbl, m);
                        });
                        DOWNLOAD_IN_PROGRESS.store(false, Ordering::SeqCst);
                        DOWNLOADING_TIER.store(0, Ordering::Relaxed);
                        unsafe {
                            match res {
                                Ok(()) => {
                                    if let Ok(mut guard) = GLOBAL_STATE.lock() {
                                        if let Some(st) = guard.as_mut() {
                                            st.persistent_cfg.local_model_mode = LocalModelMode::QwenRerank;
                                            st.persistent_cfg.ai_config.provider = AiProvider::LocalQwen;
                                            st.persistent_cfg.ai_config.api_base = MANAGED_LLM_BASE_URL.to_string();
                                            st.persistent_cfg.ai_config.model = tier.model_id().to_string();
                                            st.persistent_cfg.normalize_model_mode();
                                            st.session.apply_persistent_config(&st.persistent_cfg);
                                            let _ = st.persistent_cfg.save();
                                        }
                                    }
                                    ACTIVE_BUILTIN_TIER.store(tier_slot(tier), Ordering::Relaxed);
                                    ACTIVE_BUILTIN_ENABLED.store(true, Ordering::Relaxed);
                                    invalidate_model_tiles();
                                    sync_ui_windows();
                                }
                                Err(e) => {
                                    invalidate_model_tiles();
                                    set_ctrl_text(lbl, &format!("内置模型下载或启动失败：{e}"));
                                }
                            }
                        }
                    });
                }
                ID_BTN_PROBE_LOCAL => {
                    set_ctrl_text(ctrls.lbl_status, "正在探测本机内置 / Ollama / llama.cpp / LM Studio 服务…");
                    std::thread::spawn(move || unsafe {
                        let endpoints = OpenAiCompatibleClient::probe_local_endpoints();
                        let mut summary = Vec::new();
                        let mut found_url = None;
                        for ep in endpoints {
                            if ep.online {
                                summary.push(format!("{} 在线", ep.name));
                                if found_url.is_none() {
                                    found_url = Some(ep.base_url);
                                }
                            } else {
                                summary.push(format!("{} 未启动", ep.name));
                            }
                        }
                        if let Some(url) = found_url {
                            set_ctrl_text(ctrls.edt_api_base, &url);
                            apply_local_mode_ui(&ctrls, LocalModelMode::QwenRerank);
                        }
                        set_ctrl_text(ctrls.lbl_status, &summary.join("  ·  "));
                    });
                }
                ID_BTN_TEST_CONN => {
                    let mut temp_cfg = GLOBAL_STATE
                        .lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|st| st.persistent_cfg.clone()))
                        .unwrap_or_default();
                    read_settings_controls_into_cfg(&ctrls, &mut temp_cfg);
                    if !ime_ai::is_loopback_http_url(&temp_cfg.ai_config.api_base) {
                        set_ctrl_text(
                            ctrls.lbl_status,
                            "地址无效：本地模式仅允许连接本机回环地址（如 http://127.0.0.1:18434/v1 或 http://127.0.0.1:11434/v1）。",
                        );
                        return 0;
                    }
                    if TEST_IN_PROGRESS.swap(true, Ordering::SeqCst) {
                        return 0;
                    }
                    set_ctrl_text(ctrls.lbl_status, "正在测试本机大模型连接与推理延迟…");
                    let ai_cfg = temp_cfg.ai_config;
                    std::thread::spawn(move || unsafe {
                        let client = OpenAiCompatibleClient::new(ai_cfg);
                        let text = match client.test_connection() {
                            Ok((reply, elapsed)) => format!(
                                "本地连接成功，耗时 {:.0} ms。测试语境「微积分傅里叶 + jishu」→ 模型返回「{}」",
                                elapsed.as_secs_f64() * 1000.0,
                                reply
                            ),
                            Err(e) => format!("本地连接失败：{e}"),
                        };
                        TEST_IN_PROGRESS.store(false, Ordering::SeqCst);
                        set_ctrl_text(ctrls.lbl_status, &text);
                    });
                }
                ID_BTN_REG_TSF => run_tsf_registration(hwnd, ctrls, true),
                ID_BTN_UNREG_TSF => run_tsf_registration(hwnd, ctrls, false),
                ID_BTN_SYNC_TEST => {
                    if SYNC_OP_IN_PROGRESS.swap(true, Ordering::SeqCst) {
                        set_ctrl_text(ctrls.lbl_status, "正在处理上一次同步请求，请稍候…");
                        return 0;
                    }
                    let base = ime_tsf_win::sync::SyncConfig::load();
                    let cfg = collect_sync_config(&ctrls, &base);
                    if let Err(e) = cfg.save() {
                        SYNC_OP_IN_PROGRESS.store(false, Ordering::SeqCst);
                        set_ctrl_text(ctrls.lbl_status, &format!("保存同步配置失败：{e}"));
                        return 0;
                    }
                    if !cfg.is_valid() {
                        SYNC_OP_IN_PROGRESS.store(false, Ordering::SeqCst);
                        set_ctrl_text(
                            ctrls.lbl_status,
                            "请填写 https WebDAV 网址、账号和同步加密口令。",
                        );
                        return 0;
                    }
                    set_ctrl_text(ctrls.lbl_status, "正在测试 WebDAV 连接…");
                    std::thread::spawn(move || unsafe {
                        let res = ime_tsf_win::sync::test_connection(&cfg);
                        SYNC_OP_IN_PROGRESS.store(false, Ordering::SeqCst);
                        match res {
                            Ok(()) => set_ctrl_text(
                                ctrls.lbl_status,
                                "连接成功，账号可用且同步加密口令已验证，可以点击「立即同步」。",
                            ),
                            Err(e) => set_ctrl_text(ctrls.lbl_status, &format!("连接失败：{e}")),
                        }
                    });
                }
                ID_BTN_SYNC_NOW => {
                    if SYNC_OP_IN_PROGRESS.swap(true, Ordering::SeqCst) {
                        set_ctrl_text(ctrls.lbl_status, "正在处理上一次同步请求，请稍候…");
                        return 0;
                    }
                    let base = ime_tsf_win::sync::SyncConfig::load();
                    let cfg = collect_sync_config(&ctrls, &base);
                    if let Err(e) = cfg.save() {
                        SYNC_OP_IN_PROGRESS.store(false, Ordering::SeqCst);
                        set_ctrl_text(ctrls.lbl_status, &format!("保存同步配置失败：{e}"));
                        return 0;
                    }
                    if !cfg.is_valid() {
                        SYNC_OP_IN_PROGRESS.store(false, Ordering::SeqCst);
                        set_ctrl_text(
                            ctrls.lbl_status,
                            "请填写 https WebDAV 网址、账号和同步加密口令。",
                        );
                        return 0;
                    }
                    if !cfg.has_any_category() {
                        SYNC_OP_IN_PROGRESS.store(false, Ordering::SeqCst);
                        set_ctrl_text(ctrls.lbl_status, "请至少勾选一项要同步的数据。");
                        return 0;
                    }
                    let (persistent, words) = match GLOBAL_STATE.lock() {
                        Ok(g) => match g.as_ref() {
                            Some(st) => (
                                st.persistent_cfg.clone(),
                                st.session
                                    .core
                                    .list_user_words()
                                    .into_iter()
                                    .map(|(c, t, _)| (c, t))
                                    .collect::<Vec<_>>(),
                            ),
                            None => (ImePersistentConfig::default(), Vec::new()),
                        },
                        Err(_) => (ImePersistentConfig::default(), Vec::new()),
                    };
                    set_ctrl_text(ctrls.lbl_status, "正在同步数据，请稍候…");
                    let hwnd_settings = hwnd;
                    std::thread::spawn(move || unsafe {
                        let res = ime_tsf_win::sync::sync(&cfg, &persistent, &words);
                        SYNC_OP_IN_PROGRESS.store(false, Ordering::SeqCst);
                        match res {
                            Ok(outcome) => {
                                AUTO_SYNC_DIRTY_AT_MS.store(0, Ordering::Relaxed);
                                AUTO_SYNC_FAIL_COUNT.store(0, Ordering::Relaxed);
                                AUTO_SYNC_LAST_FAIL_MS.store(0, Ordering::Relaxed);
                                let updated = apply_sync_outcome_global(&outcome);
                                let mut final_cfg = ime_tsf_win::sync::SyncConfig::load();
                                final_cfg.last_sync_at = now_wall_ms();
                                final_cfg.last_result = outcome.summary.clone();
                                let _ = final_cfg.save();
                                if let Some((ctrls_after, cfg_after)) = updated {
                                    populate_settings_controls(&ctrls_after, &cfg_after);
                                }
                                set_ctrl_text(ctrls.lbl_status, &outcome.summary);
                                PostMessageW(hwnd_settings, WM_APP_SETTINGS_REFRESH, 0, 0);
                                sync_ui_windows();
                                let panel = PANEL_HWND.load(Ordering::Relaxed);
                                if panel != 0 {
                                    PostMessageW(panel, WM_APP_PANEL_REFRESH, 0, 0);
                                }
                            }
                            Err(e) => {
                                AUTO_SYNC_FAIL_COUNT.fetch_add(1, Ordering::Relaxed);
                                AUTO_SYNC_LAST_FAIL_MS.store(mono_ms().max(1), Ordering::Relaxed);
                                let mut final_cfg = ime_tsf_win::sync::SyncConfig::load();
                                final_cfg.last_result = format!("同步失败：{e}");
                                let _ = final_cfg.save();
                                set_ctrl_text(ctrls.lbl_status, &format!("同步失败：{e}"));
                            }
                        }
                    });
                }
                ID_BTN_CLEAR_MEM => {
                    let text = to_wide(
                        "确定清空全部个人输入记忆？\n\n常选词频、自造词与词语搭配习惯会被删除，且不可恢复；系统词库不受影响。",
                    );
                    let cap = to_wide("清空个人输入记忆");
                    const MB_YESNO: u32 = 0x0000_0004;
                    const MB_ICONWARNING: u32 = 0x0000_0030;
                    const IDYES: i32 = 6;
                    if MessageBoxW(hwnd, text.as_ptr(), cap.as_ptr(), MB_YESNO | MB_ICONWARNING)
                        != IDYES
                    {
                        return 0;
                    }
                    if let Ok(mut guard) = GLOBAL_STATE.lock() {
                        if let Some(st) = guard.as_mut() {
                            // 清空后立即按空词库落盘，重启不会再读回旧记忆
                            st.session.clear_user_memory();
                        }
                    }
                    sync_ui_windows();
                    set_ctrl_text(ctrls.lbl_status, "已清空个人输入记忆（词频与搭配习惯）。");
                }
                ID_BTN_OPEN_LEX_DIR => {
                    let dir = lexicon_dir();
                    if dir.exists() {
                        open_folder(&dir);
                        set_ctrl_text(ctrls.lbl_status, &format!("已打开词库目录：{}", dir.display()));
                    } else {
                        set_ctrl_text(ctrls.lbl_status, "未找到词库目录，请确认安装是否完整。");
                    }
                }
                ID_BTN_OPEN_DATA_DIR => {
                    let dir = settings_data_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    open_folder(&dir);
                    set_ctrl_text(ctrls.lbl_status, &format!("已打开数据目录：{}", dir.display()));
                }
                ID_BTN_RESET_ALL => {
                    let text = to_wide(
                        "确定要重置全部设置吗？\n\n双拼方案、候选栏样式、模糊音、按键纠错与智能选词都会恢复默认；个人输入记忆不受影响。",
                    );
                    let cap = to_wide("重置全部设置");
                    const MB_YESNO: u32 = 0x0000_0004;
                    const MB_ICONWARNING: u32 = 0x0000_0030;
                    const IDYES: i32 = 6;
                    if MessageBoxW(hwnd, text.as_ptr(), cap.as_ptr(), MB_YESNO | MB_ICONWARNING)
                        != IDYES
                    {
                        return 0;
                    }
                    let def = ImePersistentConfig::default();
                    if let Ok(mut guard) = GLOBAL_STATE.lock() {
                        if let Some(st) = guard.as_mut() {
                            st.persistent_cfg = def.clone();
                            st.session.apply_persistent_config(&st.persistent_cfg);
                            let _ = st.persistent_cfg.save();
                        }
                    }
                    populate_settings_controls(&ctrls, &def);
                    set_settings_page(hwnd, SETTINGS_PAGE.load(Ordering::Relaxed));
                    sync_ui_windows();
                    set_ctrl_text(ctrls.lbl_status, "已恢复默认设置。");
                }
                ID_BTN_SAVE => {
                    let mut updated_cfg = GLOBAL_STATE
                        .lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|st| st.persistent_cfg.clone()))
                        .unwrap_or_default();
                    read_settings_controls_into_cfg(&ctrls, &mut updated_cfg);
                    if !ime_ai::is_loopback_http_url(&updated_cfg.ai_config.api_base) {
                        set_ctrl_text(
                            ctrls.lbl_status,
                            "保存失败：已移除云端接口，仅允许填写本机回环地址（如 http://127.0.0.1:18434/v1）。",
                        );
                        return 0;
                    }
                    updated_cfg.ai_config.sanitize_local_only();
                    let next_mode = updated_cfg.local_model_mode;
                    let next_api_base = updated_cfg.ai_config.api_base.clone();
                    let next_model = updated_cfg.ai_config.model.clone();
                    let next_nova_tier = ManagedLocalLlm::nova_tier_for_config(&updated_cfg.nova_config)
                        .unwrap_or(NovaModelTier::Gpt2V1);
                    let need_nova_download = next_mode == LocalModelMode::NovaGpt2
                        && !ManagedLocalLlm::is_nova_tier_downloaded(next_nova_tier);
                    let mut saved_msg = None;
                    if let Ok(mut guard) = GLOBAL_STATE.lock() {
                        if let Some(st) = guard.as_mut() {
                            st.persistent_cfg = updated_cfg;
                            if next_mode == LocalModelMode::NovaGpt2 {
                                let _ = ManagedLocalLlm::apply_nova_tier_config(
                                    &mut st.persistent_cfg.nova_config,
                                    next_nova_tier,
                                );
                            }
                            st.session.apply_persistent_config(&st.persistent_cfg);
                            if need_nova_download {
                                st.session.set_nova_generator(None);
                            } else if let Err(e) = sync_nova_generator(st) {
                                saved_msg = Some(format!("本地模型模式已保存，但 Nova 生成器加载失败：{e}"));
                            }
                            set_cand_appearance(&st.persistent_cfg.candidate_appearance);
                            apply_cand_window_style(st.hwnd_cand, &st.persistent_cfg.candidate_appearance);
                            refresh_builtin_tier_state(&st.persistent_cfg);
                            let ok = st.persistent_cfg.save().is_ok();
                            if saved_msg.is_none() {
                                saved_msg = Some(if ok {
                                    if need_nova_download {
                                        format!(
                                            "设置已保存。本地模型模式：星语模型（{}），正在下载模型…",
                                            next_nova_tier.display_name()
                                        )
                                    } else {
                                        format!(
                                            "设置已保存并生效。本地模型模式：{}。",
                                            st.persistent_cfg.local_model_mode.label()
                                        )
                                    }
                                } else {
                                    "设置已生效，但写入 ime_config.json 失败，请检查磁盘权限。".to_string()
                                });
                            }
                        }
                    }
                    match next_mode {
                        LocalModelMode::QwenRerank if next_api_base.contains("18434") => {
                            ManagedLocalLlm::auto_start_if_configured(&next_api_base, &next_model, true);
                        }
                        LocalModelMode::NovaGpt2 if need_nova_download => {
                            if !start_nova_tier_download(next_nova_tier, ctrls.lbl_status) {
                                saved_msg = Some(
                                    "已保存星语模式，但当前有其它内置模型任务在运行，请稍后点击模型卡片下载。"
                                        .to_string(),
                                );
                            }
                        }
                        LocalModelMode::NovaGpt2 => {
                            if !DOWNLOAD_IN_PROGRESS.load(Ordering::SeqCst) {
                                ManagedLocalLlm::stop_server();
                                let cfg = GLOBAL_STATE
                                    .lock()
                                    .ok()
                                    .and_then(|g| g.as_ref().map(|st| st.persistent_cfg.nova_config.clone()))
                                    .unwrap_or_default();
                                std::thread::spawn(move || {
                                    let _ = ManagedLocalLlm::start_server_for_nova(&cfg);
                                });
                            }
                        }
                        _ => {
                            if !DOWNLOAD_IN_PROGRESS.load(Ordering::SeqCst) {
                                std::thread::spawn(|| {
                                    if ManagedLocalLlm::is_server_running() {
                                        ManagedLocalLlm::stop_server();
                                    }
                                });
                            }
                        }
                    }
                    if let Some(m) = saved_msg {
                        set_ctrl_text(ctrls.lbl_status, &m);
                    }
                    // 同步页的 WebDAV 配置随「保存设置」一并保存（不影响其他页面的保存逻辑）
                    let sync_base = ime_tsf_win::sync::SyncConfig::load();
                    let sync_cfg = collect_sync_config(&ctrls, &sync_base);
                    if let Err(e) = sync_cfg.save() {
                        set_ctrl_text(ctrls.lbl_status, &format!("同步配置保存失败：{e}"));
                    } else {
                        mark_auto_sync_dirty();
                    }
                    sync_ui_windows();
                }
                // IDCANCEL（Esc）与「关闭」按钮
                2 | ID_BTN_CLOSE => {
                    ShowWindow(hwnd, SW_HIDE);
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            ShowWindow(hwnd, SW_HIDE);
            0
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            refresh_system_theme();
            DefWindowProcW(hwnd, msg, w_param, l_param)
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

// ---------------------------------------------------------------------------
// 整句面板样式编辑器
//
// 照星语 `NovaThemeEditor.swift`：左列按 `NOVA_STYLE_FIELDS`（形状/字号）与
// `NOVA_COLOR_FIELDS`（颜色）逐项编辑，右侧 `paint_nova_theme_preview` 用真正的
// 整句面板绘制代码画与星语 `NovaThemeSample.tree` 同款示例；「保存并应用」写
// `ime_theme.json` 并立刻刷新候选窗。
// ---------------------------------------------------------------------------

const NOVA_ED_W: i32 = 1000;
const NOVA_ED_H: i32 = 560;
/// 形状卡片 / 颜色卡片 / 预览卡片（逻辑坐标）
const NOVA_ED_SHAPE_CARD: (i32, i32, i32, i32) = (16, 76, 316, 342);
const NOVA_ED_COLOR_CARD: (i32, i32, i32, i32) = (328, 76, 628, 510);
const NOVA_ED_PREVIEW_CARD: (i32, i32, i32, i32) = (640, 76, 984, 506);

static NOVA_EDITOR_HWND: AtomicIsize = AtomicIsize::new(0);
/// 编辑器里尚未保存的主题副本
static NOVA_EDIT_THEME: Mutex<Option<CandTheme>> = Mutex::new(None);

fn nova_edit_theme() -> CandTheme {
    NOVA_EDIT_THEME
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(cand_theme)
}

fn store_nova_edit_theme(theme: &CandTheme) {
    if let Ok(mut g) = NOVA_EDIT_THEME.lock() {
        *g = Some(theme.clone());
    }
}

fn format_nova_style_value(idx: usize, v: f32) -> String {
    let unit = NOVA_STYLE_FIELDS.get(idx).map(|f| f.4).unwrap_or("");
    if unit == "倍" {
        format!("{:.2}×", v)
    } else {
        format!("{:.0} 点", v)
    }
}

/// 创建编辑器子控件（只在 WM_CREATE 调一次）
unsafe fn create_nova_editor_controls(hwnd: isize) {
    let r = sres();
    let h_inst = GetModuleHandleW(null());
    let mk = |cls: &str,
              text: &str,
              style: u32,
              x: i32,
              y: i32,
              w: i32,
              h: i32,
              id: isize,
              font: isize|
     -> isize {
        let c_w = to_wide(cls);
        let t_w = to_wide(text);
        let hc = CreateWindowExW(
            0,
            c_w.as_ptr(),
            t_w.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            sc_settings(x),
            sc_settings(y),
            sc_settings(w),
            sc_settings(h),
            hwnd,
            id,
            h_inst,
            null(),
        );
        SendMessageW(hc, WM_SETFONT, font as usize, 0);
        hc
    };

    // 形状与字号：标签 + 「− 数值 +」步进器
    for (i, (label, _, _, _, _)) in NOVA_STYLE_FIELDS.iter().enumerate() {
        let y = 112 + i as i32 * 32;
        let base = ID_NOVA_STYLE_BASE + i as isize * 3;
        mk("STATIC", label, SS_NOPREFIX, 30, y + 4, 122, 22, 0, r.f_body);
        mk("BUTTON", "−", BS_OWNERDRAW | WS_TABSTOP, 156, y, 28, 26, base, r.f_body);
        mk(
            "STATIC",
            "",
            SS_NOPREFIX | 0x0000_0001 /* SS_CENTER */,
            186,
            y + 4,
            58,
            22,
            base + 2,
            r.f_body,
        );
        mk("BUTTON", "+", BS_OWNERDRAW | WS_TABSTOP, 246, y, 28, 26, base + 1, r.f_body);
    }

    // 颜色：标签 + 色块按钮 + #RRGGBB
    for (i, (label, _)) in NOVA_COLOR_FIELDS.iter().enumerate() {
        let y = 112 + i as i32 * 30;
        mk("STATIC", label, SS_NOPREFIX, 342, y + 3, 106, 20, 0, r.f_small);
        mk(
            "BUTTON",
            "",
            BS_OWNERDRAW | WS_TABSTOP,
            452,
            y,
            40,
            22,
            ID_NOVA_COLOR_BASE + i as isize,
            r.f_body,
        );
        mk(
            "STATIC",
            "",
            SS_NOPREFIX,
            500,
            y + 3,
            92,
            20,
            ID_NOVA_HEX_BASE + i as isize,
            r.f_small,
        );
    }

    // 底部按钮
    mk("BUTTON", "恢复默认", BS_OWNERDRAW | WS_TABSTOP, 640, 522, 96, 32, ID_BTN_NOVA_RESET, r.f_body);
    mk("BUTTON", "取消", BS_OWNERDRAW | WS_TABSTOP, 748, 522, 84, 32, ID_BTN_NOVA_CANCEL, r.f_body);
    mk("BUTTON", "保存并应用", BS_OWNERDRAW | WS_TABSTOP, 844, 522, 140, 32, ID_BTN_NOVA_SAVE, r.f_body_bold);
}

/// 把 NOVA_EDIT_THEME 的当前值回填到编辑器控件文本
unsafe fn refresh_nova_editor_controls(hwnd: isize) {
    let theme = nova_edit_theme();
    let fs = cand_app().font_size;
    for i in 0..NOVA_STYLE_FIELDS.len() {
        let v = theme.nova_style_value(i, fs);
        let txt = format_nova_style_value(i, v);
        set_ctrl_text(GetDlgItem(hwnd, (ID_NOVA_STYLE_BASE + i as isize * 3 + 2) as i32), &txt);
    }
    for i in 0..NOVA_COLOR_FIELDS.len() {
        let hex = CandTheme::color_hex(theme.nova_color_at(i));
        set_ctrl_text(GetDlgItem(hwnd, (ID_NOVA_HEX_BASE + i as isize) as i32), &hex);
        let sw = GetDlgItem(hwnd, (ID_NOVA_COLOR_BASE + i as isize) as i32);
        if sw != 0 {
            InvalidateRect(sw, null(), 0);
        }
    }
}

unsafe fn paint_nova_editor(hwnd: isize) {
    let prev_scale = ui_scale();
    set_ui_scale(settings_scale());
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc_screen = BeginPaint(hwnd, &mut ps);
    let hdc = CreateCompatibleDC(hdc_screen);
    let hbm = CreateCompatibleBitmap(hdc_screen, sc(NOVA_ED_W), sc(NOVA_ED_H));
    let old_bm = SelectObject(hdc, hbm);
    SetBkMode(hdc, TRANSPARENT);
    let r = sres();

    fill_rect_color(hdc, 0, 0, NOVA_ED_W, NOVA_ED_H, C_BG());

    // 标题区
    s_text(hdc, r.f_title, C_TEXT(), 20, 14, NOVA_ED_W - 20, 46, "编辑整句面板样式", T_LINE);
    s_text(
        hdc,
        r.f_small,
        C_TEXT2(),
        20,
        48,
        NOVA_ED_W - 20,
        70,
        "字段与星语主题一一对应：字号与形状按「点」计，不随候选词字号缩放；修改后右侧实时预览。",
        T_LINE,
    );

    // 形状与字号卡片
    {
        let (l, t, rr, b) = NOVA_ED_SHAPE_CARD;
        s_round(hdc, l, t, rr, b, 12, C_CARD(), C_BORDER());
        s_text(hdc, r.f_heading, C_TEXT(), l + 14, t + 8, rr - 14, t + 28, "形状与字号", T_LINE);
    }
    // 颜色卡片
    {
        let (l, t, rr, b) = NOVA_ED_COLOR_CARD;
        s_round(hdc, l, t, rr, b, 12, C_CARD(), C_BORDER());
        s_text(hdc, r.f_heading, C_TEXT(), l + 14, t + 8, rr - 14, t + 28, "颜色", T_LINE);
    }
    // 预览卡片（深色底，同星语 NovaPreviewCard）
    {
        let (l, t, rr, b) = NOVA_ED_PREVIEW_CARD;
        s_round(hdc, l, t, rr, b, 12, C_CARD(), C_BORDER());
        s_text(hdc, r.f_heading, C_TEXT(), l + 14, t + 8, rr - 14, t + 28, "预览", T_LINE);
        s_round(hdc, 650, 112, 974, 496, 10, 0x002E2E2E, 0x002E2E2E);
        let theme = nova_edit_theme();
        let app = cand_app();
        let scale_pct = (settings_scale() * 100.0).round().max(100.0) as i32;
        cand_ui::paint_nova_theme_preview(
            hdc,
            sc(662),
            sc(124),
            &theme,
            scale_pct,
            app.font_size,
            sc(300),
        );
    }

    // 底栏
    fill_rect_color(hdc, 0, 512, NOVA_ED_W, 513, C_BORDER());
    s_text(
        hdc,
        r.f_small,
        C_MUTED(),
        20,
        524,
        628,
        554,
        "提示：字号显示为候选词字号对应的默认点数；点 − / + 后固定为所选点数，「恢复默认」回到自动跟随。颜色点色块后用系统调色板选择。",
        DT_WORDBREAK,
    );

    BitBlt(hdc_screen, 0, 0, sc(NOVA_ED_W), sc(NOVA_ED_H), hdc, 0, 0, SRCCOPY);
    SelectObject(hdc, old_bm);
    DeleteObject(hbm);
    DeleteDC(hdc);
    EndPaint(hwnd, &ps);
    set_ui_scale(prev_scale);
}

unsafe fn nova_editor_draw_item(dis: &DRAWITEMSTRUCT) {
    let prev_scale = ui_scale();
    set_ui_scale(settings_scale());
    let r = sres();
    let hdc = dis.hdc;
    let rc = RECT {
        left: to_logical(dis.rc_item.left),
        top: to_logical(dis.rc_item.top),
        right: to_logical(dis.rc_item.right),
        bottom: to_logical(dis.rc_item.bottom),
    };
    let id = dis.ctl_id as isize;
    let pressed = dis.item_state & ODS_SELECTED != 0;
    SetBkMode(hdc, TRANSPARENT);
    fill_rect_struct(hdc, &rc, C_CARD());

    // 颜色色块
    if (ID_NOVA_COLOR_BASE..ID_NOVA_COLOR_BASE + NOVA_COLOR_FIELDS.len() as isize).contains(&id) {
        let idx = (id - ID_NOVA_COLOR_BASE) as usize;
        let theme = nova_edit_theme();
        let col = theme.nova_color_at(idx);
        let border = if pressed { C_ACCENT() } else { C_INPUT_BORDER() };
        s_round(hdc, rc.left, rc.top, rc.right, rc.bottom, 6, col, border);
        if pressed {
            s_round(hdc, rc.left + 1, rc.top + 1, rc.right - 1, rc.bottom - 1, 5, col, border);
        }
        set_ui_scale(prev_scale);
        return;
    }

    // 步进器「−」「+」与普通按钮
    let is_stepper = (ID_NOVA_STYLE_BASE..ID_NOVA_STYLE_BASE + NOVA_STYLE_FIELDS.len() as isize * 3)
        .contains(&id)
        && ((id - ID_NOVA_STYLE_BASE) % 3) != 2;
    let primary = id == ID_BTN_NOVA_SAVE;
    let (fill, border, fg, font) = if is_stepper {
        if pressed {
            (C_PRESSED(), C_INPUT_BORDER(), C_TEXT(), r.f_body_bold)
        } else {
            (C_CARD(), C_INPUT_BORDER(), C_TEXT(), r.f_body_bold)
        }
    } else if primary {
        if pressed {
            (C_ACCENT_DARK(), C_ACCENT_DARK(), C_CARD(), r.f_body_bold)
        } else {
            (C_ACCENT(), C_ACCENT(), C_CARD(), r.f_body_bold)
        }
    } else if pressed {
        (C_PRESSED(), C_INPUT_BORDER(), C_TEXT(), r.f_body)
    } else {
        (C_CARD(), C_INPUT_BORDER(), C_TEXT(), r.f_body)
    };
    s_round(hdc, rc.left, rc.top, rc.right, rc.bottom, 8, fill, border);
    let text = get_window_text_string(dis.hwnd_item);
    s_text(hdc, font, fg, rc.left + 4, rc.top, rc.right - 4, rc.bottom, &text, T_CENTER);
    set_ui_scale(prev_scale);
}

unsafe extern "system" fn wnd_proc_nova_editor(
    hwnd: isize,
    msg: u32,
    w_param: usize,
    l_param: isize,
) -> isize {
    match msg {
        WM_CREATE => {
            create_nova_editor_controls(hwnd);
            refresh_nova_editor_controls(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint_nova_editor(hwnd);
            0
        }
        WM_DRAWITEM => {
            if l_param != 0 {
                nova_editor_draw_item(&*(l_param as *const DRAWITEMSTRUCT));
            }
            1
        }
        WM_CTLCOLORSTATIC => {
            // 数值与十六进制文本用正文色，字段标签用次要文字色
            let child = l_param as isize;
            let mut is_value = false;
            for i in 0..NOVA_STYLE_FIELDS.len() {
                if child != 0
                    && child == GetDlgItem(hwnd, (ID_NOVA_STYLE_BASE + i as isize * 3 + 2) as i32)
                {
                    is_value = true;
                }
            }
            for i in 0..NOVA_COLOR_FIELDS.len() {
                if child != 0 && child == GetDlgItem(hwnd, (ID_NOVA_HEX_BASE + i as isize) as i32) {
                    is_value = true;
                }
            }
            SetBkColor(w_param as isize, C_CARD());
            SetTextColor(w_param as isize, if is_value { C_TEXT() } else { C_TEXT2() });
            sres().br_white
        }
        WM_COMMAND => {
            let id = (w_param & 0xFFFF) as isize;
            let notify_code = (w_param >> 16) & 0xFFFF;
            if notify_code != BN_CLICKED && notify_code != BN_DOUBLECLICKED {
                return 0;
            }
            match id {
                // 形状/字号步进器
                id if (ID_NOVA_STYLE_BASE
                    ..ID_NOVA_STYLE_BASE + NOVA_STYLE_FIELDS.len() as isize * 3)
                    .contains(&id) =>
                {
                    let rel = (id - ID_NOVA_STYLE_BASE) as usize;
                    let idx = rel / 3;
                    let which = rel % 3;
                    if which == 2 {
                        return 0;
                    }
                    let Some((_, min, max, step, _)) = NOVA_STYLE_FIELDS.get(idx).copied() else {
                        return 0;
                    };
                    let mut theme = nova_edit_theme();
                    let fs = cand_app().font_size;
                    let cur = theme.nova_style_value(idx, fs);
                    let delta = if which == 0 { -step } else { step };
                    let mut next = cur + delta;
                    next = if step < 1.0 {
                        (next * 20.0).round() / 20.0
                    } else {
                        next.round()
                    };
                    next = next.clamp(min, max);
                    theme.set_nova_style_value(idx, next);
                    store_nova_edit_theme(&theme);
                    refresh_nova_editor_controls(hwnd);
                    InvalidateRect(hwnd, null(), 0);
                }
                // 颜色色块：系统调色板
                id if (ID_NOVA_COLOR_BASE
                    ..ID_NOVA_COLOR_BASE + NOVA_COLOR_FIELDS.len() as isize)
                    .contains(&id) =>
                {
                    let idx = (id - ID_NOVA_COLOR_BASE) as usize;
                    let mut theme = nova_edit_theme();
                    let cur = theme.nova_color_at(idx);
                    let mut custom: [u32; 16] = [0; 16];
                    let mut cc = ChooseColorW {
                        l_struct_size: std::mem::size_of::<ChooseColorW>() as u32,
                        hwnd_owner: hwnd,
                        h_instance: GetModuleHandleW(null()),
                        rgb_result: cur,
                        lp_cust_colors: custom.as_mut_ptr(),
                        // CC_RGBINIT | CC_FULLOPEN | CC_ANYCOLOR
                        flags: 0x0000_0001 | 0x0000_0002 | 0x0000_0100,
                        l_cust_data: 0,
                        lpfn_hook: 0,
                        lp_template_name: null(),
                    };
                    if ChooseColorW(&mut cc) != 0 {
                        theme.set_nova_color_at(idx, cc.rgb_result);
                        store_nova_edit_theme(&theme);
                        refresh_nova_editor_controls(hwnd);
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
                ID_BTN_NOVA_RESET => {
                    let mut theme = nova_edit_theme();
                    theme.reset_nova_style_and_colors();
                    store_nova_edit_theme(&theme);
                    refresh_nova_editor_controls(hwnd);
                    InvalidateRect(hwnd, null(), 0);
                }
                ID_BTN_NOVA_SAVE => {
                    let theme = nova_edit_theme();
                    let ok = apply_cand_theme(theme);
                    sync_ui_windows();
                    let (settings_hwnd, lbl) = GLOBAL_STATE
                        .lock()
                        .ok()
                        .and_then(|g| {
                            g.as_ref()
                                .map(|st| (st.hwnd_settings, st.settings_ctrls.lbl_status))
                        })
                        .unwrap_or((0, 0));
                    if lbl != 0 {
                        set_ctrl_text(
                            lbl,
                            if ok {
                                "整句面板样式已保存并生效（写入 ime_theme.json）。"
                            } else {
                                "整句面板样式已生效，但写入 ime_theme.json 失败，请检查磁盘权限。"
                            },
                        );
                    }
                    if settings_hwnd != 0 {
                        InvalidateRect(settings_hwnd, null(), 0);
                    }
                    DestroyWindow(hwnd);
                }
                // IDCANCEL（Esc）与「取消」按钮
                2 | ID_BTN_NOVA_CANCEL => {
                    DestroyWindow(hwnd);
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            NOVA_EDITOR_HWND.store(0, Ordering::Relaxed);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

/// 打开（或重新聚焦）整句面板样式编辑器
unsafe fn open_nova_theme_editor(owner: isize) {
    let existing = NOVA_EDITOR_HWND.load(Ordering::Relaxed);
    if existing != 0 && IsWindow(existing) != 0 {
        store_nova_edit_theme(&cand_theme());
        refresh_nova_editor_controls(existing);
        InvalidateRect(existing, null(), 0);
        ShowWindow(existing, SW_SHOW);
        SetForegroundWindow(existing);
        return;
    }
    store_nova_edit_theme(&cand_theme());
    let class = to_wide("RustAiGlobalImeNovaEditorV1");
    let style = WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let mut wr = RECT {
        left: 0,
        top: 0,
        right: sc_settings(NOVA_ED_W),
        bottom: sc_settings(NOVA_ED_H),
    };
    AdjustWindowRectEx(&mut wr, style, 0, WS_EX_APPWINDOW);
    let (ow, oh) = (wr.right - wr.left, wr.bottom - wr.top);
    // 以设置窗为中心
    let mut rc_owner = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let (mut px, mut py) = (0, 0);
    if owner != 0 && GetWindowRect(owner, &mut rc_owner) != 0 {
        px = rc_owner.left + (rc_owner.right - rc_owner.left - ow) / 2;
        py = rc_owner.top + (rc_owner.bottom - rc_owner.top - oh) / 2;
    } else if let Some((pw, ph)) = primary_physical_size() {
        px = (pw - ow) / 2;
        py = (ph - oh) / 2;
    }
    let prev_dpi_ctx = set_thread_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let hwnd = CreateWindowExW(
        WS_EX_APPWINDOW,
        class.as_ptr(),
        to_wide("编辑整句面板样式").as_ptr(),
        style,
        px.max(0),
        py.max(0),
        ow,
        oh,
        owner,
        0,
        GetModuleHandleW(null()),
        null(),
    );
    if prev_dpi_ctx != 0 {
        set_thread_dpi_context(prev_dpi_ctx);
    }
    if hwnd != 0 {
        NOVA_EDITOR_HWND.store(hwnd, Ordering::Relaxed);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
}

// ---------------------------------------------------------------------------
// 用户词管理窗口（浏览 / 搜索 / 逐条删除个人词库记录）
// ---------------------------------------------------------------------------

const USER_WORDS_W: i32 = 760;
const USER_WORDS_H: i32 = 620;
const USER_WORD_ROW_H: i32 = 34;
const USER_WORDS_ADD_Y: i32 = 86;
const USER_WORDS_LIST_X: i32 = 24;
const USER_WORDS_LIST_Y: i32 = 196;
const USER_WORDS_LIST_W: i32 = USER_WORDS_W - 48;
const USER_WORDS_LIST_H: i32 = USER_WORDS_H - USER_WORDS_LIST_Y - 68;

const LB_ADDSTRING: u32 = 0x0180;
const LB_RESETCONTENT: u32 = 0x0184;
const LB_GETSEL: u32 = 0x0187;
const LB_GETCOUNT: u32 = 0x018B;
const LB_SETITEMHEIGHT: u32 = 0x01A0;
const LBS_NOTIFY: u32 = 0x0001;
const LBS_OWNERDRAWFIXED: u32 = 0x0010;
const LBS_NOINTEGRALHEIGHT: u32 = 0x0100;
const LBS_EXTENDEDSEL: u32 = 0x0800;
const WS_VSCROLL: u32 = 0x0020_0000;
const WS_BORDER: u32 = 0x0080_0000;
const WM_CTLCOLORLISTBOX: u32 = 0x0134;
const EN_CHANGE: usize = 0x0300;
const EM_SETCUEBANNER: u32 = 0x1501;
const SS_RIGHT: u32 = 0x0002;

static USER_WORDS_HWND: AtomicIsize = AtomicIsize::new(0);

/// 用户词列表里的一行（来自 `UserDict.records`：打字上屏学习到的个人词频记录）
#[derive(Clone)]
struct UserWordRow {
    code_key: String,
    text: String,
    commit_count: u32,
    explicit_count: u32,
    manual: bool,
    last_updated_secs: u64,
    last_seq: u64,
}

/// 当前窗口里过滤后的可见行，下标与 LISTBOX 条目一一对应
static USER_WORDS_VIEW: Mutex<Vec<UserWordRow>> = Mutex::new(Vec::new());

/// 读取个人词库全部记录，按最近使用倒序（时间相同看序号，再看上屏次数）
fn user_word_rows_snapshot() -> Vec<UserWordRow> {
    let mut rows: Vec<UserWordRow> = Vec::new();
    if let Ok(guard) = GLOBAL_STATE.lock() {
        if let Some(st) = guard.as_ref() {
            rows.extend(st.session.core.user_dict.records.values().map(|r| UserWordRow {
                code_key: r.code_key.clone(),
                text: r.text.clone(),
                commit_count: r.commit_count,
                explicit_count: r.explicit_count,
                manual: r.manual,
                last_updated_secs: r.last_updated_secs,
                last_seq: r.last_seq,
            }));
        }
    }
    rows.sort_by(|a, b| {
        b.last_updated_secs
            .cmp(&a.last_updated_secs)
            .then_with(|| b.last_seq.cmp(&a.last_seq))
            .then_with(|| b.commit_count.cmp(&a.commit_count))
            .then_with(|| a.text.cmp(&b.text))
    });
    rows
}

fn format_user_word_time(updated: u64, now: u64) -> String {
    let diff = now.saturating_sub(updated);
    if diff < 60 {
        "刚刚".to_string()
    } else if diff < 3600 {
        format!("{} 分钟前", diff / 60)
    } else if diff < 86400 {
        format!("{} 小时前", diff / 3600)
    } else if diff < 2_592_000 {
        format!("{} 天前", diff / 86400)
    } else {
        format!("{} 个月前", diff / 2_592_000)
    }
}

/// 重建列表条目：读搜索框过滤、填 LISTBOX、更新计数；空列表时隐藏 LISTBOX 露出空状态提示
unsafe fn refresh_user_words_list(hwnd: isize) {
    let list = GetDlgItem(hwnd, ID_LIST_USER_WORDS as i32);
    let edit = GetDlgItem(hwnd, ID_EDT_USER_WORD_SEARCH as i32);
    let query = if edit != 0 {
        get_ctrl_text(edit).to_lowercase()
    } else {
        String::new()
    };
    let all = user_word_rows_snapshot();
    let total = all.len();
    let view: Vec<UserWordRow> = all
        .into_iter()
        .filter(|row| {
            query.is_empty()
                || row.text.to_lowercase().contains(&query)
                || row.code_key.to_lowercase().contains(&query)
        })
        .collect();
    let shown = view.len();
    if let Ok(mut g) = USER_WORDS_VIEW.lock() {
        *g = view.clone();
    }
    if list != 0 {
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        for row in &view {
            let mut w: Vec<u16> = row.text.encode_utf16().collect();
            w.push(0);
            SendMessageW(list, LB_ADDSTRING, 0, w.as_ptr() as isize);
        }
        if !view.is_empty() {
            SendMessageW(list, LB_SETITEMHEIGHT, 0, sc_settings(USER_WORD_ROW_H) as isize);
            InvalidateRect(list, null(), 1);
        }
        ShowWindow(list, if view.is_empty() { SW_HIDE } else { SW_SHOW });
    }
    let count = GetDlgItem(hwnd, ID_STATIC_USER_WORD_COUNT as i32);
    if count != 0 {
        let txt = if query.is_empty() {
            format!("共 {total} 条")
        } else {
            format!("显示 {shown} / 共 {total} 条")
        };
        set_ctrl_text(count, &txt);
    }
    InvalidateRect(hwnd, null(), 0);
}

/// 画一行用户词（OWNERDRAWFIXED LISTBOX 的 WM_DRAWITEM）
unsafe fn draw_user_word_list_item(dis: &DRAWITEMSTRUCT) {
    let prev_scale = ui_scale();
    set_ui_scale(settings_scale());
    let r = sres();
    let hdc = dis.hdc;
    let rc = RECT {
        left: to_logical(dis.rc_item.left),
        top: to_logical(dis.rc_item.top),
        right: to_logical(dis.rc_item.right),
        bottom: to_logical(dis.rc_item.bottom),
    };
    let selected = dis.item_state & ODS_SELECTED != 0;
    fill_rect_color(
        hdc,
        rc.left,
        rc.top,
        rc.right,
        rc.bottom,
        if selected { C_ACCENT_SOFT() } else { C_CARD() },
    );
    fill_rect_color(hdc, rc.left + 14, rc.bottom - 1, rc.right - 14, rc.bottom, C_BORDER());
    let idx = dis.item_id as usize;
    let row = USER_WORDS_VIEW
        .lock()
        .ok()
        .and_then(|v| v.get(idx).cloned());
    if let Some(row) = row {
        SetBkMode(hdc, TRANSPARENT);
        s_text(
            hdc,
            r.f_body_bold,
            C_TEXT(),
            rc.left + 14,
            rc.top,
            rc.left + 170,
            rc.bottom,
            &row.text,
            T_LINE,
        );
        s_text(
            hdc,
            r.f_small,
            if row.manual { C_ACCENT() } else { C_MUTED() },
            rc.left + 170,
            rc.top,
            rc.left + 214,
            rc.bottom,
            if row.manual { "手动" } else { "学习" },
            T_LINE,
        );
        s_text(
            hdc,
            r.f_small,
            C_TEXT2(),
            rc.left + 214,
            rc.top,
            rc.left + 382,
            rc.bottom,
            &row.code_key,
            T_LINE,
        );
        s_text(
            hdc,
            r.f_small,
            C_TEXT2(),
            rc.left + 382,
            rc.top,
            rc.left + 466,
            rc.bottom,
            &format!("{} 次", row.commit_count),
            T_LINE,
        );
        s_text(
            hdc,
            r.f_small,
            if row.explicit_count > 0 { C_TEXT2() } else { C_MUTED() },
            rc.left + 466,
            rc.top,
            rc.left + 552,
            rc.bottom,
            &format!("{} 次", row.explicit_count),
            T_LINE,
        );
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        s_text(
            hdc,
            r.f_small,
            C_MUTED(),
            rc.left + 560,
            rc.top,
            rc.right - 8,
            rc.bottom,
            &format_user_word_time(row.last_updated_secs, now),
            T_LINE,
        );
    }
    set_ui_scale(prev_scale);
}

/// 绘制用户词窗口背景（标题、说明、表头、空状态、底部分隔线）
unsafe fn paint_user_words(hwnd: isize) {
    let prev_scale = ui_scale();
    set_ui_scale(settings_scale());
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc_screen = BeginPaint(hwnd, &mut ps);
    let hdc = CreateCompatibleDC(hdc_screen);
    let hbm = CreateCompatibleBitmap(hdc_screen, sc(USER_WORDS_W), sc(USER_WORDS_H));
    let old_bm = SelectObject(hdc, hbm);
    SetBkMode(hdc, TRANSPARENT);
    let r = sres();

    fill_rect_color(hdc, 0, 0, USER_WORDS_W, USER_WORDS_H, C_CARD());

    s_text(
        hdc,
        r.f_title,
        C_TEXT(),
        24,
        16,
        USER_WORDS_W - 24,
        50,
        "用户词管理",
        T_LINE,
    );
    s_text(
        hdc,
        r.f_small,
        C_TEXT2(),
        24,
        54,
        USER_WORDS_W - 24,
        74,
        "可手动添加词库里没有的词（英文词可只填词条，编码自动取小写）；下方列出全部个人词库记录。",
        T_LINE,
    );

    // 表头（与列表行内的列位置对齐：列表从 x=24 起）
    let lx = USER_WORDS_LIST_X;
    s_text(hdc, r.f_small, C_MUTED(), lx + 14, 162, lx + 170, 186, "词", T_LINE);
    s_text(hdc, r.f_small, C_MUTED(), lx + 170, 162, lx + 214, 186, "类型", T_LINE);
    s_text(hdc, r.f_small, C_MUTED(), lx + 214, 162, lx + 382, 186, "编码", T_LINE);
    s_text(hdc, r.f_small, C_MUTED(), lx + 382, 162, lx + 466, 186, "上屏次数", T_LINE);
    s_text(hdc, r.f_small, C_MUTED(), lx + 466, 162, lx + 552, 186, "主动改选", T_LINE);
    s_text(hdc, r.f_small, C_MUTED(), lx + 560, 162, lx + 706, 186, "最近使用", T_LINE);
    fill_rect_color(hdc, 24, 190, USER_WORDS_W - 24, 191, C_BORDER());

    // 列表为空（LISTBOX 被隐藏）时显示空状态提示
    let empty = USER_WORDS_VIEW
        .lock()
        .map(|v| v.is_empty())
        .unwrap_or(true);
    if empty {
        let edit = GetDlgItem(hwnd, ID_EDT_USER_WORD_SEARCH as i32);
        let searching = edit != 0 && !get_ctrl_text(edit).is_empty();
        let msg = if searching {
            "没有匹配的用户词"
        } else {
            "还没有用户词记录\n在上方添加词条，或用输入法上屏确认过的字词会出现在这里"
        };
        s_text(
            hdc,
            r.f_body,
            C_MUTED(),
            USER_WORDS_LIST_X,
            USER_WORDS_LIST_Y + 80,
            USER_WORDS_W - USER_WORDS_LIST_X,
            USER_WORDS_LIST_Y + 210,
            msg,
            DT_CENTER | DT_WORDBREAK,
        );
    }

    fill_rect_color(
        hdc,
        24,
        USER_WORDS_H - 64,
        USER_WORDS_W - 24,
        USER_WORDS_H - 63,
        C_BORDER(),
    );

    BitBlt(hdc_screen, 0, 0, sc(USER_WORDS_W), sc(USER_WORDS_H), hdc, 0, 0, SRCCOPY);
    SelectObject(hdc, old_bm);
    DeleteObject(hbm);
    DeleteDC(hdc);
    EndPaint(hwnd, &ps);
    set_ui_scale(prev_scale);
}

unsafe fn create_user_words_controls(hwnd: isize) {
    let r = sres();
    let h_inst = GetModuleHandleW(null());
    let mk = |cls: &str,
              text: &str,
              style: u32,
              x: i32,
              y: i32,
              w: i32,
              h: i32,
              id: isize,
              font: isize|
     -> isize {
        let c_w = to_wide(cls);
        let t_w = to_wide(text);
        let hc = CreateWindowExW(
            0,
            c_w.as_ptr(),
            t_w.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            sc_settings(x),
            sc_settings(y),
            sc_settings(w),
            sc_settings(h),
            hwnd,
            id,
            h_inst,
            null(),
        );
        SendMessageW(hc, WM_SETFONT, font as usize, 0);
        hc
    };

    // 手动添加词条（与 iOS「添加词条」共用引擎 add_user_word）：
    // 英文词可只填词条，编码留空时自动取词条的小写 ASCII 形式；中文词填对应拼音编码。
    mk("STATIC", "编码", SS_NOPREFIX, 24, USER_WORDS_ADD_Y + 5, 40, 22, 0, r.f_small);
    let edt_code = mk(
        "EDIT",
        "",
        ES_AUTOHSCROLL | WS_TABSTOP | WS_BORDER,
        66,
        USER_WORDS_ADD_Y,
        150,
        28,
        ID_EDT_USER_WORD_CODE,
        r.f_body,
    );
    let cue_code = to_wide("拼音编码，英文词可留空");
    SendMessageW(edt_code, EM_SETCUEBANNER, 1, cue_code.as_ptr() as isize);
    mk("STATIC", "词条", SS_NOPREFIX, 226, USER_WORDS_ADD_Y + 5, 40, 22, 0, r.f_small);
    let edt_word = mk(
        "EDIT",
        "",
        ES_AUTOHSCROLL | WS_TABSTOP | WS_BORDER,
        268,
        USER_WORDS_ADD_Y,
        340,
        28,
        ID_EDT_USER_WORD_TEXT,
        r.f_body,
    );
    let cue_word = to_wide("要添加的词，如 GitHub / 自定义术语");
    SendMessageW(edt_word, EM_SETCUEBANNER, 1, cue_word.as_ptr() as isize);
    mk(
        "BUTTON",
        "添加",
        BS_OWNERDRAW | WS_TABSTOP,
        620,
        USER_WORDS_ADD_Y,
        116,
        28,
        ID_BTN_USER_WORD_ADD,
        r.f_body,
    );

    mk("STATIC", "搜索", SS_NOPREFIX, 24, 132, 40, 22, 0, r.f_small);
    let edt = mk(
        "EDIT",
        "",
        ES_AUTOHSCROLL | WS_TABSTOP | WS_BORDER,
        66,
        128,
        260,
        26,
        ID_EDT_USER_WORD_SEARCH,
        r.f_body,
    );
    let cue = to_wide("按词或编码搜索");
    SendMessageW(edt, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);
    mk(
        "STATIC",
        "",
        SS_NOPREFIX | SS_RIGHT,
        USER_WORDS_W - 320,
        132,
        296,
        22,
        ID_STATIC_USER_WORD_COUNT,
        r.f_small,
    );

    mk(
        "LISTBOX",
        "",
        WS_VSCROLL | WS_TABSTOP | LBS_OWNERDRAWFIXED | LBS_NOTIFY | LBS_EXTENDEDSEL | LBS_NOINTEGRALHEIGHT,
        USER_WORDS_LIST_X,
        USER_WORDS_LIST_Y,
        USER_WORDS_LIST_W,
        USER_WORDS_LIST_H,
        ID_LIST_USER_WORDS,
        r.f_body,
    );

    mk(
        "STATIC",
        "",
        SS_NOPREFIX,
        24,
        USER_WORDS_H - 50,
        USER_WORDS_W - 300,
        22,
        ID_STATIC_USER_WORD_STATUS,
        r.f_small,
    );
    mk(
        "BUTTON",
        "删除所选",
        BS_OWNERDRAW | WS_TABSTOP,
        USER_WORDS_W - 244,
        USER_WORDS_H - 54,
        108,
        32,
        ID_BTN_USER_WORD_DELETE,
        r.f_body,
    );
    mk(
        "BUTTON",
        "关闭",
        BS_OWNERDRAW | WS_TABSTOP,
        USER_WORDS_W - 128,
        USER_WORDS_H - 54,
        104,
        32,
        ID_BTN_USER_WORD_CLOSE,
        r.f_body,
    );
}

/// 与 iOS `UserWordDraft.normalizedCode` 一致：只留 ASCII 字母数字并转小写
fn normalize_user_word_code(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// 从「编码 / 词条」录入框添加一条手动词条，语义与 iOS「添加词条」一致：
/// 英文词可只填词条（编码自动取小写），中文词填拼音编码；保存后立即落盘、清缓存并标同步脏。
unsafe fn add_user_word_from_controls(hwnd: isize) {
    let status = GetDlgItem(hwnd, ID_STATIC_USER_WORD_STATUS as i32);
    let code_edit = GetDlgItem(hwnd, ID_EDT_USER_WORD_CODE as i32);
    let word_edit = GetDlgItem(hwnd, ID_EDT_USER_WORD_TEXT as i32);
    let raw_code = if code_edit != 0 {
        get_ctrl_text(code_edit)
    } else {
        String::new()
    };
    let raw_word = if word_edit != 0 {
        get_ctrl_text(word_edit)
    } else {
        String::new()
    };
    let raw_code = raw_code.trim();
    let word = raw_word.trim();
    let fail = |msg: &str| {
        if status != 0 {
            set_ctrl_text(status, msg);
        }
    };
    if word.is_empty() {
        fail("请先填写词条");
        return;
    }
    if !raw_code.is_empty()
        && !raw_code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '\'')
    {
        fail("编码只能包含字母和数字");
        return;
    }
    let mut code = normalize_user_word_code(raw_code);
    if code.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b.is_ascii_whitespace())
    {
        code = normalize_user_word_code(word);
    }
    if code.is_empty() {
        fail("请填写编码（中文词需要拼音编码）");
        return;
    }
    // 与 iOS 保存前校验一致：全小写英文回显直接输入即可，无需占用个人词库
    if word.bytes().all(|b| b.is_ascii_lowercase()) && word == code {
        fail("全小写英文直接输入即可，无需添加");
        return;
    }

    let mut added = false;
    if let Ok(mut guard) = GLOBAL_STATE.lock() {
        if let Some(st) = guard.as_mut() {
            if st.session.core.add_user_word(&code, word) {
                st.session.core.flush_user_dict();
                st.session.ai.invalidate_cache_for_pinyin(&code);
                added = true;
            }
        }
    }
    if !added {
        fail("添加失败，请检查编码与词条");
        return;
    }
    mark_auto_sync_dirty();
    // 清空搜索与录入框，确保刚添加的词立刻出现在列表里
    let search = GetDlgItem(hwnd, ID_EDT_USER_WORD_SEARCH as i32);
    if search != 0 {
        set_ctrl_text(search, "");
    }
    if code_edit != 0 {
        set_ctrl_text(code_edit, "");
    }
    if word_edit != 0 {
        set_ctrl_text(word_edit, "");
        SetFocus(word_edit);
    }
    refresh_user_words_list(hwnd);
    sync_ui_windows();
    if status != 0 {
        set_ctrl_text(status, &format!("已添加词条「{word}」（编码 {code}）"));
    }
}

/// 删除 LISTBOX 里选中的用户词记录（逐条 `forget_user_word` + 落盘）
unsafe fn delete_selected_user_words(hwnd: isize) {
    let list = GetDlgItem(hwnd, ID_LIST_USER_WORDS as i32);
    let status = GetDlgItem(hwnd, ID_STATIC_USER_WORD_STATUS as i32);
    if list == 0 {
        return;
    }
    let count = SendMessageW(list, LB_GETCOUNT, 0, 0).max(0) as usize;
    let mut picked: Vec<UserWordRow> = Vec::new();
    if let Ok(view) = USER_WORDS_VIEW.lock() {
        for i in 0..count {
            if SendMessageW(list, LB_GETSEL, i, 0) > 0 {
                if let Some(row) = view.get(i) {
                    picked.push(row.clone());
                }
            }
        }
    }
    if picked.is_empty() {
        if status != 0 {
            set_ctrl_text(status, "请先在列表里选中要删除的词（按住 Ctrl / Shift 可多选）");
        }
        return;
    }

    let msg = if picked.len() == 1 {
        format!(
            "确定删除用户词「{}」（{}）？\n\n删除后输入法不再优先推荐它；以后重新上屏会再次学习。",
            picked[0].text, picked[0].code_key
        )
    } else {
        format!(
            "确定删除选中的 {} 条用户词？\n\n删除后输入法不再优先推荐它们；以后重新上屏会再次学习。",
            picked.len()
        )
    };
    let tw = to_wide(&msg);
    let cw = to_wide("删除用户词");
    const MB_YESNO: u32 = 0x0000_0004;
    const MB_ICONWARNING: u32 = 0x0000_0030;
    const IDYES: i32 = 6;
    if MessageBoxW(hwnd, tw.as_ptr(), cw.as_ptr(), MB_YESNO | MB_ICONWARNING) != IDYES {
        return;
    }

    let mut removed = 0usize;
    if let Ok(mut guard) = GLOBAL_STATE.lock() {
        if let Some(st) = guard.as_mut() {
            for row in &picked {
                if st.session.core.forget_user_word(&row.code_key, &row.text) {
                    removed += 1;
                    st.session.ai.invalidate_cache_for_pinyin(&row.code_key);
                }
            }
            st.session.core.flush_user_dict();
        }
    }
    mark_auto_sync_dirty();
    refresh_user_words_list(hwnd);
    sync_ui_windows();
    if status != 0 {
        set_ctrl_text(status, &format!("已删除 {removed} 条用户词"));
    }
}

unsafe extern "system" fn wnd_proc_user_words(
    hwnd: isize,
    msg: u32,
    w_param: usize,
    l_param: isize,
) -> isize {
    match msg {
        WM_CREATE => {
            create_user_words_controls(hwnd);
            refresh_user_words_list(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint_user_words(hwnd);
            0
        }
        WM_DRAWITEM => {
            if l_param != 0 {
                let dis = &*(l_param as *const DRAWITEMSTRUCT);
                if dis.ctl_id as isize == ID_LIST_USER_WORDS {
                    draw_user_word_list_item(dis);
                } else {
                    settings_draw_item(dis);
                }
            }
            1
        }
        WM_CTLCOLORSTATIC => {
            SetBkColor(w_param as isize, C_CARD());
            SetTextColor(w_param as isize, C_TEXT2());
            sres().br_white
        }
        WM_CTLCOLOREDIT => {
            SetBkColor(w_param as isize, C_CARD());
            SetTextColor(w_param as isize, C_TEXT());
            sres().br_white
        }
        WM_CTLCOLORLISTBOX => {
            SetBkColor(w_param as isize, C_CARD());
            SetTextColor(w_param as isize, C_TEXT());
            sres().br_white
        }
        WM_COMMAND => {
            let id = (w_param & 0xFFFF) as isize;
            let notify = (w_param >> 16) & 0xFFFF;
            if id == ID_BTN_USER_WORD_CLOSE {
                if notify == BN_CLICKED || notify == BN_DOUBLECLICKED {
                    DestroyWindow(hwnd);
                }
                return 0;
            }
            if id == ID_BTN_USER_WORD_ADD {
                if notify == BN_CLICKED || notify == BN_DOUBLECLICKED {
                    add_user_word_from_controls(hwnd);
                }
                return 0;
            }
            if id == ID_BTN_USER_WORD_DELETE {
                if notify == BN_CLICKED || notify == BN_DOUBLECLICKED {
                    delete_selected_user_words(hwnd);
                }
                return 0;
            }
            if id == ID_EDT_USER_WORD_SEARCH && notify == EN_CHANGE {
                refresh_user_words_list(hwnd);
                let status = GetDlgItem(hwnd, ID_STATIC_USER_WORD_STATUS as i32);
                if status != 0 {
                    set_ctrl_text(status, "");
                }
                return 0;
            }
            0
        }
        WM_KEYDOWN => {
            // 在编码 / 词条框里按回车直接提交，省得来回点「添加」
            const VK_RETURN: usize = 0x0D;
            if w_param == VK_RETURN {
                let focus = GetFocus();
                if focus == GetDlgItem(hwnd, ID_EDT_USER_WORD_CODE as i32)
                    || focus == GetDlgItem(hwnd, ID_EDT_USER_WORD_TEXT as i32)
                {
                    add_user_word_from_controls(hwnd);
                    return 0;
                }
            }
            DefWindowProcW(hwnd, msg, w_param, l_param)
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            USER_WORDS_HWND.store(0, Ordering::Relaxed);
            if let Ok(mut g) = USER_WORDS_VIEW.lock() {
                g.clear();
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

/// 打开（或激活已有的）用户词管理窗口
unsafe fn open_user_words_window(owner: isize) {
    let existing = USER_WORDS_HWND.load(Ordering::Relaxed);
    if existing != 0 && IsWindow(existing) != 0 {
        refresh_user_words_list(existing);
        ShowWindow(existing, SW_SHOW);
        BringWindowToTop(existing);
        SetForegroundWindow(existing);
        return;
    }
    let class = to_wide("RustAiGlobalImeUserWordsV1");
    let style = WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let mut wr = RECT {
        left: 0,
        top: 0,
        right: sc_settings(USER_WORDS_W),
        bottom: sc_settings(USER_WORDS_H),
    };
    AdjustWindowRectEx(&mut wr, style, 0, WS_EX_APPWINDOW);
    let (ow, oh) = (wr.right - wr.left, wr.bottom - wr.top);
    // 以设置窗为中心
    let mut rc_owner = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let (mut px, mut py) = (0, 0);
    if owner != 0 && GetWindowRect(owner, &mut rc_owner) != 0 {
        px = rc_owner.left + (rc_owner.right - rc_owner.left - ow) / 2;
        py = rc_owner.top + (rc_owner.bottom - rc_owner.top - oh) / 2;
    } else if let Some((pw, ph)) = primary_physical_size() {
        px = (pw - ow) / 2;
        py = (ph - oh) / 2;
    }
    let prev_dpi_ctx = set_thread_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let hwnd = CreateWindowExW(
        WS_EX_APPWINDOW,
        class.as_ptr(),
        to_wide("用户词管理").as_ptr(),
        style,
        px.max(0),
        py.max(0),
        ow,
        oh,
        owner,
        0,
        GetModuleHandleW(null()),
        null(),
    );
    if prev_dpi_ctx != 0 {
        set_thread_dpi_context(prev_dpi_ctx);
    }
    if hwnd != 0 {
        USER_WORDS_HWND.store(hwnd, Ordering::Relaxed);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let is_self_test = args.iter().any(|a| a == "--self-test");

    // 单实例保护：在加载 57 万词库之前立即检查命名互斥量，彻底杜绝多进程与双状态栏重叠
    if !is_self_test {
        unsafe {
            let default_desk = to_wide("Default");
            let h_desk = OpenDesktopW(default_desk.as_ptr(), 0, 0, 0x01FF);
            if h_desk != 0 {
                SetThreadDesktop(h_desk);
            }

            let mutex_name = to_wide("Local\\RustAiPinyinImeGlobalServerSingletonMutex_v1");
            let mut h_mutex = CreateMutexW(null(), 1, mutex_name.as_ptr());
            if h_mutex != 0 && GetLastError() == 183 /* ERROR_ALREADY_EXISTS */ {
                if args.iter().any(|a| a == "--restart") {
                    CloseHandle(h_mutex);
                    let _ = send_tsf_ipc(&TsfIpcRequest {
                        op: "quit".to_string(),
                        vk: 0,
                        shift: false,
                        ctrl: false,
                        alt: false,
                        caret_x: 0,
                        caret_y: 0,
                        exe_name: String::new(),
                        pid: std::process::id(),
                        text_before: String::new(),
                        selected_text: String::new(),
                        text_after: String::new(),
                    });
                    for _ in 0..30 {
                        std::thread::sleep(Duration::from_millis(50));
                        h_mutex = CreateMutexW(null(), 1, mutex_name.as_ptr());
                        if h_mutex != 0 && GetLastError() != 183 {
                            break;
                        }
                        if h_mutex != 0 {
                            CloseHandle(h_mutex);
                        }
                    }
                } else {
                    if args.iter().any(|a| a == "--open-settings") {
                        let _ = send_tsf_ipc(&TsfIpcRequest {
                            op: "open_settings".to_string(),
                            vk: 0,
                            shift: false,
                            ctrl: false,
                            alt: false,
                            caret_x: 0,
                            caret_y: 0,
                            exe_name: String::new(),
                            selected_text: String::new(),
                            text_after: String::new(),
                            pid: std::process::id(),
                            text_before: String::new(),
                        });
                        let cls = to_wide("RustAiGlobalImeStatusPillV1");
                        let hwnd_existing = FindWindowW(cls.as_ptr(), null());
                        if hwnd_existing != 0 {
                            PostMessageW(hwnd_existing, WM_APP_OPEN_SETTINGS, 0, 0);
                        }
                    }
                    return Ok(());
                }
            }
        }
    }

    // 词库查找根目录：可执行文件所在目录（`load_or_build_default` 还会依次尝试其上级目录、当前工作目录与 %LOCALAPPDATA%\RustAiPinyinIME）
    let fallback_root = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    let lexicon = CompiledLexicon::load_or_build_default(&fallback_root)?;
    let entry_count = lexicon.entry_count();
    LEXICON_ENTRY_COUNT.store(entry_count, Ordering::Relaxed);
    let mut persistent_cfg = ImePersistentConfig::load_or_default();
    // 候选栏外观（字体、行高、不透明度、预编辑显示）在绘制前就要就位
    set_cand_appearance(&persistent_cfg.candidate_appearance);
    // Nova 整句生成器按配置显式安装；配置关闭或词库/服务异常时静默回退到原有路径。
    let nova_generator = if persistent_cfg.local_model_mode == LocalModelMode::NovaGpt2 {
        let tier = ManagedLocalLlm::nova_tier_for_config(&persistent_cfg.nova_config)
            .unwrap_or(NovaModelTier::Gpt2V1);
        let _ = ManagedLocalLlm::apply_nova_tier_config(&mut persistent_cfg.nova_config, tier);
        build_nova_generator(&persistent_cfg.nova_config, &lexicon).ok()
    } else {
        None
    };
    let mut core = ImeCoreEngine::new(lexicon.clone());
    core.fuzzy_config = persistent_cfg.fuzzy_config.clone();
    core.set_shuangpin(persistent_cfg.shuangpin);
    let ai = DualModeAiOrchestrator::new(persistent_cfg.ai_config.clone(), AiPolicy::desktop());
    if !is_self_test {
        // 仅真实运行的全局服务读写个人记忆词库，并在已配置内置本地模型时自动拉起后台推理引擎
        core.enable_persistence(ime_core::UserDict::default_storage_path());
        if nova_inproc_active() {
            // 进程内 Nova 已加载，不需要 llama-server；避免多占一份 KV/权重内存。
        } else if persistent_cfg.nova_config.enabled {
            ManagedLocalLlm::auto_start_nova_if_configured(&persistent_cfg.nova_config);
        } else {
            ManagedLocalLlm::auto_start_if_configured(
                &persistent_cfg.ai_config.api_base,
                &persistent_cfg.ai_config.model,
                persistent_cfg.ai_config.enabled,
            );
        }
    }
    let mut session = TsfKeySession::new(core, ai);
    // 全局版关闭演示用的 Ghost Text 续写，避免在真实应用里劫持 Tab 键（表单切换、代码缩进等）
    session.ghost_text_enabled = false;
    // 启动时必须把持久化配置同步进会话（尤其 local_model_mode）：只装 Nova 生成器而不设模式，
    // 会话会停在默认 Off，Nova 整句被当成补充候选排在词库后面，首屏显示错的首选。
    session.apply_persistent_config(&persistent_cfg);
    session.set_nova_generator(nova_generator);

    if is_self_test {
        println!("=== [ime-global-service Self-Test] ===");
        println!("  - 全局词库加载词条数: {}", entry_count);
        assert!(entry_count > 500_000);
        return Ok(());
    }

    unsafe {
        let default_desk = to_wide("Default");
        let h_desk = OpenDesktopW(default_desk.as_ptr(), 0, 0, 0x01FF);
        if h_desk != 0 {
            SetThreadDesktop(h_desk);
        }

        let tsf_registered = is_tsf_com_registered();
        TSF_MODE_ACTIVE.store(tsf_registered, Ordering::Relaxed);
        if let Ok(appdata) = std::env::var("LOCALAPPDATA") {
            let dir = PathBuf::from(appdata).join("RustAiPinyinIME");
            let _ = std::fs::create_dir_all(&dir);
            ensure_appcontainer_dir_acl(&dir);
            let _ = ensure_ime_ico_file(&dir);
        }
        if tsf_registered && args.iter().any(|a| a == "--activate-tsf") {
            let _ = activate_tsf_profile_for_current_user();
        }
        if tsf_registered {
            detect_initial_tip_active();
        }

        let init_status_w = current_status_width();
        let screen_w = GetSystemMetrics(SM_CXSCREEN).max(1280);
        let screen_h = GetSystemMetrics(SM_CYSCREEN).max(800);
        let wa = get_work_area();
        let (raw_status_x, raw_status_y) = persistent_cfg
            .status_bar_pos
            .unwrap_or((wa.right - init_status_w - 20, wa.bottom - STATUS_H - 12));
        let init_status_pos = clamp_to_work_area(
            raw_status_x,
            raw_status_y,
            init_status_w,
            STATUS_H,
        );
        let init_cand_pos = clamp_to_work_area(
            (screen_w - CAND_W) / 2,
            wa.bottom - CAND_H - 64,
            CAND_W,
            CAND_H,
        );

        *GLOBAL_STATE.lock().unwrap() = Some(GlobalImeState {
            session,
            lexicon,
            persistent_cfg,
            chinese_punct_mode: true,
            shift_tap_armed: false,
            tsf_mode_active: tsf_registered,
            eaten_vks: [false; 256],
            hwnd_cand: 0,
            hwnd_status: 0,
            hwnd_settings: 0,
            settings_ctrls: SettingsControls::default(),
            cand_hover: CandHitZone::None,
            nova_alt_menu: None,
            status_hover: StatusHitZone::None,
            cand_pos: init_cand_pos,
            cand_upward: false,
            last_caret: None,
            status_pos: init_status_pos,
            dragging_status: None,
            status_drag_moved: false,
            dragging_cand: None,
            last_fg_exe: String::new(),
            pending_tsf_commits: Vec::new(),
            punct_context: SmartPunctuationContext::new(),
            paired_stack: PairedPunctuationStack::default(),
            last_seen_mouse_click_ms: 0,
        });

        let h_instance = GetModuleHandleW(null());
        let h_cursor = LoadCursorW(0, 32512 as *const u16);
        let h_icon_big = load_ime_hicon(GetSystemMetrics(11 /* SM_CXICON */).max(32));
        let h_icon_sm = load_ime_hicon(GetSystemMetrics(49 /* SM_CXSMICON */).max(16));

        let cand_class = to_wide("RustAiGlobalImeCandOverlayV1");
        let wc_cand = WNDCLASSEXW {
            cb_size: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 3,
            lpfn_wnd_proc: wnd_proc_cand,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance,
            h_icon: h_icon_big,
            h_cursor,
            hbr_background: CreateSolidBrush(UI_BG()),
            lpsz_menu_name: null(),
            lpsz_class_name: cand_class.as_ptr(),
            h_icon_sm,
        };
        RegisterClassExW(&wc_cand);

        let status_class = to_wide("RustAiGlobalImeStatusPillV1");
        let wc_status = WNDCLASSEXW {
            cb_size: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 3,
            lpfn_wnd_proc: wnd_proc_status,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance,
            h_icon: h_icon_big,
            h_cursor,
            hbr_background: CreateSolidBrush(UI_BG()),
            lpsz_menu_name: null(),
            lpsz_class_name: status_class.as_ptr(),
            h_icon_sm,
        };
        RegisterClassExW(&wc_status);

        let settings_class = to_wide("RustAiGlobalImeSettingsWinV1");
        let wc_settings = WNDCLASSEXW {
            cb_size: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 3,
            lpfn_wnd_proc: wnd_proc_settings,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance,
            h_icon: h_icon_big,
            h_cursor,
            hbr_background: CreateSolidBrush(C_BG()),
            lpsz_menu_name: null(),
            lpsz_class_name: settings_class.as_ptr(),
            h_icon_sm,
        };
        RegisterClassExW(&wc_settings);

        let settings_content_class = to_wide("RustAiGlobalImeSettingsContentV1");
        let wc_settings_content = WNDCLASSEXW {
            cb_size: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 3,
            lpfn_wnd_proc: wnd_proc_settings_content,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance,
            h_icon: 0,
            h_cursor,
            hbr_background: 0,
            lpsz_menu_name: null(),
            lpsz_class_name: settings_content_class.as_ptr(),
            h_icon_sm: 0,
        };
        RegisterClassExW(&wc_settings_content);

        let editor_class = to_wide("RustAiGlobalImeNovaEditorV1");
        let wc_editor = WNDCLASSEXW {
            cb_size: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 3,
            lpfn_wnd_proc: wnd_proc_nova_editor,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance,
            h_icon: h_icon_big,
            h_cursor,
            hbr_background: CreateSolidBrush(C_BG()),
            lpsz_menu_name: null(),
            lpsz_class_name: editor_class.as_ptr(),
            h_icon_sm,
        };
        RegisterClassExW(&wc_editor);

        let user_words_class = to_wide("RustAiGlobalImeUserWordsV1");
        let wc_user_words = WNDCLASSEXW {
            cb_size: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 3,
            lpfn_wnd_proc: wnd_proc_user_words,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance,
            h_icon: h_icon_big,
            h_cursor,
            hbr_background: CreateSolidBrush(C_BG()),
            lpsz_menu_name: null(),
            lpsz_class_name: user_words_class.as_ptr(),
            h_icon_sm,
        };
        RegisterClassExW(&wc_user_words);

        let panel_class = to_wide("RustAiGlobalImeClipPanelV1");
        let wc_panel = WNDCLASSEXW {
            cb_size: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 3,
            lpfn_wnd_proc: wnd_proc_clip_panel,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance,
            h_icon: h_icon_big,
            h_cursor,
            hbr_background: CreateSolidBrush(C_BG()),
            lpsz_menu_name: null(),
            lpsz_class_name: panel_class.as_ptr(),
            h_icon_sm,
        };
        RegisterClassExW(&wc_panel);

        // 候选窗按物理像素渲染：先把线程切到 PER_MONITOR_AWARE_V2 再读 DPI、再创建窗口，
        // 窗口的 DPI 感知在创建那一刻定下来；建完立刻切回未感知上下文，状态栏逻辑不变。
        // 否则 200% 缩放下整句面板的 1x 分层位图会被系统最近邻放大 2 倍，文字发虚带锯齿。
        // 必须先切上下文再读 DPI：进程清单是 DPI_UNAWARE，未切换时 GetDpiForSystem()
        // 固定返回 96，会让候选窗按 100% 绘制，而剪贴板/常用语面板按 150%/200% 绘制，
        // 于是面板里输入框的候选栏字号、行距、锚点全部错位（看起来像 DPI 乱了）。
        let prev_cand_dpi_ctx = set_thread_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let cand_dpi = get_dpi_for_system();
        CAND_DPI.store(cand_dpi as usize, Ordering::Relaxed);
        let init_cand_phys_pos = cand_logical_to_physical(init_cand_pos.0, init_cand_pos.1);
        let init_cand_scale = cand_scale();
        let hwnd_cand = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            cand_class.as_ptr(),
            to_wide("RustAI拼音候选窗").as_ptr(),
            WS_POPUP,
            init_cand_phys_pos.0,
            init_cand_phys_pos.1,
            cand_ui::px(CAND_W, init_cand_scale),
            cand_ui::px(CAND_H, init_cand_scale),
            0,
            0,
            h_instance,
            null(),
        );
        if prev_cand_dpi_ctx != 0 {
            set_thread_dpi_context(prev_cand_dpi_ctx);
        }
        enable_win11_round_corners(hwnd_cand);

        let hwnd_status = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            status_class.as_ptr(),
            to_wide("RustAI拼音状态栏").as_ptr(),
            WS_POPUP,
            init_status_pos.0,
            init_status_pos.1,
            init_status_w,
            STATUS_H,
            0,
            0,
            h_instance,
            null(),
        );
        enable_win11_round_corners(hwnd_status);
        let _ = AddClipboardFormatListener(hwnd_status);
        let _ = ChangeWindowMessageFilterEx(
            hwnd_status,
            WM_APP_TSF_TIP_STATE,
            1, /* MSGFLT_ALLOW */
            std::ptr::null_mut(),
        );
        let _ = ChangeWindowMessageFilterEx(
            hwnd_status,
            WM_APP_TSF_SHIFT_ARMED,
            1, /* MSGFLT_ALLOW */
            std::ptr::null_mut(),
        );
        // AppContainer 宿主（开始菜单/搜索框）切换输入框时也要能通知服务取消组合。
        let _ = ChangeWindowMessageFilterEx(
            hwnd_status,
            WM_APP_TSF_CANCEL_COMPOSITION,
            1, /* MSGFLT_ALLOW */
            std::ptr::null_mut(),
        );
        // AppContainer 宿主（SearchHost/StartMenuExperienceHost）内的 TSF DLL
        // 是低完整性级别，注册进程内候选窗的窗口消息必须显式放行，否则被 UIPI 丢弃。
        let _ = ChangeWindowMessageFilterEx(
            hwnd_cand,
            WM_APP_TSF_OVERLAY_REGISTER,
            1, /* MSGFLT_ALLOW */
            std::ptr::null_mut(),
        );
        let _ = ChangeWindowMessageFilterEx(
            hwnd_cand,
            WM_APP_TSF_UI_VERSION,
            1, /* MSGFLT_ALLOW */
            std::ptr::null_mut(),
        );
        let _ = ChangeWindowMessageFilterEx(
            hwnd_cand,
            WM_APP_TSF_OVERLAY_ANCHOR,
            1, /* MSGFLT_ALLOW */
            std::ptr::null_mut(),
        );

        let settings_style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        // 设置窗单独按物理像素渲染：先把线程切到 PER_MONITOR_AWARE_V2 再创建窗口，
        // 窗口的 DPI 感知在创建那一刻定下来，候选框与状态栏不受影响；建完立刻切回去。
        let prev_dpi_ctx = set_thread_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let set_dpi = get_dpi_for_system();
        SETTINGS_DPI.store(set_dpi as usize, Ordering::Relaxed);
        let mut wr = RECT {
            left: 0,
            top: 0,
            right: sc_settings(SET_CW),
            bottom: sc_settings(SET_CH),
        };
        AdjustWindowRectEx(&mut wr, settings_style, 0, WS_EX_APPWINDOW);
        let (set_ow, set_oh) = (wr.right - wr.left, wr.bottom - wr.top);
        // 居中要用物理分辨率：这个进程未感知 DPI，GetSystemMetrics 给的是虚拟化后的尺寸
        let (phys_w, phys_h) = primary_physical_size().unwrap_or((screen_w, screen_h));
        let hwnd_settings = CreateWindowExW(
            WS_EX_APPWINDOW,
            settings_class.as_ptr(),
            to_wide("Rust AI 拼音输入法 · 设置").as_ptr(),
            settings_style,
            (phys_w - set_ow) / 2,
            (phys_h - set_oh) / 2,
            set_ow,
            set_oh,
            0,
            0,
            h_instance,
            null(),
        );
        if prev_dpi_ctx != 0 {
            set_thread_dpi_context(prev_dpi_ctx);
        }
        apply_dwm_dark_mode(hwnd_settings);
        if h_icon_big != 0 {
            SendMessageW(hwnd_settings, WM_SETICON, 1, h_icon_big);
        }
        if h_icon_sm != 0 {
            SendMessageW(hwnd_settings, WM_SETICON, 0, h_icon_sm);
        }

        // 剪贴板 / 常用语面板：按物理像素渲染（与设置窗同一套 DPI 缩放）
        let prev_panel_ctx = set_thread_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hwnd_clip_panel = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            panel_class.as_ptr(),
            to_wide("剪贴板与常用语").as_ptr(),
            WS_POPUP | WS_CLIPCHILDREN,
            sc_settings(120),
            sc_settings(120),
            sc_settings(PANEL_W),
            sc_settings(PANEL_H),
            0,
            0,
            h_instance,
            null(),
        );
        if prev_panel_ctx != 0 {
            set_thread_dpi_context(prev_panel_ctx);
        }
        enable_win11_round_corners(hwnd_clip_panel);
        PANEL_HWND.store(hwnd_clip_panel, Ordering::Relaxed);

        if let Ok(mut guard) = GLOBAL_STATE.lock() {
            if let Some(st) = guard.as_mut() {
                st.hwnd_cand = hwnd_cand;
                st.hwnd_status = hwnd_status;
                st.hwnd_settings = hwnd_settings;
                st.session.ai.set_async_notify_callback(Arc::new(move || {
                    PostMessageW(hwnd_cand, WM_APP_AI_READY, 0, 0);
                }));
                // Nova 整句生成同样异步完成；复用 WM_APP_AI_READY 触发候选窗重算。
                let hwnd_nova = hwnd_cand;
                st.session.set_nova_notify_callback(Arc::new(move || {
                    PostMessageW(hwnd_nova, WM_APP_AI_READY, 0, 0);
                }));
            }
        }

        update_status_bar_visibility(hwnd_status);
        arm_status_autohide(hwnd_status, init_status_pos);
        SetTimer(hwnd_status, STATUS_VIS_TIMER_ID, 250, null());
        SetTimer(hwnd_status, AUTO_SYNC_TIMER_ID, AUTO_SYNC_TICK_MS, null());
        spawn_tsf_ipc_server(hwnd_cand);
        if args.iter().any(|a| a == "--open-settings") {
            show_settings_window();
        }

        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, low_level_keyboard_proc, h_instance, 0);
        let mouse_hook = SetWindowsHookExW(14 /* WH_MOUSE_LL */, low_level_mouse_proc, h_instance, 0);
        LL_HOOKS_INSTALLED.store(hook != 0 && mouse_hook != 0, Ordering::Relaxed);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            // 整句样式编辑器（独立顶层窗）也要支持 Tab 切换焦点、Esc 关闭
            let editor_hwnd = NOVA_EDITOR_HWND.load(Ordering::Relaxed);
            if editor_hwnd != 0
                && IsWindowVisible(editor_hwnd) != 0
                && IsDialogMessageW(editor_hwnd, &mut msg) != 0
            {
                continue;
            }
            // 设置窗内容区滚轮：无论光标停在页内容、子控件还是底栏上，都统一滚动内容区
            if msg.message == 0x020A /* WM_MOUSEWHEEL */ {
                let content_hwnd = SETTINGS_CONTENT_HWND.load(Ordering::Relaxed);
                if content_hwnd != 0 && IsWindow(content_hwnd) != 0 {
                    let settings_hwnd = GetParent(content_hwnd);
                    if msg.hwnd == settings_hwnd || IsChild(settings_hwnd, msg.hwnd) != 0 {
                        let delta = (((msg.w_param >> 16) & 0xFFFF) as i16) as i32;
                        if delta != 0 {
                            let notches = if delta.abs() >= 120 {
                                delta / 120
                            } else if delta > 0 {
                                1
                            } else {
                                -1
                            };
                            settings_scroll_by(-notches * 48);
                            continue;
                        }
                    }
                }
            }
            // 让设置窗口支持 Tab 切换焦点、Esc 关闭等标准对话框键盘行为
            if hwnd_settings != 0 && IsDialogMessageW(hwnd_settings, &mut msg) != 0 {
                continue;
            }
            // 常用语内联编辑：Enter 保存 / Esc 取消 / Tab 切换输入框。
            // 只在面板本身是前台窗口时处理，且输入法组合期间这些键会被输入法先行消费。
            let panel_hwnd = PANEL_HWND.load(Ordering::Relaxed);
            if panel_hwnd != 0
                && IsWindowVisible(panel_hwnd) != 0
                && msg.message == WM_KEYDOWN
                && GetForegroundWindow() == panel_hwnd
                && PANEL_STATE
                    .lock()
                    .ok()
                    .map(|st| st.editing.is_some())
                    .unwrap_or(false)
            {
                match msg.w_param as u32 {
                    0x1B /* VK_ESCAPE */ => {
                        panel_cancel_phrase_edit();
                        continue;
                    }
                    0x0D /* VK_RETURN */ => {
                        panel_save_phrase_edit();
                        continue;
                    }
                    0x09 /* VK_TAB */ => {
                        panel_focus_next_edit_field();
                        continue;
                    }
                    _ => {}
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if hook != 0 {
            UnhookWindowsHookEx(hook);
        }
        if mouse_hook != 0 {
            UnhookWindowsHookEx(mouse_hook);
        }
        if ManagedLocalLlm::is_server_running() {
            ManagedLocalLlm::stop_server();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        is_sentinel_caret_point, overlay_page_flags, panel_hit_at, CandidateWindowViewModel,
        PanelHit, PanelState, PhraseEditState, PANEL_FOOTER_H, PANEL_H, PANEL_W,
    };

    /// 回归：成对符号自动补全后注入 VK_LEFT/VK_RIGHT 居中或跨过右半时，
    /// 必须先把用户仍按着的 Shift（等修饰键）松开，注入完再按回，
    /// 否则宿主会把方向键识别成 Shift+←，把刚补出的右半符号选中。
    #[test]
    fn vk_tap_releases_held_modifiers_around_arrow() {
        use super::build_vk_tap_inputs;
        const KEYUP: u32 = 0x0002;
        let vk_left = 0x25;
        let lshift = 0xA0;
        let rshift = 0xA1;

        // 没按修饰键：只有方向键 down/up 两个事件
        let plain = build_vk_tap_inputs(vk_left, &[]);
        assert_eq!(plain.len(), 2);
        assert_eq!((plain[0].w_vk, plain[0].dw_flags), (vk_left, 0));
        assert_eq!((plain[1].w_vk, plain[1].dw_flags), (vk_left, KEYUP));

        // 按住 Shift：松开 Shift → VK_LEFT down → VK_LEFT up → 按回 Shift
        let with_shift = build_vk_tap_inputs(vk_left, &[lshift, rshift]);
        let seq: Vec<(u16, bool)> = with_shift
            .iter()
            .map(|i| (i.w_vk, i.dw_flags & KEYUP != 0))
            .collect();
        assert_eq!(
            seq,
            vec![
                (lshift, true),
                (rshift, true),
                (vk_left, false),
                (vk_left, true),
                (rshift, false),
                (lshift, false),
            ]
        );
    }

    /// 回归：常用语新增/修改改为面板内联表单后，编辑态只响应底栏「保存 / 取消」，
    /// 页签与列表区域不再命中（避免误触把正在输入的内容弄丢）。
    #[test]
    fn panel_hit_at_edit_mode_only_handles_save_and_cancel() {
        let footer_y = PANEL_H - PANEL_FOOTER_H;
        let editing = PanelState {
            tab: 1,
            scroll_rows: 0,
            hover: PanelHit::None,
            clipboard: Vec::new(),
            phrases: Vec::new(),
            pos: (0, 0),
            clear_armed_at: 0,
            editing: Some(PhraseEditState {
                id: None,
                prev_fg: 0,
                error: None,
                focus: 1,
            }),
        };
        assert_eq!(panel_hit_at(&editing, 40, footer_y + 20), PanelHit::SavePhrase);
        assert_eq!(
            panel_hit_at(&editing, PANEL_W - 30, footer_y + 20),
            PanelHit::CancelEdit
        );
        // 页签与列表区在编辑态不响应
        assert_eq!(panel_hit_at(&editing, 50, 20), PanelHit::None);
        assert_eq!(panel_hit_at(&editing, 100, 100), PanelHit::None);

        // 非编辑态：常用语页左下角仍是「＋ 新增」
        let listing = PanelState {
            editing: None,
            ..editing
        };
        assert_eq!(panel_hit_at(&listing, 40, footer_y + 20), PanelHit::AddPhrase);
    }

    /// 回归：双拼模式下星语整句面板顶部字母行必须跟「预编辑显示内容」设置走。
    /// 原始按键显示用户敲的键（`djvl`），拼音编码显示展开全拼（`danzhuang`）；
    /// 不能一直用 `span.code_key`（双拼下它就是全拼，导致原始按键设置失效）。
    #[test]
    fn nova_panel_letters_follow_preedit_mode_in_shuangpin() {
        use super::{nova_panel_geometry, CandidateWindowViewModel, PreeditMode, ShuangpinScheme};
        use ime_core::SegmentSpan;
        let span = |start, end, text: &str, code_key: &str| SegmentSpan::with_pinyin(
            start,
            end,
            text.to_string(),
            code_key.to_string(),
            code_key.to_string(),
        );
        let vm = CandidateWindowViewModel {
            raw_input: "djvl".to_string(),
            syllable_spans: vec![
                span(0, 2, "淡", "dan"),
                span(2, 4, "妆", "zhuang"),
            ],
            ..Default::default()
        };
        let (letters, _cursor, lens, _) =
            nova_panel_geometry(&vm, PreeditMode::RawKeys, ShuangpinScheme::Xiaohe);
        assert_eq!(letters, "djvl");
        assert_eq!(lens, vec![2, 2]);

        let (letters, _cursor, lens, _) =
            nova_panel_geometry(&vm, PreeditMode::Pinyin, ShuangpinScheme::Xiaohe);
        assert_eq!(letters, "danzhuang");
        assert_eq!(lens, vec![3, 6]);

        // 全拼模式保持原有行为：无论开关如何都显示完整拼音
        let full = CandidateWindowViewModel {
            raw_input: "danzhuang".to_string(),
            syllable_spans: vec![
                span(0, 3, "淡", "dan"),
                span(3, 9, "妆", "zhuang"),
            ],
            ..Default::default()
        };
        let (letters, _, _, _) =
            nova_panel_geometry(&full, PreeditMode::RawKeys, ShuangpinScheme::None);
        assert_eq!(letters, "danzhuang");
    }

    /// 回归：整句模式下 PC 面板翻页箭头应跟随备选页（nova_alt_page/nova_alt_pages），
    /// 否则总览/焦点备选有多页时箭头永远显示「无下一页」，用户翻不到第 2 页。
    #[test]
    fn overlay_page_flags_follow_nova_alt_pages_in_sentence_mode() {
        let vm = CandidateWindowViewModel {
            nova_alt_pages: 3,
            nova_alt_page: 0,
            page_index: 0,
            page_size: 5,
            total_candidates: 100,
            ..Default::default()
        };
        assert_eq!(overlay_page_flags(&vm), (false, true));
        let vm = CandidateWindowViewModel { nova_alt_page: 1, ..vm };
        assert_eq!(overlay_page_flags(&vm), (true, true));
        let vm = CandidateWindowViewModel { nova_alt_page: 2, ..vm };
        assert_eq!(overlay_page_flags(&vm), (true, false));

        // 经典候选（无备选页）仍按候选总页数判断
        let classic = CandidateWindowViewModel {
            page_index: 1,
            page_size: 5,
            total_candidates: 12,
            ..Default::default()
        };
        assert_eq!(overlay_page_flags(&classic), (true, true));
    }

    /// 回归：12:48 日志里 Chrome 地址栏上报 `(500,64)`，旧哨兵 `x == 500`
    /// 把它判为无效，re-resolve 到 `(457,54)`，候选栏横向漂移 43px。
    #[test]
    fn caret_sentinel_is_a_pair_not_a_single_component() {
        assert!(is_sentinel_caret_point(0, 0));
        assert!(is_sentinel_caret_point(500, 500));

        assert!(!is_sentinel_caret_point(500, 64)); // Chrome 地址栏
        assert!(!is_sentinel_caret_point(64, 500)); // 对称情况
        assert!(!is_sentinel_caret_point(500, 493)); // 底部输入框
        assert!(!is_sentinel_caret_point(0, 500));
        assert!(!is_sentinel_caret_point(500, 0));
        assert!(!is_sentinel_caret_point(834, 64)); // Chrome 地址栏另一种上报
    }
}
