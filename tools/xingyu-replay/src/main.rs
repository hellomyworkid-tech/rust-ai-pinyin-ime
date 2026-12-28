//! 星语输入法同题回放器。
//!
//! 动态加载本机星语的 `rime.dll`，把 `nova-eval.tsv` 的输入码逐键送进星语方案，
//! 取最后一键后候选菜单的第一项，输出 `id<TAB>上屏文字`，可直接交给星语官方打分器
//! `python -m nova_eval.score` 评分。
//!
//! 用法：
//!   xingyu-replay <nova-eval.tsv> <out.tsv> [选项]
//! 选项：
//!   --dll PATH         rime.dll 路径
//!   --shared DIR       共享数据目录（含 data/lua、*.schema.yaml）
//!   --user DIR         用户目录（只读复制，避免污染真实词库）
//!   --schema ID        方案 ID（默认 nova）
//!   --keys zrm|pinyin  输入码列（默认 zrm）
//!   --sep none|auto    pinyin 音节分隔（默认 none）
//!   --context-prop P   每句用 set_property(P, context) 传上文（Nova 用 nova_lm_history）
//!   --final menu|commit 取候选首选还是上屏文字（默认 menu，与星语公布的测法一致）
//!   --wait N           建会话后等待秒数（让模型加载）
//!   --limit N          只跑前 N 句（试跑用）
//!
//! 实现说明：RimeApi 是自描述结构（data_size + 函数指针表）。这里只定义到本工具
//! 需要访问的字段，顺序与 librime 的 rime_api.h 完全一致，后续字段不访问即可。
//! 用 data_size 校验 DLL 的 API 版本，避免布局错位导致崩溃。

use libloading::{Library, Symbol};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;

#[repr(C)]
struct RimeTraits {
    data_size: c_int,
    shared_data_dir: *const c_char,
    user_data_dir: *const c_char,
    distribution_name: *const c_char,
    distribution_code_name: *const c_char,
    distribution_version: *const c_char,
    app_name: *const c_char,
    modules: *const *const c_char,
    min_log_level: c_int,
    log_dir: *const c_char,
    prebuilt_data_dir: *const c_char,
    staging_dir: *const c_char,
}

#[repr(C)]
struct RimeComposition {
    length: c_int,
    cursor_pos: c_int,
    sel_start: c_int,
    sel_end: c_int,
    preedit: *mut c_char,
}

#[repr(C)]
struct RimeCandidate {
    text: *mut c_char,
    comment: *mut c_char,
    reserved: *mut c_void,
}

#[repr(C)]
struct RimeMenu {
    page_size: c_int,
    page_no: c_int,
    is_last_page: c_int,
    highlighted_candidate_index: c_int,
    num_candidates: c_int,
    candidates: *mut RimeCandidate,
    select_keys: *mut c_char,
}

#[repr(C)]
struct RimeContext {
    data_size: c_int,
    composition: RimeComposition,
    menu: RimeMenu,
    commit_text_preview: *mut c_char,
    select_labels: *mut *mut c_char,
}

type SessionId = usize;

