//! `managed_llm`: 免安装 Ollama 的输入法内置大模型下载器与后台推理进程管理器
//!
//! 架构设计（业界最优解）：
//! 1. **为什么不直接塞进安装包，也不捆绑 800MB 的 Ollama 安装器？**
//!    - 捆绑 Ollama 会额外安装系统托盘服务与数百 MB 冗余运行时；
//!    - 将模型直接打入安装器会导致每次更新小程序都要重拷 1GB 文件。
//! 2. **最优解：「轻量安装包 + 设置内一键高速下载 GGUF 模型与 Vulkan GPU 引擎 + 随输入法自动启停」**
//!    - **推理引擎**：采用官方 `llama-server.exe` (Vulkan GPU 加速版，仅 ~37MB)，直接调用 Windows 自带的
//!      NVIDIA RTX 4070 / AMD / Intel Arc 显卡驱动 (`vulkan-1.dll`) 进行 `-ngl 99` 全层 GPU 卸载，无需安装龐大的 CUDA Toolkit！
//!    - **模型源**：直接对接国内阿里云魔搭社区（ModelScope）高速 CDN 直链，满速下载 `Qwen2.5-0.5B-Instruct` (491MB)
//!      或 `Qwen2.5-1.5B-Instruct` (1.12GB)，下载完成后由输入法静默托管在 `127.0.0.1:18434` 端口，真正开箱即用！
//! 3. **没有核对过的文件不用**：引擎和模型的大小、SHA-256 写在 `published.rs` 里，下载后先核对再解压，
//!    每次启动引擎前再核对一遍它要用的文件（见 `store.rs`）。所以第三方加速站给错文件也不会被运行。

mod published;
mod sha256;
mod store;
#[cfg(test)]
mod tests;

use published::{Published, ENGINE_CPU_ZIP, ENGINE_FILES, ENGINE_VULKAN_ZIP, QWEN_05B, QWEN_15B};
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use store::{in_chinese_text, DownloadSource, FetchError, LlmStore, System, VerifiedEngine, VerifiedModel, ENGINE_EXE};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 内置托管推理服务的专用本地端口（避免与用户自装的 11434 Ollama 或 8080 端口冲突）
pub const MANAGED_LLM_PORT: u16 = 18434;
pub const MANAGED_LLM_BASE_URL: &str = "http://127.0.0.1:18434/v1";

/// 内置一键下载模型档位
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinModelTier {
    /// 极速轻量版：Qwen2.5-0.5B-Instruct-Q4_K_M (~491 MB)，适合快速下载、核显/CPU/独显通用
    Qwen05B,
    /// 旗舰高准版：Qwen2.5-1.5B-Instruct-Q4_K_M (~1.12 GB)，适合 RTX 4070 等独显，中英代码词汇量最佳
    Qwen15B,
}

