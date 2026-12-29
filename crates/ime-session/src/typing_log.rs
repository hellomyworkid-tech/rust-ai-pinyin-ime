//! 打字时间线诊断日志（可选，默认关闭）。
//!
//! 设环境变量 `RUST_AI_IME_TYPING_LOG=1` 后，把一个句子的完整按键时间线写到
//! `%TEMP%\ime_typing_timeline.log`，用于定位「打完编码要等多久候选才改对」这类体感问题：
//!
//! - `KEY`     每个字母键按下（含距上一键的间隔）
//! - `CAND`    规则候选就绪（当前首选）
//! - `NOVA`    Nova 整句请求/结果（含距请求的耗时、首选是否变化）
//! - `COMMIT`  上屏（整句总时长、末键→上屏、末键→最终修正）
//!
//! 时间基准是句子第一键（monotonic Instant），跨调用共享；单进程全局状态即可，
//! 因为 PC 全局服务只有一个 KeySession。默认关闭时所有函数都是空操作，无锁无 IO。

use std::io::Write;
use std::sync::Mutex;
use std::time::Instant;

struct Sentence {
    start: Instant,
    last_key: Option<Instant>,
    /// 末键按下时刻：体感的起点（用户打完编码的瞬间）。
    last_key_pressed: Option<Instant>,
    /// 末键之后规则候选首次就绪的时刻。
    rule_after_last: Option<Instant>,
    /// 末键之后 Nova 结果把首选改成最终文字的时刻。
    nova_after_last: Option<Instant>,
    /// 末键投递 Nova 请求的时刻（用于算请求耗时）。
    nova_req_at: Option<Instant>,
    top_before_nova: String,
    keys: String,
}

impl Default for Sentence {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            last_key: None,
            last_key_pressed: None,
            rule_after_last: None,
            nova_after_last: None,
            nova_req_at: None,
            top_before_nova: String::new(),
            keys: String::new(),
        }
    }
}

static CURRENT: Mutex<Option<Sentence>> = Mutex::new(None);
/// 当前 recompute 的触发来源：按键（规则候选）或 Nova 异步结果（修正候选）。
static NOVA_PHASE: Mutex<bool> = Mutex::new(false);

/// 标记接下来一次 recompute 由 Nova 异步结果触发（候选就绪时记为「修正」）。
pub fn begin_nova_phase() {
    if let Ok(mut p) = NOVA_PHASE.lock() {
        *p = true;
    }
}

fn take_nova_phase() -> bool {
    NOVA_PHASE.lock().map(|mut p| std::mem::replace(&mut *p, false)).unwrap_or(false)
}

fn enabled() -> bool {
    // 两种开启方式（任一即可）：
    //  1. 启动服务前设环境变量 RUST_AI_IME_TYPING_LOG=1
    //  2. 运行中创建开关文件 %LOCALAPPDATA%\RustAiPinyinIME\enable_typing_log
    //     （无需重启服务，删掉文件即关闭）。path.exists() 开销极小，按键时调用可忽略。
    if std::env::var("RUST_AI_IME_TYPING_LOG")
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        return true;
    }
    std::env::var_os("LOCALAPPDATA")
        .map(|p| std::path::PathBuf::from(p).join("RustAiPinyinIME").join("enable_typing_log").exists())
        .unwrap_or(false)
}

fn write_line(line: &str) {
    if let Some(tmp) = std::env::var_os("TEMP") {
        let path = std::path::PathBuf::from(tmp).join("ime_typing_timeline.log");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(f, "{}", line);
        }
    }
}

fn ms(from: Instant, to: Instant) -> u128 {
    to.duration_since(from).as_millis()
}

/// 句子第一键：初始化句子计时。每句只调用一次（input_buffer 从空变非空）。
pub fn begin_if_needed() {
    if !enabled() {
        return;
    }
    if let Ok(mut guard) = CURRENT.lock() {
        if guard.is_none() {
            *guard = Some(Sentence::default());
        }
    }
}