#[repr(C)]
struct RimeApi {
    data_size: c_int,
    setup: Option<unsafe extern "C" fn(*mut RimeTraits)>,
    set_notification_handler: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
    initialize: Option<unsafe extern "C" fn(*mut RimeTraits)>,
    finalize: Option<unsafe extern "C" fn()>,
    start_maintenance: Option<unsafe extern "C" fn(c_int) -> c_int>,
    is_maintenance_mode: Option<unsafe extern "C" fn() -> c_int>,
    join_maintenance_thread: Option<unsafe extern "C" fn()>,
    deployer_initialize: Option<unsafe extern "C" fn(*mut RimeTraits)>,
    prebuild: Option<unsafe extern "C" fn() -> c_int>,
    deploy: Option<unsafe extern "C" fn() -> c_int>,
    deploy_schema: Option<unsafe extern "C" fn(*const c_char) -> c_int>,
    deploy_config_file: Option<unsafe extern "C" fn(*const c_char, *const c_char) -> c_int>,
    sync_user_data: Option<unsafe extern "C" fn() -> c_int>,
    create_session: Option<unsafe extern "C" fn() -> SessionId>,
    find_session: Option<unsafe extern "C" fn(SessionId) -> c_int>,
    destroy_session: Option<unsafe extern "C" fn(SessionId) -> c_int>,
    cleanup_stale_sessions: Option<unsafe extern "C" fn()>,
    cleanup_all_sessions: Option<unsafe extern "C" fn()>,
    process_key: Option<unsafe extern "C" fn(SessionId, c_int, c_int) -> c_int>,
    commit_composition: Option<unsafe extern "C" fn(SessionId) -> c_int>,
    clear_composition: Option<unsafe extern "C" fn(SessionId)>,
    // 下面两个用 c_void 占位：本工具不读 RimeCommit 内容，只用 get_context。
    get_commit: Option<unsafe extern "C" fn(SessionId, *mut c_void) -> c_int>,
    free_commit: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    get_context: Option<unsafe extern "C" fn(SessionId, *mut RimeContext) -> c_int>,
    free_context: Option<unsafe extern "C" fn(*mut RimeContext) -> c_int>,
    get_status: Option<unsafe extern "C" fn(SessionId, *mut c_void) -> c_int>,
    free_status: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    set_option: Option<unsafe extern "C" fn(SessionId, *const c_char, c_int)>,
    get_option: Option<unsafe extern "C" fn(SessionId, *const c_char) -> c_int>,
    set_property: Option<unsafe extern "C" fn(SessionId, *const c_char, *const c_char)>,
    get_property: Option<unsafe extern "C" fn(SessionId, *const c_char, *mut c_char, usize) -> c_int>,
    get_schema_list: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    free_schema_list: Option<unsafe extern "C" fn(*mut c_void)>,
    get_current_schema: Option<unsafe extern "C" fn(SessionId, *mut c_char, usize) -> c_int>,
    select_schema: Option<unsafe extern "C" fn(SessionId, *const c_char) -> c_int>,
}

struct Args {
    dll: String,
    shared: String,
    user: String,
    schema: String,
    keys: String,
    auto_sep: bool,
    context_prop: Option<String>,
    use_commit: bool,
    wait_secs: u64,
    key_interval_ms: u64,
    limit: i64,
    input: PathBuf,
    output: PathBuf,
}

fn usage() -> ! {
    eprintln!(
        "用法: xingyu-replay <nova-eval.tsv> <out.tsv> [--dll PATH] [--shared DIR] [--user DIR] \
[--schema ID] [--keys zrm|pinyin] [--sep none|auto] [--context-prop P] [--final menu|commit] \
[--wait N] [--key-interval N] [--limit N]"
    );
    std::process::exit(2);
}

fn parse_args() -> Args {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut a = Args {
        dll: "C:/Program Files/Nova/nova-1.0.6.99/rime.dll".into(),
        shared: "C:/Program Files/Nova/nova-1.0.6.99/data".into(),
        user: "C:/Users/ABC/AppData/Roaming/Nova".into(),
        schema: "nova".into(),
        keys: "zrm".into(),
        auto_sep: false,
        context_prop: None,
        use_commit: false,
        wait_secs: 0,
        key_interval_ms: 0,
        limit: -1,
        input: PathBuf::new(),
        output: PathBuf::new(),
    };
    let mut pos = Vec::new();
    let mut it = argv.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--dll" => a.dll = it.next().unwrap_or_else(|| usage()),
            "--shared" => a.shared = it.next().unwrap_or_else(|| usage()),
            "--user" => a.user = it.next().unwrap_or_else(|| usage()),
            "--schema" => a.schema = it.next().unwrap_or_else(|| usage()),
            "--keys" => a.keys = it.next().unwrap_or_else(|| usage()),
            "--sep" => a.auto_sep = it.next().unwrap_or_else(|| usage()) == "auto",
            "--context-prop" => a.context_prop = Some(it.next().unwrap_or_else(|| usage())),
            "--final" => a.use_commit = it.next().unwrap_or_else(|| usage()) == "commit",
            "--wait" => a.wait_secs = it.next().unwrap_or_else(|| usage()).parse().unwrap_or(0),
            "--key-interval" => a.key_interval_ms = it.next().unwrap_or_else(|| usage()).parse().unwrap_or(0),
            "--limit" => a.limit = it.next().unwrap_or_else(|| usage()).parse().unwrap_or(-1),
            other if other.starts_with("--") => usage(),
            _ => pos.push(arg),
        }
    }
    if pos.len() != 2 || (a.keys != "zrm" && a.keys != "pinyin") {
        usage();
    }
    a.input = PathBuf::from(&pos[0]);
    a.output = PathBuf::from(&pos[1]);
    a
}