impl BuiltinModelTier {
    pub fn filename(self) -> &'static str {
        match self {
            Self::Qwen05B => "qwen2.5-0.5b-instruct-q4_k_m.gguf",
            Self::Qwen15B => "qwen2.5-1.5b-instruct-q4_k_m.gguf",
        }
    }

    pub fn model_id(self) -> &'static str {
        match self {
            Self::Qwen05B => "qwen2.5-0.5b-builtin",
            Self::Qwen15B => "qwen2.5-1.5b-builtin",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Qwen05B => "Qwen2.5-0.5B 极速内置版 (约 491MB)",
            Self::Qwen15B => "Qwen2.5-1.5B 旗舰内置版 (约 1.12GB · RTX4070 推荐)",
        }
    }

    /// 用于状态栏等窄区域的短名称
    pub fn short_name(self) -> &'static str {
        match self {
            Self::Qwen05B => "Qwen2.5-0.5B",
            Self::Qwen15B => "Qwen2.5-1.5B",
        }
    }

    pub const ALL: [BuiltinModelTier; 2] = [BuiltinModelTier::Qwen05B, BuiltinModelTier::Qwen15B];

    /// 根据模型名称（如 `qwen2.5-1.5b-builtin`）反查内置档位
    pub fn from_model_id(model: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.model_id() == model.trim())
    }

    /// 下载大小，给用户看的
    pub fn size_text(self) -> &'static str {
        match self {
            Self::Qwen05B => "491 MB",
            Self::Qwen15B => "1.12 GB",
        }
    }

    /// 官方发布的模型文件应有的大小和 SHA-256
    fn published(self) -> &'static Published {
        match self {
            Self::Qwen05B => &QWEN_05B,
            Self::Qwen15B => &QWEN_15B,
        }
    }

    /// 各个地址给的是同一个文件
    pub fn download_urls(self) -> &'static [&'static str] {
        match self {
            Self::Qwen05B => &[
                "https://modelscope.cn/models/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/master/qwen2.5-0.5b-instruct-q4_k_m.gguf",
                "https://hf-mirror.com/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/main/qwen2.5-0.5b-instruct-q4_k_m.gguf",
            ],
            Self::Qwen15B => &[
                "https://modelscope.cn/models/Qwen/Qwen2.5-1.5B-Instruct-GGUF/resolve/master/qwen2.5-1.5b-instruct-q4_k_m.gguf",
                "https://hf-mirror.com/Qwen/Qwen2.5-1.5B-Instruct-GGUF/resolve/main/qwen2.5-1.5b-instruct-q4_k_m.gguf",
            ],
        }
    }
}

/// 引擎压缩包的地址。第三方加速站排在前面（大陆直连 GitHub 很慢），给的文件不对就换下一个
const ENGINE_SOURCES: &[DownloadSource] = &[
    DownloadSource {
        url: "https://gh-proxy.org/https://github.com/ggml-org/llama.cpp/releases/download/b11803/llama-b11803-bin-win-vulkan-x64.zip",
        file: ENGINE_VULKAN_ZIP,
    },
    DownloadSource {
        url: "https://github.com/ggml-org/llama.cpp/releases/download/b11803/llama-b11803-bin-win-vulkan-x64.zip",
        file: ENGINE_VULKAN_ZIP,
    },
    DownloadSource {
        url: "https://github.com/ggml-org/llama.cpp/releases/download/b11803/llama-b11803-bin-win-cpu-x64.zip",
        file: ENGINE_CPU_ZIP,
    },
];

/// 核对、下载、启动一次只做一件：启动时的核对还没做完，用户就可能在设置里点了下载
static BUSY: Mutex<()> = Mutex::new(());

/// 自动启动时，这个档位的文件没有通过校验（按 `BuiltinModelTier as usize` 取）
static REJECTED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

pub struct ManagedLocalLlm;

