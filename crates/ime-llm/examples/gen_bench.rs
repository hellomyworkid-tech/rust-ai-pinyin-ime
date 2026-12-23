//! 端侧语音整理生成评测工具：直接通过仓库自己的 `ime_llm::LlmScorer::generate` 路径
//! 测量单序列生成质量、延迟与 `phys_footprint` 峰值内存（与 iOS `ime-ffi::local_llm_generate` 同一代码路径）。
//!
//! 用法：
//!   cargo run --release -p ime-llm --features llama --example gen_bench -- \
//!     --model /path/to/model.gguf [--lora /path/to/lora.gguf] [--ctx 768] [--threads 4] \
//!     --input prompts.jsonl --output out.jsonl

use ime_llm::{phys_footprint_bytes, GenerateOptions, LlmOptions, LlmScorer};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Deserialize)]
struct PromptRecord {
    id: String,
    /// 每次都一样的开头（可省略）：给了就和键盘一样留着复用，完整提示词是它接上 `prompt`
    #[serde(default)]
    prefix: Option<String>,
    prompt: String,
    /// 预计输出会大段照抄的原文（可省略）：给了就和键盘一样拿它当草稿
    #[serde(default)]
    draft: Option<String>,
    #[serde(default = "default_max_tokens")]
    max_tokens: u32,
}

fn default_max_tokens() -> u32 {
    160
}

#[derive(Debug, Serialize)]
struct OutputRecord {
    id: String,
    output: String,
    ms: f64,
    peak_mib: f64,
    error: Option<String>,
}

fn bytes_to_mib(bytes: u64) -> f64 {
    (bytes as f64) / (1024.0 * 1024.0)
}

fn parse_args() -> Result<(PathBuf, Option<PathBuf>, u32, u32, PathBuf, PathBuf), String> {
    let mut args = std::env::args().skip(1);
    let mut model: Option<PathBuf> = None;
    let mut lora: Option<PathBuf> = None;
    let mut ctx: u32 = 768;
    let mut threads: u32 = 4;
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--model" => model = args.next().map(PathBuf::from),
            "--lora" => lora = args.next().map(PathBuf::from),
            "--ctx" => {
                ctx = args
                    .next()
                    .ok_or("--ctx 需要参数")?
                    .parse::<u32>()
                    .map_err(|_| "--ctx 必须是正整数")?;
            }
            "--threads" => {
                threads = args
                    .next()
                    .ok_or("--threads 需要参数")?
                    .parse::<u32>()
                    .map_err(|_| "--threads 必须是整数")?;
            }
            "--input" => input = args.next().map(PathBuf::from),
            "--output" => output = args.next().map(PathBuf::from),
            other => return Err(format!("未知参数: {other}")),
        }
    }

    Ok((
        model.ok_or("缺少 --model")?,
        lora,
        ctx,
        threads,
        input.ok_or("缺少 --input")?,
        output.ok_or("缺少 --output")?,
    ))
}

