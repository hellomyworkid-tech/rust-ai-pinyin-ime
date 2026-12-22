//! 统一多套诚实基准评测工具（见整体复查与优化建议 4.9 & 5.5）：
//!
//! 始终通过真实 [`ImeEngine`] 完整链路评测，以用户实际在候选栏里看到的 `visible_candidates`
//! 为唯一准绳，分开报告：
//! - 未见过的句子（盲测全键 / 盲测九宫格 / 真实无上文 / 真实有上文 / 真实九宫格 / 句中半句）
//! - 历史用户报过的 52 个例子（实际可见候选栏 Top-1 与 Top-5，检查无正确整句消失）
//! - 项目已修过的回归集（难句全键 / 难句九宫格 / 项目回归集）
//!
//! 用法示例：
//! ```bash
//! cargo run --release -p ime-ffi --features llama --example honest_bench -- \
//!   --lexicon data/compiled/merged_lexicon.bin \
//!   --model /Users/mac/AI/ime-work/models/qwen2.5-0.5b-instruct-q4_k_m.gguf \
//!   /Users/mac/AI/ime-work/audit-2026-12-22/cases/blind_q.tsv:qwerty \
//!   /Users/mac/AI/ime-work/audit-2026-12-22/cases/blind_t.tsv:t9
//! ```

use ime_ffi::{ImeEngine, IME_KEY_CHAR};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

struct SuiteSpec {
    path: PathBuf,
    is_t9: bool,
    label: String,
}

fn parse_view(raw: &str) -> Value {
    let v: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
    if v.get("view").is_some() {
        v["view"].clone()
    } else {
        v
    }
}