impl ManagedLocalLlm {
    /// 获取内置本地模型与引擎的存储根目录 (`%LOCALAPPDATA%\RustAiPinyinIME\local_llm`)
    pub fn root_dir() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("RustAiPinyinIME").join("local_llm")
    }

    fn store() -> LlmStore {
        LlmStore::new(Self::root_dir())
    }

    /// 检查某档位内置模型与引擎的文件是否都在。只看文件在不在，不核对内容（界面绘制时会调用）
    pub fn is_tier_downloaded(tier: BuiltinModelTier) -> bool {
        let store = Self::store();
        store.has_engine() && store.model_path(tier.filename()).exists()
    }

    /// 这个档位的文件没有通过校验，没有自动启动，要用户重新下载
    pub fn needs_redownload(tier: BuiltinModelTier) -> bool {
        REJECTED[tier as usize].load(Ordering::Relaxed)
    }

    /// 检查内置推理服务端口 (`127.0.0.1:18434`) 当前是否在线
    pub fn is_server_running() -> bool {
        let addr = SocketAddr::from(([127, 0, 0, 1], MANAGED_LLM_PORT));
        TcpStream::connect_timeout(&addr, Duration::from_millis(60)).is_ok()
    }

    /// 停止由输入法托管的 `llama-server.exe` 后台进程
    pub fn stop_server() {
        #[cfg(target_os = "windows")]
        {
            let mut cmd = Command::new("taskkill");
            cmd.args(["/F", "/IM", "llama-server.exe"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW);
            let _ = cmd.status();
        }
    }

    /// 若用户之前已下载并启用了内置模型，在输入法启动时静默拉起 `llama-server.exe`。
    ///
    /// 先核对再启动，不联网。旧版本下载时没有核对过的文件也在这里核对，对得上就接着用；
    /// 对不上就不启动，由设置页提示重新下载。
    pub fn auto_start_if_configured(api_base: &str, model_name: &str, enabled: bool) {
        if !enabled || !api_base.contains("18434") {
            return;
        }
        let tier = if model_name.contains("1.5b") {
            BuiltinModelTier::Qwen15B
        } else {
            BuiltinModelTier::Qwen05B
        };
        if !Self::is_tier_downloaded(tier) {
            return;
        }
        let running = Self::is_server_running();
        if running && Self::store().engine_dir().exists() {
            return;
        }
        std::thread::spawn(move || {
            let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
            let store = Self::store();
            let ready = store
                .local_engine(ENGINE_FILES)
                .and_then(|engine| Some((engine, store.local_model(tier.filename(), tier.published())?)));
            match ready {
                Some((engine, model)) => {
                    let _ = Self::start_server(&engine, &model);
                }
                None => {
                    REJECTED[tier as usize].store(true, Ordering::Relaxed);
                    // 旧版本留下、还在运行的引擎同样没有通过校验
                    if running {
                        Self::stop_server();
                    }
                }
            }
        });
    }

    /// 一键下载（若尚未下载）并启动指定档位的内置 GGUF 模型与 Vulkan GPU 推理引擎
    pub fn download_and_start<F>(tier: BuiltinModelTier, on_progress: F) -> Result<(), String>
    where
        F: Fn(&str),
    {
        let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        fs::create_dir_all(Self::root_dir().join("models")).map_err(|e| format!("创建目录失败: {e}"))?;
        let store = Self::store();
        let system = WindowsSystem { on_progress: &on_progress };

        let engine = store.obtain_engine(ENGINE_SOURCES, ENGINE_FILES, &system)?;
        let model = store.obtain_model(
            tier.filename(),
            tier.short_name(),
            tier.published(),
            tier.download_urls(),
            &system,
        )?;
        for rejected in &REJECTED {
            rejected.store(false, Ordering::Relaxed);
        }

        on_progress(&format!("正在启动 {}（GPU 加速）…", tier.short_name()));
        Self::start_server(&engine, &model)?;
        on_progress(&format!(
            "已启用 {}，本地 AI 选词已生效。",
            tier.short_name()
        ));
        Ok(())
    }

    /// 启动引擎。两个参数只有核对通过才拿得到，所以没有核对过的程序到不了这里
    fn start_server(engine: &VerifiedEngine, model: &VerifiedModel) -> Result<(), String> {
        // 先停止旧实例，确保切换 0.5B / 1.5B 模型时加载最新权重
        Self::stop_server();
        std::thread::sleep(Duration::from_millis(200));

        let mut cmd = Command::new(engine.exe());
        // 引擎会加载工作目录里的 ggml-*.dll，工作目录也只能是核对过的那个
        cmd.current_dir(engine.dir())
            .args([
                "-m",
                &model.path().to_string_lossy(),
                "--host",
                "127.0.0.1",
                "--port",
                &MANAGED_LLM_PORT.to_string(),
                "-ngl",
                "99",
                "-c",
                "1024",
                "-np",
                "1",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        #[cfg(target_os = "windows")]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        cmd.spawn()
            .map_err(|e| format!("启动 llama-server.exe 失败: {e}"))?;

        // 等待服务端口就绪（最长 10 秒）
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if Self::is_server_running() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(180));
        }

        Err("内置推理引擎启动超时（端口 18434 未响应）".to_string())
    }
}