fn cs(s: &str) -> CString {
    CString::new(s).expect("参数含 NUL 字节")
}

fn pinyin_keys(py: &str, auto_sep: bool) -> String {
    let mut out = String::new();
    let mut prev_was_space = false;
    for ch in py.chars() {
        if ch == ' ' {
            prev_was_space = true;
            continue;
        }
        if auto_sep && prev_was_space && !out.is_empty() && matches!(ch, 'a' | 'o' | 'e') {
            out.push('\'');
        }
        out.push(ch);
        prev_was_space = false;
    }
    out
}

fn main() {
    let args = parse_args();
    let file = File::open(&args.input).expect("打开测试集失败");
    let reader = BufReader::new(file);
    let mut lines = reader.lines();
    let header = lines.next().expect("测试集为空").expect("读表头失败");
    let cols: Vec<&str> = header.trim_end_matches(['\r', '\n']).split('\t').collect();
    let col = |name: &str| -> usize {
        cols.iter().position(|c| *c == name).unwrap_or_else(|| panic!("测试集缺少列 {name}"))
    };
    let (c_id, c_keys, c_ctx) = (col("id"), col(&args.keys), col("context"));

    let shared = cs(&args.shared);
    let user = cs(&args.user);
    let app = cs("rime.xingyu-eval");

    // rime.dll 必须在整个评测期间存活；api 是指向 DLL 内部静态结构的借用。
    let lib = unsafe { Library::new(&args.dll) }.expect("加载 rime.dll 失败");
    let get_api: Symbol<unsafe extern "C" fn() -> *mut RimeApi> =
        unsafe { lib.get(b"rime_get_api\0") }.expect("找不到 rime_get_api 符号");
    let api = unsafe { &*get_api() };
    if api.data_size < (std::mem::size_of::<RimeApi>() - std::mem::size_of::<c_int>()) as c_int {
        panic!(
            "rime.dll 的 API 版本过低：data_size={} < {}",
            api.data_size,
            std::mem::size_of::<RimeApi>() - std::mem::size_of::<c_int>()
        );
    }

    let mut traits = RimeTraits {
        data_size: (std::mem::size_of::<RimeTraits>() - std::mem::size_of::<c_int>()) as c_int,
        shared_data_dir: shared.as_ptr(),
        user_data_dir: user.as_ptr(),
        distribution_name: std::ptr::null(),
        distribution_code_name: std::ptr::null(),
        distribution_version: std::ptr::null(),
        app_name: app.as_ptr(),
        modules: std::ptr::null(),
        min_log_level: 2,
        log_dir: std::ptr::null(),
        prebuilt_data_dir: std::ptr::null(),
        staging_dir: std::ptr::null(),
    };
    unsafe {
        (api.setup.unwrap())(&mut traits);
        (api.initialize.unwrap())(&mut traits);
        if let Some(m) = api.start_maintenance {
            if m(0) != 0 {
                (api.join_maintenance_thread.unwrap())();
            }
        }
    }

    let schema = cs(&args.schema);
    let mut out = BufWriter::new(File::create(&args.output).expect("创建输出文件失败"));
    let mut row = 0i64;
    let mut waited_once = false;
    let mut last_key_latencies: Vec<f64> = Vec::new();
    // 计时排除首句前的模型加载等待（wait_secs），与 rust-replay 的口径对齐：
    // 两边都只统计"会话就绪后逐句回放"的墙钟时间，不含一次性模型装载。
    let mut started: Option<std::time::Instant> = None;
    for line in lines {
        if args.limit >= 0 && row >= args.limit {
            break;
        }
        let line = match line {
            Ok(l) => l,
            Err(_) => continue,
        };
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < cols.len() {
            continue;
        }
        row += 1;
        let keys = if args.keys == "pinyin" {
            pinyin_keys(f[c_keys], args.auto_sep)
        } else {
            f[c_keys].to_string()
        };
        let ctx = if args.context_prop.is_some() && !f[c_ctx].is_empty() {
            f[c_ctx]
        } else {
            "-"
        };
        let ctx_c = cs(ctx);

        let session = unsafe { (api.create_session.unwrap())() };
        if session == 0 || unsafe { (api.select_schema.unwrap())(session, schema.as_ptr()) } == 0 {
            eprintln!("无法建立会话或选不到方案 {}", args.schema);
            std::process::exit(1);
        }
        if !waited_once {
            waited_once = true;
            if args.wait_secs > 0 {
                std::thread::sleep(std::time::Duration::from_secs(args.wait_secs));
            }
        }
        // 从第一句会话就绪开始计时，排除前面的模型加载等待。
        if started.is_none() {
            started = Some(std::time::Instant::now());
        }
        if let Some(prop) = &args.context_prop {
            let prop_c = cs(prop);
            unsafe { (api.set_property.unwrap())(session, prop_c.as_ptr(), ctx_c.as_ptr()) };
        }
        let key_count = keys.len();
        let mut last_key_cost_ms = 0.0_f64;
        for (kidx, ch) in keys.bytes().enumerate() {
            let t_key = std::time::Instant::now();
            unsafe { (api.process_key.unwrap())(session, ch as c_int, 0) };
            if kidx + 1 == key_count {
                last_key_cost_ms = t_key.elapsed().as_secs_f64() * 1000.0;
            }
            if kidx + 1 < key_count && args.key_interval_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(args.key_interval_ms));
            }
        }
        last_key_latencies.push(last_key_cost_ms);

        let mut result = String::new();
        if args.use_commit {
            unsafe { (api.commit_composition.unwrap())(session) };
            // 本工具默认走 menu；commit 分支保留给需要上屏文本的场合。
            // RimeCommit 是 data_size + char*，这里按同布局读，避免定义多余结构。
            #[repr(C)]
            struct Commit {
                data_size: c_int,
                text: *mut c_char,
            }
            let mut cm: Commit = unsafe { std::mem::zeroed() };
            cm.data_size = (std::mem::size_of::<Commit>() - std::mem::size_of::<c_int>()) as c_int;
            if unsafe { (api.get_commit.unwrap())(session, &mut cm as *mut Commit as *mut c_void) } != 0
                && !cm.text.is_null()
            {
                result = unsafe { CStr::from_ptr(cm.text) }.to_string_lossy().into_owned();
                unsafe { (api.free_commit.unwrap())(&mut cm as *mut Commit as *mut c_void) };
            }
        } else {
            let mut ctx: RimeContext = unsafe { std::mem::zeroed() };
            ctx.data_size =
                (std::mem::size_of::<RimeContext>() - std::mem::size_of::<c_int>()) as c_int;
            if unsafe { (api.get_context.unwrap())(session, &mut ctx) } != 0
                && ctx.menu.num_candidates > 0
                && !ctx.menu.candidates.is_null()
            {
                let cand = unsafe { &*ctx.menu.candidates };
                if !cand.text.is_null() {
                    result = unsafe { CStr::from_ptr(cand.text) }.to_string_lossy().into_owned();
                }
            }
            unsafe { (api.free_context.unwrap())(&mut ctx) };
        }
        result = result.chars().filter(|c| *c != '\t' && *c != '\n').collect();
        writeln!(out, "{}\t{}", f[c_id], result).expect("写输出失败");
        unsafe { (api.destroy_session.unwrap())(session) };
    }
    out.flush().expect("刷新输出失败");
    unsafe { (api.finalize.unwrap())() };
    let elapsed = started.map(|s| s.elapsed()).unwrap_or_default();
    eprintln!(
        "done: {} cases in {:.1?}, output {}",
        row,
        elapsed,
        args.output.display()
    );
    eprintln!("星语回放完成：{row} 句，输出 {}", args.output.display());
    if !last_key_latencies.is_empty() {
        let mut xs = last_key_latencies.clone();
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let pick = |q: f64| -> f64 { xs[((xs.len() - 1) as f64 * q).round() as usize] };
        let mn: f64 = xs[0];
        let mx: f64 = xs[xs.len() - 1];
        let av: f64 = xs.iter().sum::<f64>() / xs.len() as f64;
        eprintln!(
            "last-key latency: min={:.0} p50={:.0} p95={:.0} avg={:.0} max={:.0} ms (n={})",
            mn, pick(0.5), pick(0.95), av, mx, xs.len()
        );
    }
}