/// 记录一个字母键。key 传可读键名，buffer 传当前编码。
pub fn key_pressed(key: &str, buffer: &str) {
    if !enabled() {
        return;
    }
    begin_if_needed();
    let now = Instant::now();
    if let Ok(mut guard) = CURRENT.lock() {
        if let Some(s) = guard.as_mut() {
            let since_prev = s.last_key.map(|p| ms(p, now)).unwrap_or(0);
            s.last_key = Some(now);
            // 规则候选就绪后又有新键 → 说明用户继续打字，末键标记前移。
            s.last_key_pressed = Some(now);
            s.rule_after_last = None;
            s.nova_after_last = None;
            s.nova_req_at = None;
            s.top_before_nova.clear();
            s.keys.push_str(key);
            write_line(&format!(
                "KEY     +{:>5}ms  key={:<4} gap={:>4}ms  buf={}",
                ms(s.start, now), key, since_prev, buffer
            ));
        }
    }
}

/// 候选就绪（recompute_candidates 结尾）。top 是当前首选文字。
/// 由 Nova 异步结果触发时记为「修正」，否则记为「规则候选」。
pub fn candidates_ready(top: &str) {
    let is_nova = take_nova_phase();
    if !enabled() {
        return;
    }
    if let Ok(mut guard) = CURRENT.lock() {
        if let Some(s) = guard.as_mut() {
            let now = Instant::now();
            let after_key = s.last_key_pressed.map(|p| ms(p, now)).unwrap_or(0);
            if is_nova {
                let changed = s.top_before_nova != top;
                if changed && s.nova_after_last.is_none() && s.last_key_pressed.is_some() {
                    s.nova_after_last = Some(now);
                }
                write_line(&format!(
                    "NOVA    +{:>5}ms  top={:<12} 末键→修正={:>4}ms {}",
                    ms(s.start, now), top, after_key,
                    if changed { "[首选已改]" } else { "[首选未变]" }
                ));
            } else {
                if s.last_key_pressed.is_some() && s.rule_after_last.is_none() {
                    s.rule_after_last = Some(now);
                    s.top_before_nova = top.to_string();
                }
                write_line(&format!(
                    "CAND    +{:>5}ms  top={:<12} 末键→候选={:>4}ms",
                    ms(s.start, now), top, after_key
                ));
            }
        }
    }
}

/// Nova 整句请求投递。
pub fn nova_requested() {
    if !enabled() {
        return;
    }
    if let Ok(mut guard) = CURRENT.lock() {
        if let Some(s) = guard.as_mut() {
            s.nova_req_at = Some(Instant::now());
        }
    }
}

/// 上屏：结算整句并写汇总行，然后清空句子状态。
pub fn committed(text: &str) {
    if !enabled() {
        return;
    }
    if let Ok(mut guard) = CURRENT.lock() {
        if let Some(s) = guard.take() {
            let now = Instant::now();
            let total = ms(s.start, now);
            let after_last = s.last_key_pressed.map(|p| ms(p, now)).unwrap_or(0);
            let rule_ms = s.rule_after_last.map(|p| ms(p, now)).unwrap_or(0);
            let nova_ms = s.nova_after_last.map(|p| ms(p, now)).unwrap_or(0);
            write_line(&format!(
                "COMMIT  +{:>5}ms  text={}  整句={}ms 末键→上屏={}ms 末键→规则候选={}ms 末键→Nova修正={}ms keys={}",
                total, text, total, after_last, rule_ms, nova_ms, s.keys
            ));
            write_line("----");
        }
    }
}

/// 取消/清空：丢弃当前句子计时。
pub fn cancelled() {
    if !enabled() {
        return;
    }
    if let Ok(mut guard) = CURRENT.lock() {
        if guard.take().is_some() {
            write_line("CANCEL  ----");
        }
    }
}