/// 用 Windows 自带的 `curl.exe` 下载、`tar.exe` 解压。不带 `.exe` 的名字只有在别的系统上跑测试时才用到
const CURL: &str = if cfg!(target_os = "windows") { "curl.exe" } else { "curl" };
const TAR: &str = if cfg!(target_os = "windows") { "tar.exe" } else { "tar" };

struct WindowsSystem<'a> {
    on_progress: &'a dyn Fn(&str),
}

impl System for WindowsSystem<'_> {
    fn fetch(&self, source: &DownloadSource, to: &Path, name: &str) -> Result<(), FetchError> {
        let total = source.file.bytes;
        let mut cmd = Command::new(CURL);
        // 不带 --retry：curl 8.14 带着它时，连不上、断线、404 的退出码都是 0，会被当成下好了。
        // 失败了换下一个地址就是重试
        cmd.args(["-L", "--fail", "--connect-timeout", "10", "--max-filesize"])
            .arg(total.to_string())
            .arg("-o")
            .arg(to)
            .arg(source.url)
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        #[cfg(target_os = "windows")]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| FetchError::Local(format!("无法调用系统下载器 curl.exe: {e}")))?;

        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => {
                    return Err(match status.code() {
                        Some(23) => FetchError::Local("写入下载的文件失败，请检查磁盘空间".to_string()),
                        // 超过 --max-filesize
                        Some(63) => FetchError::WrongFile,
                        _ => FetchError::Unreachable,
                    });
                }
                Ok(None) => {}
                Err(e) => {
                    let _ = child.kill();
                    return Err(FetchError::Local(format!("等待下载进程失败: {e}")));
                }
            }
            if let Ok(meta) = fs::metadata(to) {
                let received = meta.len();
                if received > total {
                    // 比官方的文件还大，一定不对。服务器事先没报长度时 --max-filesize 管不住，不能任它占满磁盘
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(FetchError::WrongFile);
                }
                let mb = |bytes: u64| bytes as f64 / 1_000_000.0;
                let percent = (received as f64 / total as f64 * 100.0).min(99.9);
                let speed = mb(received) / start.elapsed().as_secs_f64().max(0.5);
                self.report(&format!(
                    "下载{}  {percent:.0}%  ·  {:.0}/{:.0} MB  ·  {speed:.1} MB/s",
                    in_chinese_text(name).trim_end(),
                    mb(received),
                    mb(total),
                ));
            }
            std::thread::sleep(Duration::from_millis(350));
        }
    }

    fn unpack(&self, archive: &Path, dir: &Path) -> Result<(), String> {
        extract_zip_archive(archive, dir)
    }

    fn stop_server(&self) {
        ManagedLocalLlm::stop_server();
        // 等进程真正退出、放开文件
        std::thread::sleep(Duration::from_millis(200));
    }

    fn report(&self, text: &str) {
        (self.on_progress)(text);
    }
}

fn extract_zip_archive(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    // 1. 优先使用 Windows 10/11 内置极速 `tar.exe -xf` 解压
    let mut cmd = Command::new(TAR);
    cmd.args([
        "-xf",
        &zip_path.to_string_lossy(),
        "-C",
        &dest_dir.to_string_lossy(),
    ])
    .stdout(Stdio::null())
    .stderr(Stdio::null());

    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    if let Ok(status) = cmd.status() {
        if status.success() && dest_dir.join(ENGINE_EXE).exists() {
            return Ok(());
        }
    }

    // 2. 兜底使用 PowerShell Expand-Archive
    let ps_cmd = format!(
        "Expand-Archive -Path '{}' -DestinationPath '{}' -Force",
        zip_path.display(),
        dest_dir.display()
    );
    let mut ps = Command::new("powershell");
    ps.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_cmd])
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(target_os = "windows")]
    {
        ps.creation_flags(CREATE_NO_WINDOW);
    }

    let status = ps.status().map_err(|e| format!("解压失败: {e}"))?;
    if !status.success() {
        return Err("解压压缩包失败".to_string());
    }
    Ok(())
}