fn visible_texts(view: &Value) -> Vec<String> {
    view["visible_candidates"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|c| c["text"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn run_suite(
    engine: &ImeEngine,
    rx: &mpsc::Receiver<()>,
    spec: &SuiteSpec,
    use_model: bool,
    limit: Option<usize>,
    verbose: bool,
) {
    let cfg = format!(r#"{{"t9_mode":{},"emoji":false}}"#, spec.is_t9);
    engine.configure(&cfg).expect("configure engine");

    let content = std::fs::read_to_string(&spec.path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", spec.path.display()));
    let mut total = 0usize;
    let mut top1_f1 = 0usize;
    let mut top5_f1 = 0usize;
    let mut top1_ai = 0usize;
    let mut top5_ai = 0usize;
    let mut latencies_us: Vec<u128> = Vec::new();
    let mut misses_visible: Vec<(String, String, Vec<String>)> = Vec::new();

    for (line_idx, line) in content.lines().enumerate() {
        if let Some(cap) = limit {
            if total >= cap {
                break;
            }
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 7 {
            continue;
        }
        if line_idx == 0
            && (cols[0].eq_ignore_ascii_case("id")
                || cols[4].eq_ignore_ascii_case("target")
                || cols[5].eq_ignore_ascii_case("input"))
        {
            continue;
        }
        let ctx = cols[3];
        let target = cols[4];
        let input = if spec.is_t9 { cols[6] } else { cols[5] };
        if input.is_empty()
            || !input
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'\'')
        {
            continue;
        }
        // Drain stale notifications
        while rx.try_recv().is_ok() {}
        engine.reset();
        engine.set_context(Some(ctx));

        // 逐键输入除末键外字符，末键计时（模拟真实敲完最后一键的整句解码耗时）
        let chars: Vec<char> = input.chars().collect();
        let last_idx = chars.len() - 1;
        let mut last_raw = String::new();
        for (idx, &ch) in chars.iter().enumerate() {
            if idx == last_idx {
                let t0 = Instant::now();
                last_raw = engine.key(IME_KEY_CHAR, ch as u32);
                latencies_us.push(t0.elapsed().as_micros());
            } else {
                last_raw = engine.key(IME_KEY_CHAR, ch as u32);
            }
        }
        let view_f1 = parse_view(&last_raw);
        let vis_f1 = visible_texts(&view_f1);
        let f1_hit1 = vis_f1.first().map(String::as_str) == Some(target);
        let f1_hit5 = vis_f1.iter().take(5).any(|s| s == target);
        if f1_hit1 {
            top1_f1 += 1;
        }
        if f1_hit5 {
            top5_f1 += 1;
        }

        let vis_final = if use_model {
            let deadline = Instant::now() + Duration::from_secs(10);
            while engine.ai_result_pending() && Instant::now() < deadline {
                let _ = rx.recv_timeout(Duration::from_millis(20));
            }
            let refreshed = engine.refresh_after_ai();
            visible_texts(&parse_view(&refreshed))
        } else {
            vis_f1.clone()
        };
        let ai_hit1 = vis_final.first().map(String::as_str) == Some(target);
        let ai_hit5 = vis_final.iter().take(5).any(|s| s == target);
        if verbose && !ai_hit1 {
            println!(
                "  MISS {} inp={} tgt={} f1={:?} ai={:?}",
                cols[0],
                input,
                target,
                vis_f1.iter().take(5).collect::<Vec<_>>(),
                vis_final.iter().take(5).collect::<Vec<_>>()
            );
        }
        if ai_hit1 {
            top1_ai += 1;
        }
        if ai_hit5 {
            top5_ai += 1;
        } else if misses_visible.len() < 10 {
            misses_visible.push((
                input.to_string(),
                target.to_string(),
                vis_final.into_iter().take(5).collect(),
            ));
        }
        total += 1;
    }

    latencies_us.sort_unstable();
    let p50 = latencies_us
        .get(latencies_us.len() / 2)
        .copied()
        .unwrap_or(0) as f64
        / 1000.0;
    let p95 = latencies_us
        .get(latencies_us.len().saturating_mul(95) / 100)
        .copied()
        .unwrap_or(0) as f64
        / 1000.0;

    if use_model {
        println!(
            "{:<22} n={:4} | 首帧 Top1={:4} ({:5.1}%) Top5={:4} ({:5.1}%) | AI后 Top1={:4} ({:5.1}%) Top5={:4} ({:5.1}%) | 末键 P50={:4.1}ms P95={:4.1}ms",
            spec.label,
            total,
            top1_f1,
            100.0 * top1_f1 as f64 / total.max(1) as f64,
            top5_f1,
            100.0 * top5_f1 as f64 / total.max(1) as f64,
            top1_ai,
            100.0 * top1_ai as f64 / total.max(1) as f64,
            top5_ai,
            100.0 * top5_ai as f64 / total.max(1) as f64,
            p50,
            p95,
        );
    } else {
        println!(
            "{:<22} n={:4} | 首帧 Top1={:4} ({:5.1}%) Top5={:4} ({:5.1}%) | 末键 P50={:4.1}ms P95={:4.1}ms",
            spec.label,
            total,
            top1_f1,
            100.0 * top1_f1 as f64 / total.max(1) as f64,
            top5_f1,
            100.0 * top5_f1 as f64 / total.max(1) as f64,
            p50,
            p95,
        );
    }
    if spec.label.contains("hist52") && !misses_visible.is_empty() {
        println!("  [hist52 可见 Top5 未命中示例]:");
        for (inp, tgt, got) in misses_visible {
            println!("    {inp} 期望={tgt} 实际Top5={got:?}");
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut lexicon_path = PathBuf::from("data/compiled/merged_lexicon.bin");
    let mut model_path: Option<PathBuf> = None;
    let mut disable_trigram = false;
    let mut verbose = false;
    let mut limit: Option<usize> = None;
    let mut suites: Vec<SuiteSpec> = Vec::new();

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--lexicon" => {
                i += 1;
                lexicon_path = PathBuf::from(&args[i]);
            }
            "--model" => {
                i += 1;
                model_path = Some(PathBuf::from(&args[i]));
            }
            "--no-trigram" => {
                disable_trigram = true;
            }
            "--verbose" => {
                verbose = true;
            }
            "--limit" => {
                i += 1;
                limit = args[i].parse().ok();
            }
            other => {
                let (path_str, is_t9) = if let Some(p) = other.strip_suffix(":t9") {
                    (p, true)
                } else if let Some(p) = other.strip_suffix(":qwerty") {
                    (p, false)
                } else {
                    (other, false)
                };
                let p = PathBuf::from(path_str);
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("suite");
                let label = format!("{stem}_{}", if is_t9 { "t9" } else { "qwerty" });
                suites.push(SuiteSpec { path: p, is_t9, label });
            }
        }
        i += 1;
    }

    let engine = ImeEngine::open(&lexicon_path, None).expect("open ImeEngine");
    if disable_trigram {
        engine.set_trigram_lm(None);
    }
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    engine.set_notify(Some(Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    })));

    let use_model = if let Some(ref mp) = model_path {
        engine.load_llm(mp, 4).expect("load local LLM");
        true
    } else {
        false
    };

    println!(
        "=== Honest Multi-Suite Bench (trigram={}, model={}) ===",
        !disable_trigram,
        model_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("OFF")
    );
    for spec in &suites {
        run_suite(&engine, &rx, spec, use_model, limit, verbose);
    }
}
