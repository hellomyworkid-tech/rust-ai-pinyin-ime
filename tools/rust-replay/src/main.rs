use ime_ai::{AiPolicy, DualModeAiOrchestrator, NovaEngine, NovaGenerator};
use ime_core::{ImeCoreEngine, ShuangpinScheme};
use ime_lexicon::CompiledLexicon;
use ime_session::{ImePersistentConfig, KeySession, LocalModelMode, VirtualKey};
use ime_llm::{NovaLlmScorer, NovaTreeScorer};
use std::env;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

struct Case {
    id: String,
    sentence: String,
    code: String,
    context: String,
}

fn strip_ws(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn load_cases(path: &str, mode: &str, limit: usize) -> Vec<Case> {
    let file = File::open(path).expect("open dataset");
    let mut rows = Vec::new();
    for (i, line) in BufReader::new(file).lines().enumerate() {
        let line = line.expect("read line");
        let cols: Vec<&str> = line.split('\t').collect();
        if i == 0 {
            continue;
        }
        if cols.len() < 7 || limit > 0 && rows.len() >= limit {
            continue;
        }
        // zrm / xiaohe 都从按键列(cols[4])取；全拼从 cols[5] 取。
        let code = if mode == "pinyin" { cols[5] } else { cols[4] };
        rows.push(Case {
            id: cols[0].to_string(),
            sentence: cols[3].to_string(),
            code: strip_ws(code),
            context: cols[6].to_string(),
        });
    }
    rows
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: nova_eval_pc <tsv> <out.tsv> [zrm|xiaohe|pinyin] [on|off] [ctx|noctx] [limit]");
        std::process::exit(2);
    }
    let dataset = &args[0];
    let output = &args[1];
    let mode = args.get(2).map(|s| s.as_str()).unwrap_or("zrm");
    let ai_on = args.get(3).map(|s| s.as_str()).unwrap_or("on") != "off";
    let ctx_on = args.get(4).map(|s| s.as_str()).unwrap_or("ctx") != "noctx";
    let limit: usize = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(0);

    let cases = load_cases(dataset, mode, limit);
    let mut cfg = ImePersistentConfig::load_or_default();
    cfg.shuangpin = match mode {
        "pinyin" => ShuangpinScheme::None,
        "xiaohe" => ShuangpinScheme::Xiaohe,
        _ => ShuangpinScheme::Ziranma,
    };
    cfg.ai_config.enabled = ai_on;
    if let Ok(api_base) = env::var("NOVA_EVAL_API_BASE") {
        cfg.ai_config.api_base = api_base;
    }
    if let Ok(model) = env::var("NOVA_EVAL_MODEL") {
        cfg.ai_config.model = model;
    }
    if ai_on {
        eprintln!(
            "AI: {} / {} / enabled={}",
            cfg.ai_config.api_base, cfg.ai_config.model, cfg.ai_config.enabled
        );
    } else {
        eprintln!("AI: disabled (规则重排基线)");
    }
    eprintln!(
        "scheme={} ctx={} cases={}",
        mode,
        ctx_on,
        cases.len()
    );

    let lexicon_path = std::env::var("BENCH_LEXICON")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent().unwrap().parent().unwrap().to_path_buf();
            repo_root.join("data/compiled/merged_lexicon.bin")
        });
    let lexicon = CompiledLexicon::load_mmap(&lexicon_path).expect("load lexicon");
    let core = ImeCoreEngine::new(lexicon.clone());
    let ai = DualModeAiOrchestrator::new(cfg.ai_config.clone(), AiPolicy::desktop());
    let mut session = KeySession::new(core, ai);
    session.apply_persistent_config(&cfg);
    session.context_memory_enabled = false;
    session.emoji_candidates_enabled = false;
    session.ghost_text_enabled = false;

    let nova_enabled = env::var_os("NOVA_EVAL_NOVA").is_some();
    if nova_enabled {
        cfg.nova_config.enabled = true;
        if let Ok(base) = env::var("NOVA_EVAL_NOVA_API_BASE") {
            cfg.nova_config.api_base = base;
        }
        if let Ok(model) = env::var("NOVA_EVAL_NOVA_MODEL") {
            cfg.nova_config.model = model;
        }
        if let Ok(beam) = env::var("NOVA_EVAL_NOVA_BEAM").and_then(|s| s.parse::<usize>().map_err(|_| std::env::VarError::NotPresent)) {
            cfg.nova_config.beam_width = beam;
        }
        if env::var("NOVA_EVAL_NOVA_ENGINE").map(|v| v == "gpt2").unwrap_or(false) {
            cfg.nova_config.engine = NovaEngine::Gpt2Charmap;
            cfg.local_model_mode = LocalModelMode::NovaGpt2;
            cfg.nova_config.model = env::var("NOVA_EVAL_NOVA_MODEL")
                .unwrap_or_else(|_| "nova-1-lite".to_string());
            cfg.nova_config.model_path = env::var("NOVA_EVAL_NOVA_MODEL_PATH").unwrap_or_default();
            cfg.nova_config.charmap_path = env::var("NOVA_EVAL_NOVA_CHARMAP").unwrap_or_default();
            cfg.normalize_model_mode();
            session.apply_persistent_config(&cfg);
            session.local_model_mode = LocalModelMode::NovaGpt2;
        }
        if let Ok(prefix) = env::var("NOVA_EVAL_NOVA_PROMPT_PREFIX") {
            cfg.nova_config.prompt_prefix = prefix;
        }
        if let Ok(timeout) = env::var("NOVA_EVAL_NOVA_TIMEOUT_MS")
            .and_then(|s| s.parse::<u64>().map_err(|_| env::VarError::NotPresent))
        {
            cfg.nova_config.timeout_ms = timeout;
        }
        if let Ok(top_k) = env::var("NOVA_EVAL_NOVA_TOPK")
            .and_then(|s| s.parse::<usize>().map_err(|_| env::VarError::NotPresent))
        {
            cfg.nova_config.logprob_top_k = top_k;
        }
        let mut generator = NovaGenerator::new(cfg.nova_config.clone(), &lexicon).expect("create nova generator");
        if env::var("NOVA_EVAL_NOVA_INPROC").map(|v| v == "1").unwrap_or(false) {
            let model_path = PathBuf::from(
                env::var("NOVA_EVAL_NOVA_MODEL_PATH").expect("in-process needs NOVA_EVAL_NOVA_MODEL_PATH")
            );
            // 评测必须走产品实际后端：PC/iOS 都用 tree_lm（NovaTreeScorer），
            // 它不受 llama.cpp 的 n_seq_max(32) 限制，词库整句路径不会 seq 耗尽。
            // 旧的 NovaLlmScorer(llama.cpp) 仅作显式回退（NOVA_EVAL_NOVA_BACKEND=llama）。
            let backend = env::var("NOVA_EVAL_NOVA_BACKEND").unwrap_or_default().to_ascii_lowercase();
            let tree_scorer = if backend != "llama" {
                let threads: i32 = env::var("NOVA_EVAL_NOVA_THREADS")
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                match NovaTreeScorer::load(&model_path, threads, 4096) {
                    Ok(s) => Some(s),
                    Err(e) => {
                        eprintln!("[nova] tree_lm 加载失败: {e}");
                        None
                    }
                }
            } else {
                None
            };
            if backend == "tree" && tree_scorer.is_none() {
                panic!("tree_lm 后端加载失败（NOVA_EVAL_NOVA_BACKEND=tree）");
            }
            if let Some(scorer) = tree_scorer {
                eprintln!("INPROC Nova tree_lm scorer installed from {:?}", model_path);
                generator.set_scorer(Some(Arc::new(scorer) as Arc<dyn ime_ai::NovaScorer>));
            } else {
                let scorer = NovaLlmScorer::load_for_nova(&model_path, cfg.nova_config.beam_width)
                    .expect("load in-process Nova scorer");
                eprintln!("INPROC Nova llama.cpp scorer installed from {:?}", model_path);
                generator.set_scorer(Some(Arc::new(scorer) as Arc<dyn ime_ai::NovaScorer>));
            }
        }
        session.set_nova_generator(Some(generator));
        eprintln!(
            "Nova: {} / {} / beam={} / timeout={}ms / prefix={:?} / model_path={:?} / charmap={:?}",
            cfg.nova_config.api_base, cfg.nova_config.model, cfg.nova_config.beam_width,
            cfg.nova_config.timeout_ms, cfg.nova_config.prompt_prefix,
            cfg.nova_config.model_path, cfg.nova_config.charmap_path
        );
    }

    // PC/TSF 的真实路径：HTTP 结果写入缓存后会触发异步通知，候选窗收到通知再 refresh。
    // 评测 harness 之前只等 inprocess_result_pending()，而 HTTP 路径不参与该统计，
    // 所以虽然服务端算完了，harness 也从未重新 recompute_candidates，输出自然等于规则基线。
    let (notify_tx, notify_rx) = mpsc::channel::<()>();
    let notify_tx = Mutex::new(notify_tx);
    session.ai.set_async_notify_callback(Arc::new(move || {
        let _ = notify_tx.lock().map(|tx| tx.send(()));
    }));
    let (nova_notify_tx, nova_notify_rx) = mpsc::channel::<()>();
    if let Some(nova) = session.nova.as_ref() {
        nova.set_notify_callback(Arc::new(move || {
            let _ = nova_notify_tx.send(());
        }));
    }
    // 只在最后一键安装 Nova；中间键保持 None，避免每敲一键都发一轮束搜索。
    let mut nova_scheduler = session.nova.take();

    let nova_wait_secs = env::var("NOVA_EVAL_WAIT_SEC")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(10);
    // 逐键体感模式：模拟真实打字——每键都投递 Nova 请求，中间键按击键间隔等待，
    // 但结果按 generation 丢弃（只有末键采纳）。tree_lm 会让在途 beam 跑完以写前缀缓存，
    // 所以末键能命中缓存、只算增量。这是用户真实体感，区别于"最后一键冷启动"口径。
    // NOVA_EVAL_KEY_INTERVAL_MS 模拟击键间隔（默认 80ms）。
    let per_key = env::var("NOVA_EVAL_PER_KEY").map(|v| v == "1").unwrap_or(false);
    let key_interval_ms = env::var("NOVA_EVAL_KEY_INTERVAL_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(80);
    let mut out = BufWriter::new(File::create(output).expect("create output"));
    let mut timeouts = 0usize;
    let mut notified = 0usize;
    // 逐键体感核心指标：末键按下 → 候选就绪的增量延迟（用户真正感知的等待）。
    let mut last_key_latencies: Vec<f64> = Vec::new();
    let started = Instant::now();
    for (idx, case) in cases.iter().enumerate() {
        session.cancel_composition();
        session.ai.cancel_pending_llm_work();
        while notify_rx.try_recv().is_ok() {}
        while nova_notify_rx.try_recv().is_ok() {}
        session.set_context_before_cursor(if ctx_on { &case.context } else { "" });
        // 逐键合成仍然走完整会话路径，但只在最后一键启用异步大模型：
        // 真实输入时每敲一键都会投递候选请求（随后被下一键取消），评测只需要最后一键稳定后的首选。
        // 把中间键的 AI 请求关掉可避免对 5736 句产生约 6 万次无效 HTTP 推理。
        let chars: Vec<char> = case.code.chars().collect();
        // 逐键体感模式：每键都挂 scorer，让 nova.request 投递后台任务写前缀缓存。
        // 中间键只 sleep 击键间隔，不等待/不采纳结果（generation 会让旧结果失效）。
        let mut last_key_pressed: Option<Instant> = None;
        let mut pre_last_key: Option<String> = None;
        for (i, ch) in chars.iter().enumerate() {
            let last = i + 1 == chars.len();
            session.ai.cloud_client.config.enabled = ai_on && last;
            if per_key {
                // 全程持有 scheduler；每键 process_key 都会投递一个新的 Nova job。
                if nova_scheduler.is_some() && session.nova.is_none() {
                    session.nova = nova_scheduler.take();
                }
                if last {
                    // 末键投递前记录最后写入的 key；末键结果写入后它会变化。
                    pre_last_key = session.nova.as_ref().and_then(|n| n.last_written_key());
                    last_key_pressed = Some(Instant::now()); // 末键按下打点
                }
                session.process_key(VirtualKey::Char(*ch));
                if !last {
                    // 模拟击键间隔：让 worker 有时间把这个前缀写进缓存。
                    // 不等待结果、不 refresh——旧 job 的结果会被 generation 丢弃。
                    std::thread::sleep(Duration::from_millis(key_interval_ms));
                }
            } else {
                // 冷启动口径：只在最后一键挂 scorer。
                session.nova = if nova_enabled && last {
                    nova_scheduler.take()
                } else {
                    None
                };
                if last && nova_enabled {
                    last_key_pressed = Some(Instant::now());
                }
                session.process_key(VirtualKey::Char(*ch));
            }
        }
        // 逐键模式：末键投递后必须等「末键自己的结果」。中间帧的 notify 会累积、pending
        // 会在帧间隙短暂变 false，两者都会误判成末键就绪（取到过期缓存 →「七千五大」）。
        // 用 last_written_key 做确定性判断：末键投递瞬间记录当前 key，等它变成不同的值，
        // 即说明末键结果已写入缓存。冷启动模式无此问题，沿用 notify / !pending。
        if per_key {
            while nova_notify_rx.try_recv().is_ok() {}
        }
        let mut waited = false;
        // 结果写入缓存 → UI 唤醒的延迟（产品真实体感）。安静期只是评测为保证结果完整
        // 额外等的，不计入体感；notify 到达即相当于产品收到 WM_APP_AI_READY。
        let mut notify_ready_latency: Option<f64> = None;
        if nova_enabled {
            let deadline = Instant::now() + Duration::from_secs(nova_wait_secs);
            let mut done = false;
            let quiet_ms = 400u64;
            let mut last_activity = Instant::now();
            loop {
                if per_key {
                    // 逐键模式：worker 可能因 generation 跳过末键 notify，但末键结果一定
                    // 在「最后成功写入的缓存」里。等队列安静 quiet_ms（无新 notify、无 key
                    // 变化、pending 稳定），即认为在途 job 全部处理完，候选可取。
                    let cur = session.nova.as_ref().and_then(|n| n.last_written_key());
                    if cur.as_ref() != pre_last_key.as_ref() {
                        last_activity = Instant::now();
                        pre_last_key = cur;
                    }
                    if nova_notify_rx.try_recv().is_ok() {
                        if notify_ready_latency.is_none() {
                            if let Some(t0) = last_key_pressed {
                                notify_ready_latency = Some(t0.elapsed().as_secs_f64() * 1000.0);
                            }
                        }
                        last_activity = Instant::now();
                    }
                    if last_activity.elapsed().as_millis() >= quiet_ms as u128 {
                        done = true;
                        break;
                    }
                } else {
                    if nova_notify_rx.try_recv().is_ok() {
                        done = true;
                        break;
                    }
                    let pending = session.nova.as_ref().map(|n| n.result_pending()).unwrap_or(false);
                    if !pending {
                        done = true;
                        break;
                    }
                }
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            if done {
                waited = true;
            } else {
                timeouts += 1;
            }
        }
        if ai_on {
            match notify_rx.recv_timeout(Duration::from_secs(3)) {
                Ok(()) => {
                    waited = true;
                    notified += 1;
                }
                Err(_) => timeouts += 1,
            }
        }
        let vm = if waited {
            session.refresh_candidates_after_ai()
        } else {
            session.build_view_model()
        };
        // 末键延迟：优先用「结果写入缓存 → UI 唤醒」的 notify 时间（产品真实体感），
        // 没有 notify（被 generation 跳过）时回退到候选就绪时间。
        if let Some(ms) = notify_ready_latency {
            last_key_latencies.push(ms);
        } else if let Some(t0) = last_key_pressed {
            last_key_latencies.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        nova_scheduler = session.nova.take();
        // 与产品端 finish() 的 reset_tree_async 对齐：tree_lm 前缀节点跨句累积会让
        // flush 越来越慢、长句打分超时。评测换句时同步清树（注释明确支持"评测换句"），
        // 保证每句都从空树开始，速度口径与真实逐键输入一致。
        if let Some(nova) = nova_scheduler.as_ref() {
            nova.reset_tree();
        }
        let top = vm
            .visible_candidates
            .first()
            .map(|c| strip_ws(&c.text))
            .unwrap_or_default();
        writeln!(out, "{}\t{}", case.id, top).expect("write result");
        if (idx + 1) % 500 == 0 {
            eprintln!("{} / {}  {:.1?}", idx + 1, cases.len(), started.elapsed());
        }
    }
    out.flush().expect("flush");
    eprintln!(
        "done: {} cases in {:.1?}, ai notified {}, ai timeouts {}",
        cases.len(),
        started.elapsed(),
        notified,
        timeouts
    );
    if !last_key_latencies.is_empty() {
        let mut xs = last_key_latencies.clone();
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let p50: f64 = xs[xs.len() / 2];
        let p95: f64 = xs[(xs.len() * 95 / 100).min(xs.len() - 1)];
        let avg: f64 = xs.iter().sum::<f64>() / xs.len() as f64;
        let vmin: f64 = xs[0];
        let vmax: f64 = xs[xs.len() - 1];
        let n = xs.len();
        eprintln!(
            "last-key latency: min={:.0} p50={:.0} p95={:.0} avg={:.0} max={:.0} ms (n={})",
            vmin, p50, p95, avg, vmax, n
        );
    }
}