fn main() {
    let (model_path, lora_path, ctx, threads, input_path, output_path) = match parse_args() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("参数错误: {e}");
            std::process::exit(2);
        }
    };

    let t_load = Instant::now();
    let options = LlmOptions {
        context_size: 256,
        threads,
        gpu_layers: 0,
        max_parallel: 1,
        max_outputs: 1,
        use_mmap: true,
        repack_weights: false,
        verbose: false,
    };
    let scorer = match LlmScorer::load(&model_path, options) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("加载模型失败: {e}");
            std::process::exit(1);
        }
    };
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
    let loaded_mib = bytes_to_mib(phys_footprint_bytes().unwrap_or(0));
    eprintln!(
        "[gen_bench] loaded model={} lora={:?} ctx={} threads={} load_ms={:.1} loaded_mib={:.2}",
        model_path.display(),
        lora_path.as_ref().map(|p| p.display().to_string()),
        ctx,
        threads,
        load_ms,
        loaded_mib
    );

    let in_file = File::open(&input_path).unwrap_or_else(|e| {
        eprintln!("打开输入失败 {}: {e}", input_path.display());
        std::process::exit(1);
    });
    let mut records = Vec::new();
    for (idx, line) in BufReader::new(in_file).lines().enumerate() {
        let line = line.unwrap_or_else(|e| {
            eprintln!("读取第 {} 行失败: {e}", idx + 1);
            std::process::exit(1);
        });
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rec: PromptRecord = serde_json::from_str(trimmed).unwrap_or_else(|e| {
            eprintln!("解析第 {} 行 JSON 失败: {e}", idx + 1);
            std::process::exit(1);
        });
        records.push(rec);
    }

    // 热身生成 1 次（不计入输出与统计）
    if let Some(first) = records.first() {
        let warm_opts = GenerateOptions {
            context_size: ctx,
            max_tokens: first.max_tokens.min(32),
            stop: Some("<|im_end|>".to_string()),
            lora_path: lora_path.clone(),
            lora_scale: 1.0,
            fixed_prefix: first.prefix.clone(),
            draft: first.draft.clone(),
        };
        let t_w = Instant::now();
        let warm_res = scorer.generate(&first.prompt, &warm_opts);
        eprintln!(
            "[gen_bench] warmup ms={:.1} ok={} err={:?}",
            t_w.elapsed().as_secs_f64() * 1000.0,
            warm_res.is_ok(),
            warm_res.as_ref().err().map(|e| e.to_string())
        );
    }

    let out_file = File::create(&output_path).unwrap_or_else(|e| {
        eprintln!("创建输出失败 {}: {e}", output_path.display());
        std::process::exit(1);
    });
    let mut writer = BufWriter::new(out_file);

    let mut global_peak_bytes: u64 = 0;

    for rec in &records {
        let running = Arc::new(AtomicBool::new(true));
        let peak = Arc::new(AtomicU64::new(phys_footprint_bytes().unwrap_or(0)));
        let r_flag = Arc::clone(&running);
        let p_flag = Arc::clone(&peak);
        let sampler = std::thread::spawn(move || {
            while r_flag.load(Ordering::Relaxed) {
                if let Some(cur) = phys_footprint_bytes() {
                    p_flag.fetch_max(cur, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });

        let gen_opts = GenerateOptions {
            context_size: ctx,
            max_tokens: rec.max_tokens,
            stop: Some("<|im_end|>".to_string()),
            lora_path: lora_path.clone(),
            lora_scale: 1.0,
            fixed_prefix: rec.prefix.clone(),
            draft: rec.draft.clone(),
        };
        let t0 = Instant::now();
        let res = scorer.generate(&rec.prompt, &gen_opts);
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

        running.store(false, Ordering::Relaxed);
        let _ = sampler.join();
        if let Some(cur) = phys_footprint_bytes() {
            peak.fetch_max(cur, Ordering::Relaxed);
        }
        let peak_bytes = peak.load(Ordering::Relaxed);
        if peak_bytes > global_peak_bytes {
            global_peak_bytes = peak_bytes;
        }

        let (output, error) = match res {
            Ok(text) => (text, None),
            Err(e) => (String::new(), Some(e.to_string())),
        };
        let out_rec = OutputRecord {
            id: rec.id.clone(),
            output,
            ms: (elapsed_ms * 100.0).round() / 100.0,
            peak_mib: (bytes_to_mib(peak_bytes) * 100.0).round() / 100.0,
            error,
        };
        serde_json::to_writer(&mut writer, &out_rec).expect("write json");
        writer.write_all(b"\n").expect("write newline");
    }
    writer.flush().expect("flush output");

    scorer.release_context();
    let resident_mib = bytes_to_mib(phys_footprint_bytes().unwrap_or(0));
    eprintln!(
        "[gen_bench] SUMMARY {{\"loaded_mib\":{:.2},\"max_peak_mib\":{:.2},\"resident_mib\":{:.2},\"count\":{}}}",
        loaded_mib,
        bytes_to_mib(global_peak_bytes),
        resident_mib,
        records.len()
    );
}
