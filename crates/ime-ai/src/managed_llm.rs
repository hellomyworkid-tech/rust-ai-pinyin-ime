//! `managed_llm`: 免安装 Ollama 的输入法内置大模型下载器与后台推理进程管理器
//!
//! 架构设计（业界最优解）：
//! 1. **为什么不直接塞进安装包，也不捆绑 800MB 的 Ollama 安装器？**
//!    - 捆绑 Ollama 会额外安装系统托盘服务与数百 MB 冗余运行时；
//!    - 将模型直接打入安装器会导致每次更新小程序都要重拷 1GB 文件。
//! 2. **最优解：「轻量安装包 + 设置内一键高速下载 GGUF 模型与 Vulkan GPU 引擎 + 随输入法自动启停」**
//!    - **推理引擎**：采用官方 `llama-server.exe` (Vulkan GPU 加速版，仅 ~35MB)，直接调用 Windows 自带的
//!      NVIDIA RTX 4070 / AMD / Intel Arc 显卡驱动 (`vulkan-1.dll`) 进行 `-ngl 99` 全层 GPU 卸载，无需安装龐大的 CUDA Toolkit！
//!    - **模型源**：直接对接国内阿里云魔搭社区（ModelScope）高速 CDN 直链，满速下载 `Qwen2.5-0.5B-Instruct` (398MB)
//!      或 `Qwen2.5-1.5B-Instruct` (986MB)，下载完成后由输入法静默托管在 `127.0.0.1:18434` 端口，真正开箱即用！

use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 内置托管推理服务的专用本地端口（避免与用户自装的 11434 Ollama 或 8080 端口冲突）
pub const MANAGED_LLM_PORT: u16 = 18434;
pub const MANAGED_LLM_BASE_URL: &str = "http://127.0.0.1:18434/v1";

/// 星语 GPT-2 字对齐模式：使用星语 v1 `gpt2.gguf`（内置，导入/下载时自动裁掉 llama.cpp 主线
/// 不认识的 `ent.*`/`seg.*` 附加头）或 Nova-1 Lite 插件（6 层 GPT-2），搭配星语 v1 `charmap.tsv`。
/// 这些常量保留为旧接口兼容别名（`NOVA_GPT2_MODEL_ID` 仍指 Nova-1 Lite）。
pub const NOVA_GPT2_MODEL_FILE: &str = "nova-1-lite.gguf";
pub const NOVA_GPT2_CHARMAP_FILE: &str = "nova-gpt2-v1-charmap.tsv";
pub const NOVA_GPT2_MODEL_ID: &str = "nova-1-lite";
/// `.novaplugin` 压缩包下载大小（解压出的 `model.gguf` 为 66,100,352 字节）。
const NOVA_GPT2_MODEL_BYTES: u64 = 63_328_108;
const NOVA_GPT2_PLUGIN_URL: &str =
    "https://github.com/nova-ime/nova-model/releases/download/nova-1/nova-1-lite.novaplugin";
/// 随程序内置的星语 v1 `charmap.tsv`（官方原始文件，24 KB），无需联网下载。
const NOVA_GPT2_CHARMAP_BUNDLED: &[u8] = include_bytes!("../assets/nova-gpt2-charmap.tsv");

/// 内置一键下载模型档位
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinModelTier {
    /// 极速轻量版：Qwen2.5-0.5B-Instruct-Q4_K_M (~398 MB)，适合快速下载、核显/CPU/独显通用
    Qwen05B,
    /// 旗舰高准版：Qwen2.5-1.5B-Instruct-Q4_K_M (~986 MB)，适合 RTX 4070 等独显，中英代码词汇量最佳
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
            Self::Qwen05B => "Qwen2.5-0.5B 极速内置版 (约 398MB)",
            Self::Qwen15B => "Qwen2.5-1.5B 旗舰内置版 (约 986MB · RTX4070 推荐)",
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

    pub fn expected_bytes(self) -> u64 {
        match self {
            Self::Qwen05B => 397_800_000,
            Self::Qwen15B => 986_000_000,
        }
    }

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

/// Nova 模型档位。`.novaplugin` 包里的 `model.gguf` 解压后按这些文件名放到
/// `%LOCALAPPDATA%\RustAiPinyinIME\local_llm\models\` 即可被托管服务加载。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NovaModelTier {
    /// Nova-1 内置：星语 v1 `gpt2.gguf`（12 层 GPT-2 Q8_0，约 116 MB）。导入/下载后自动裁掉
    /// llama.cpp 主线不认识的 `ent.*`/`seg.*` 附加头，与星语内置模型的字对齐重选效果一致。
    Gpt2V1,
    /// Nova-1 Lite：6 层 GPT-2，约 66 MB，字对齐实验用。
    Gpt2Lite,
    /// Nova-1 Large：Qwen3，约 304 MB，推荐先试。
    Qwen3Large,
    /// Nova-1 Ultra：Qwen3，约 925 MB。
    Qwen3Ultra,
}

impl NovaModelTier {
    pub fn filename(self) -> &'static str {
        match self {
            Self::Gpt2V1 => "nova-1-gpt2.gguf",
            Self::Gpt2Lite => "nova-1-lite.gguf",
            Self::Qwen3Large => "nova-1-large.gguf",
            Self::Qwen3Ultra => "nova-1-ultra.gguf",
        }
    }

    pub fn model_id(self) -> &'static str {
        match self {
            Self::Gpt2V1 => "nova-1-gpt2",
            Self::Gpt2Lite => "nova-1-lite",
            Self::Qwen3Large => "nova-1-large",
            Self::Qwen3Ultra => "nova-1-ultra",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Gpt2V1 => "Nova-1 内置 (GPT-2, 约 116MB)",
            Self::Gpt2Lite => "Nova-1 Lite (GPT-2, 约 66MB)",
            Self::Qwen3Large => "Nova-1 Large (Qwen3, 约 304MB)",
            Self::Qwen3Ultra => "Nova-1 Ultra (Qwen3, 约 925MB)",
        }
    }

    /// 卡片副标题用的短体积说明
    pub fn approx_size(self) -> &'static str {
        match self {
            Self::Gpt2V1 => "116MB",
            Self::Gpt2Lite => "66MB",
            Self::Qwen3Large => "304MB",
            Self::Qwen3Ultra => "925MB",
        }
    }

    /// 是否走星语 v1 的 GPT-2 字对齐路线（内置 v1 与 Lite 都是 GPT-2）。
    pub fn is_gpt2(self) -> bool {
        matches!(self, Self::Gpt2V1 | Self::Gpt2Lite)
    }

    /// 是否直接下载裸 `.gguf`（内置 v1），而不是 `.novaplugin` 插件包。
    pub fn is_direct_gguf(self) -> bool {
        matches!(self, Self::Gpt2V1)
    }

    /// 下载地址（优先国内加速镜像，失败后自动回退 GitHub 直连）。
    pub fn plugin_urls(self) -> &'static [&'static str] {
        match self {
            Self::Gpt2V1 => &[
                "https://ghfast.top/https://github.com/nova-ime/nova-model/releases/download/v1/gpt2.gguf",
                "https://github.com/nova-ime/nova-model/releases/download/v1/gpt2.gguf",
            ],
            Self::Gpt2Lite => &[
                "https://ghfast.top/https://github.com/nova-ime/nova-model/releases/download/nova-1/nova-1-lite.novaplugin",
                NOVA_GPT2_PLUGIN_URL,
            ],
            Self::Qwen3Large => &[
                "https://ghfast.top/https://github.com/nova-ime/nova-model/releases/download/nova-1/nova-1-large.novaplugin",
                "https://github.com/nova-ime/nova-model/releases/download/nova-1/nova-1-large.novaplugin",
            ],
            Self::Qwen3Ultra => &[
                "https://ghfast.top/https://github.com/nova-ime/nova-model/releases/download/nova-1/nova-1-ultra.novaplugin",
                "https://github.com/nova-ime/nova-model/releases/download/nova-1/nova-1-ultra.novaplugin",
            ],
        }
    }

    /// 下载地址（保留旧接口：返回首选地址）。
    pub fn plugin_url(self) -> &'static str {
        self.plugin_urls()[0]
    }

    /// 下载文件的大致字节数（用于下载进度与完整性下限校验）。
    pub fn plugin_bytes(self) -> u64 {
        match self {
            Self::Gpt2V1 => 116_198_144,
            Self::Gpt2Lite => NOVA_GPT2_MODEL_BYTES,
            Self::Qwen3Large => 297_611_549,
            Self::Qwen3Ultra => 909_271_429,
        }
    }

    /// 解压/裁剪后的 `model.gguf` 最小有效体积。
    pub fn min_model_bytes(self) -> u64 {
        match self {
            Self::Gpt2V1 => 90 * 1024 * 1024,
            Self::Gpt2Lite => 50 * 1024 * 1024,
            Self::Qwen3Large => 150 * 1024 * 1024,
            Self::Qwen3Ultra => 500 * 1024 * 1024,
        }
    }

    pub const ALL: [NovaModelTier; 4] = [
        NovaModelTier::Gpt2V1,
        NovaModelTier::Gpt2Lite,
        NovaModelTier::Qwen3Large,
        NovaModelTier::Qwen3Ultra,
    ];

    pub fn from_model_id(model: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.model_id() == model.trim())
    }
}

const LLAMA_SERVER_ZIP_URLS: &[&str] = &[
    "https://ghfast.top/https://github.com/ggml-org/llama.cpp/releases/download/b11803/llama-b11803-bin-win-vulkan-x64.zip",
    "https://github.com/ggml-org/llama.cpp/releases/download/b11803/llama-b11803-bin-win-vulkan-x64.zip",
    "https://github.com/ggml-org/llama.cpp/releases/download/b11803/llama-b11803-bin-win-cpu-x64.zip",
];

pub struct ManagedLocalLlm;

impl ManagedLocalLlm {
    /// 获取内置本地模型与引擎的存储根目录 (`%LOCALAPPDATA%\RustAiPinyinIME\local_llm`)
    pub fn root_dir() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("RustAiPinyinIME").join("local_llm")
    }

    pub fn engine_exe_path() -> PathBuf {
        Self::root_dir().join("llama-server.exe")
    }

    pub fn model_path(tier: BuiltinModelTier) -> PathBuf {
        Self::root_dir().join("models").join(tier.filename())
    }

    /// 检查某档位内置模型与引擎是否均已下载就绪
    pub fn is_tier_downloaded(tier: BuiltinModelTier) -> bool {
        let exe_ok = Self::engine_exe_path().exists();
        let model_ok = fs::metadata(Self::model_path(tier))
            .map(|m| m.len() > 100 * 1024 * 1024)
            .unwrap_or(false);
        exe_ok && model_ok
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

    /// 若用户之前已下载并启用了内置模型，在输入法启动时静默拉起 `llama-server.exe`
    pub fn auto_start_if_configured(api_base: &str, model_name: &str, enabled: bool) {
        if !enabled || !api_base.contains("18434") {
            return;
        }
        if Self::is_server_running() {
            return;
        }
        let tier = if model_name.contains("1.5b") {
            BuiltinModelTier::Qwen15B
        } else {
            BuiltinModelTier::Qwen05B
        };
        if Self::is_tier_downloaded(tier) {
            std::thread::spawn(move || {
                let _ = Self::start_server_for_tier(tier);
            });
        }
    }

    /// 一键下载（若尚未下载）并启动指定档位的内置 GGUF 模型与 Vulkan GPU 推理引擎
    pub fn download_and_start<F>(tier: BuiltinModelTier, on_progress: F) -> Result<(), String>
    where
        F: Fn(&str),
    {
        let root = Self::root_dir();
        let models_dir = root.join("models");
        fs::create_dir_all(&models_dir).map_err(|e| format!("创建目录失败: {e}"))?;

        // 1. 确保 llama-server.exe (Vulkan GPU 版) 已就绪
        if !Self::engine_exe_path().exists() {
            on_progress("正在下载推理引擎 llama.cpp（约 35 MB）…");
            let zip_path = root.join("llama-engine.zip");
            let mut engine_ok = false;
            for &url in LLAMA_SERVER_ZIP_URLS {
                if download_file_with_progress(
                    &[url],
                    &zip_path,
                    36_865_376,
                    "下载推理引擎",
                    &on_progress,
                )
                .is_ok()
                {
                    on_progress("正在解压推理引擎…");
                    if extract_zip_archive(&zip_path, &root).is_ok()
                        && Self::engine_exe_path().exists()
                    {
                        let _ = fs::remove_file(&zip_path);
                        engine_ok = true;
                        break;
                    }
                }
            }
            if !engine_ok {
                return Err("下载或解压内置推理引擎 (llama-server.exe) 失败，请检查网络连接".to_string());
            }
        }

        // 2. 确保对应的 Qwen2.5 GGUF 模型文件已下载
        let target_model = Self::model_path(tier);
        let model_exists = fs::metadata(&target_model)
            .map(|m| m.len() > 100 * 1024 * 1024)
            .unwrap_or(false);

        if !model_exists {
            let mut model_ok = false;
            for &url in tier.download_urls() {
                if download_file_with_progress(
                    &[url],
                    &target_model,
                    tier.expected_bytes(),
                    &format!("下载 {}", tier.short_name()),
                    &on_progress,
                )
                .is_ok()
                {
                    model_ok = true;
                    break;
                }
            }
            if !model_ok {
                return Err(format!("下载 {} 失败，请检查网络连接", tier.short_name()));
            }
        }

        // 3. 启动内置 llama-server 进程
        on_progress(&format!("正在启动 {}（GPU 加速）…", tier.short_name()));
        Self::start_server_for_tier(tier)?;
        on_progress(&format!(
            "已启用 {}，本地 AI 选词已生效。",
            tier.short_name()
        ));
        Ok(())
    }

    pub fn start_server_for_tier(tier: BuiltinModelTier) -> Result<(), String> {
        let exe = Self::engine_exe_path();
        let model = Self::model_path(tier);
        if !exe.exists() {
            return Err("未找到内置推理引擎 llama-server.exe".to_string());
        }
        if !model.exists() {
            return Err(format!("未找到模型文件: {}", model.display()));
        }

        // 先停止旧实例，确保切换 0.5B / 1.5B 模型时加载最新权重
        Self::stop_server();
        std::thread::sleep(Duration::from_millis(200));

        let mut cmd = Command::new(&exe);
        cmd.current_dir(Self::root_dir())
            .args([
                "-m",
                &model.to_string_lossy(),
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

        // 等待服务端口就绪（最长 10 秒），并在端口监听后异步执行 1-token mmap / Vulkan 预热，消除首次击键冷启动延迟
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if Self::is_server_running() {
                Self::spawn_background_warmup();
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(120));
        }

        Err("内置推理引擎启动超时（端口 18434 未响应）".to_string())
    }

    /// 若 Nova 整句生成已启用且模型文件就绪，静默拉起加载 Nova GGUF 的 `llama-server.exe`。
    /// 与 Qwen 共用 18434 端口，因此同一时刻只能启用一种模型。
    pub fn auto_start_nova_if_configured(config: &crate::nova::NovaConfig) {
        if !config.enabled || !config.api_base.contains("18434") {
            return;
        }
        if Self::is_server_running() {
            return;
        }
        let Some(tier) = Self::nova_tier_for_config(config) else {
            return;
        };
        // GPT 档位由进程内 tree_lm / shim 直读 GGUF，无需在本机托管 HTTP 服务。
        if tier.is_gpt2() {
            return;
        }
        if !Self::is_nova_tier_downloaded(tier) {
            return;
        }
        let cfg = config.clone();
        std::thread::spawn(move || {
            let _ = Self::start_server_for_nova(&cfg);
        });
    }

    /// 从配置推断当前选中的 Nova 模型档位（优先 model id，其次 model_path 文件名，最后看引擎）。
    pub fn nova_tier_for_config(config: &crate::nova::NovaConfig) -> Option<NovaModelTier> {
        if let Some(tier) = NovaModelTier::from_model_id(&config.model) {
            return Some(tier);
        }
        if !config.model_path.trim().is_empty() {
            if let Some(tier) = Self::detect_nova_tier_from_name(Path::new(config.model_path.trim())) {
                return Some(tier);
            }
        }
        if config.engine == crate::nova::NovaEngine::Gpt2Charmap {
            Some(NovaModelTier::Gpt2V1)
        } else {
            None
        }
    }

    /// 根据文件名或体积推断 `.novaplugin` / `.gguf` 属于哪个 Nova 档位。
    pub fn detect_nova_tier_from_name(path: &Path) -> Option<NovaModelTier> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if name.contains("ultra") {
            return Some(NovaModelTier::Qwen3Ultra);
        }
        if name.contains("large") {
            return Some(NovaModelTier::Qwen3Large);
        }
        if name.contains("lite") {
            return Some(NovaModelTier::Gpt2Lite);
        }
        if name.contains("gpt2") || name == "gpt2.gguf" {
            return Some(NovaModelTier::Gpt2V1);
        }
        let len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if len >= 600 * 1024 * 1024 {
            Some(NovaModelTier::Qwen3Ultra)
        } else if len >= 150 * 1024 * 1024 {
            Some(NovaModelTier::Qwen3Large)
        } else if len >= 90 * 1024 * 1024 {
            Some(NovaModelTier::Gpt2V1)
        } else if len > 0 {
            Some(NovaModelTier::Gpt2Lite)
        } else {
            None
        }
    }

    pub fn nova_tier_model_path(tier: NovaModelTier) -> PathBuf {
        Self::root_dir().join("models").join(tier.filename())
    }

    pub fn nova_model_path(config: &crate::nova::NovaConfig) -> Option<PathBuf> {
        if !config.model_path.trim().is_empty() {
            let custom = PathBuf::from(config.model_path.trim());
            return custom.exists().then_some(custom);
        }
        let tier = NovaModelTier::from_model_id(&config.model).or_else(|| {
            (config.engine == crate::nova::NovaEngine::Gpt2Charmap).then_some(NovaModelTier::Gpt2V1)
        })?;
        let path = Self::nova_tier_model_path(tier);
        path.exists().then_some(path)
    }

    pub fn nova_gpt2_model_path() -> PathBuf {
        Self::nova_tier_model_path(NovaModelTier::Gpt2V1)
    }

    pub fn nova_gpt2_charmap_path() -> PathBuf {
        Self::root_dir().join("models").join(NOVA_GPT2_CHARMAP_FILE)
    }

    /// 某个 Nova 档位是否已下载就绪（模型文件体积达标且引擎存在）。
    pub fn is_nova_tier_downloaded(tier: NovaModelTier) -> bool {
        let model_ok = fs::metadata(Self::nova_tier_model_path(tier))
            .map(|m| m.len() >= tier.min_model_bytes())
            .unwrap_or(false);
        // GPT 档位（内置/Lite）走进程内 tree_lm / shim 直读 GGUF，不依赖 llama-server.exe。
        // 全新安装包只分发 shim，若继续要求引擎会误判为"未下载"。
        if tier.is_gpt2() {
            return model_ok;
        }
        Self::engine_exe_path().exists() && model_ok
    }

    /// 星语 GPT-2 模型是否已就绪（charmap 可随时由内置资源写出）。
    pub fn is_nova_gpt2_downloaded() -> bool {
        Self::is_nova_tier_downloaded(NovaModelTier::Gpt2V1)
    }

    /// 确保内置 charmap.tsv 存在；缺失时直接从程序内置资源写出。
    pub fn ensure_builtin_charmap() -> Result<PathBuf, String> {
        let path = Self::nova_gpt2_charmap_path();
        if fs::metadata(&path).map(|m| m.len() > 1000).unwrap_or(false) {
            return Ok(path);
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建 charmap 目录失败: {e}"))?;
        }
        fs::write(&path, NOVA_GPT2_CHARMAP_BUNDLED)
            .map_err(|e| format!("写入内置 charmap 失败: {e}"))?;
        Ok(path)
    }

    /// 把 `NovaConfig` 切到指定档位：Lite 走 GPT-2 字对齐，Large/Ultra 走 Qwen3 整句重选。
    pub fn apply_nova_tier_config(
        config: &mut crate::nova::NovaConfig,
        tier: NovaModelTier,
    ) -> Result<(), String> {
        config.enabled = true;
        config.model = tier.model_id().to_string();
        config.model_path = Self::nova_tier_model_path(tier)
            .to_string_lossy()
            .to_string();
        if tier.is_gpt2() {
            config.engine = crate::nova::NovaEngine::Gpt2Charmap;
            let charmap_path = Self::ensure_builtin_charmap()?;
            config.charmap_path = charmap_path.to_string_lossy().to_string();
            if tier == NovaModelTier::Gpt2V1 {
                // 星语内置 v1 与星语一致：[CLS] + 上文，不加引导串。
                config.prompt_prefix.clear();
            } else {
                // 6 层 Lite 的逐字概率对「本机 / 本集」这类近音词不够稳；加一个中性的
                // 「输入法整句：」引导串后更稳（120 句评测 104 → 105，且用户测试句首选正确）。
                config.prompt_prefix = "输入法整句：".to_string();
            }
        } else {
            config.engine = crate::nova::NovaEngine::PinyinGeneration;
            config.charmap_path.clear();
            if config.prompt_prefix.trim().is_empty() || config.prompt_prefix == "输入法整句：" {
                config.prompt_prefix = "下面是一句通顺的中文：".to_string();
            }
        }
        Ok(())
    }

    /// 本地导入 Nova 模型（`.novaplugin` 或 `.gguf`）到指定档位的模型文件。
    pub fn import_nova_model_local(
        source: &Path,
        tier: NovaModelTier,
    ) -> Result<PathBuf, String> {
        if !source.exists() {
            return Err(format!("找不到模型文件: {}", source.display()));
        }
        // GPT 档位（内置/Lite）走进程内 tree_lm / shim 直读 GGUF，不需要 llama-server.exe。
        // 全新安装包只分发 shim 不分发引擎，旧检查会让本地导入永远失败。
        if !tier.is_gpt2() && !Self::engine_exe_path().exists() {
            return Err(
                "未找到内置推理引擎 llama-server.exe，请先联网下载引擎，或将 llama.cpp 放到 local_llm 目录"
                    .to_string(),
            );
        }
        let models_dir = Self::root_dir().join("models");
        fs::create_dir_all(&models_dir).map_err(|e| format!("创建目录失败: {e}"))?;
        let model_path = Self::nova_tier_model_path(tier);
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "novaplugin" | "zip" => {
                let temp_plugin = models_dir.join("import-nova.novaplugin");
                fs::copy(source, &temp_plugin)
                    .map_err(|e| format!("复制插件包失败: {e}"))?;
                let res = extract_novaplugin_model(&temp_plugin, &model_path, tier.min_model_bytes());
                let _ = fs::remove_file(&temp_plugin);
                res?;
            }
            "gguf" => {
                let mut magic = [0u8; 4];
                let mut file = fs::File::open(source).map_err(|e| format!("打开模型失败: {e}"))?;
                use std::io::Read;
                file.read_exact(&mut magic)
                    .map_err(|_| "不是有效的 GGUF 模型文件".to_string())?;
                if &magic != b"GGUF" {
                    return Err("不是有效的 GGUF 模型文件".to_string());
                }
                let _ = fs::remove_file(&model_path);
                fs::copy(source, &model_path).map_err(|e| format!("导入模型失败: {e}"))?;
            }
            _ => return Err("请选择 .novaplugin 或 .gguf 文件".to_string()),
        }
        if tier == NovaModelTier::Gpt2V1 {
            strip_nova_gpt2_extra_tensors(&model_path, &model_path)?;
        }
        let len = fs::metadata(&model_path).map(|m| m.len()).unwrap_or(0);
        if len < tier.min_model_bytes() {
            let _ = fs::remove_file(&model_path);
            return Err("导入的模型文件体积异常，不是有效的星语模型".to_string());
        }
        if tier.is_gpt2() {
            Self::ensure_builtin_charmap()?;
        }
        Ok(model_path)
    }

    /// 本地导入星语 GPT-2 模型（保留旧接口，等价于导入 Lite 档位）。
    pub fn import_nova_gpt2_model_local(source: &Path) -> Result<PathBuf, String> {
        Self::import_nova_model_local(source, NovaModelTier::Gpt2V1)
    }

    /// 下载（若尚未下载）并启动指定 Nova 档位：Lite 为 GPT-2 插件，Large/Ultra 为 Qwen3 插件。
    pub fn download_and_start_nova_tier<F>(
        config: &mut crate::nova::NovaConfig,
        tier: NovaModelTier,
        on_progress: F,
    ) -> Result<(), String>
    where
        F: Fn(&str),
    {
        let root = Self::root_dir();
        let models_dir = root.join("models");
        fs::create_dir_all(&models_dir).map_err(|e| format!("创建目录失败: {e}"))?;

        if !Self::engine_exe_path().exists() {
            on_progress("正在下载推理引擎 llama.cpp（约 35 MB）…");
            let zip_path = root.join("llama-engine.zip");
            let mut engine_ok = false;
            for &url in LLAMA_SERVER_ZIP_URLS {
                if download_file_with_progress(
                    &[url],
                    &zip_path,
                    36_865_376,
                    "下载推理引擎",
                    &on_progress,
                )
                .is_ok()
                    && extract_zip_archive(&zip_path, &root).is_ok()
                    && Self::engine_exe_path().exists()
                {
                    let _ = fs::remove_file(&zip_path);
                    engine_ok = true;
                    break;
                }
            }
            if !engine_ok {
                return Err("下载或解压内置推理引擎失败，请检查网络连接".to_string());
            }
        }

        let model_path = Self::nova_tier_model_path(tier);
        let model_ok = fs::metadata(&model_path)
            .map(|m| m.len() >= tier.min_model_bytes())
            .unwrap_or(false);
        if !model_ok {
            if tier.is_direct_gguf() {
                on_progress(&format!(
                    "正在下载 {}（约 {}）…",
                    tier.display_name(),
                    tier.approx_size()
                ));
                let raw_path = root.join(format!("{}-download.gguf", tier.model_id()));
                download_file_with_progress(
                    tier.plugin_urls(),
                    &raw_path,
                    tier.plugin_bytes(),
                    &format!("下载 {}", tier.model_id()),
                    &on_progress,
                )
                .map_err(|e| {
                    format!(
                        "下载星语模型失败：{e}。可重试（已下载部分会断点续传），或点击「本地导入…」选择已下载的 gpt2.gguf / .novaplugin"
                    )
                })?;
                on_progress("正在整理星语模型张量…");
                let res = strip_nova_gpt2_extra_tensors(&raw_path, &model_path);
                let _ = fs::remove_file(&raw_path);
                res?;
                let stripped_len = fs::metadata(&model_path).map(|m| m.len()).unwrap_or(0);
                if stripped_len < tier.min_model_bytes() {
                    let _ = fs::remove_file(&model_path);
                    return Err("下载的星语模型体积异常".to_string());
                }
            } else {
                on_progress(&format!(
                    "正在下载 {} 插件（约 {}）…",
                    tier.display_name(),
                    tier.approx_size()
                ));
                let plugin_path = root.join(format!("{}.novaplugin", tier.model_id()));
                download_file_with_progress(
                    tier.plugin_urls(),
                    &plugin_path,
                    tier.plugin_bytes(),
                    &format!("下载 {}", tier.model_id()),
                    &on_progress,
                )
                .map_err(|e| {
                    format!(
                        "下载星语模型失败：{e}。可重试（已下载部分会断点续传），或点击「本地导入…」选择已下载的 .novaplugin / .gguf"
                    )
                })?;
                on_progress("正在解压星语模型…");
                extract_novaplugin_model(&plugin_path, &model_path, tier.min_model_bytes())?;
                let _ = fs::remove_file(&plugin_path);
            }
        }

        Self::apply_nova_tier_config(config, tier)?;
        on_progress("正在启动星语整句模型…");
        Self::start_server_for_nova(config)?;
        on_progress("已启用星语整句模式。");
        Ok(())
    }

    /// 一键下载星语 Nova-1 Lite GPT-2 资源（保留旧接口）。
    pub fn download_and_start_nova_gpt2<F>(
        config: &mut crate::nova::NovaConfig,
        on_progress: F,
    ) -> Result<(), String>
    where
        F: Fn(&str),
    {
        Self::download_and_start_nova_tier(config, NovaModelTier::Gpt2V1, on_progress)
    }

    /// 启动输入法时按配置静默拉起星语 GPT-2 模型（保留旧接口）。
    pub fn auto_start_nova_gpt2_if_configured(config: &crate::nova::NovaConfig) {
        Self::auto_start_nova_if_configured(config);
    }

    /// 用 Nova GGUF 启动本机托管推理服务。
    pub fn start_server_for_nova(config: &crate::nova::NovaConfig) -> Result<(), String> {
        let exe = Self::engine_exe_path();
        if !exe.exists() {
            return Err("未找到内置推理引擎 llama-server.exe".to_string());
        }
        let model = Self::nova_model_path(config)
            .ok_or_else(|| format!("未找到 Nova 模型文件（model = {}）", config.model))?;

        Self::stop_server();
        std::thread::sleep(Duration::from_millis(200));

        let mut cmd = Command::new(&exe);
        cmd.current_dir(Self::root_dir())
            .args([
                "-m",
                &model.to_string_lossy(),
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
            .map_err(|e| format!("启动 Nova llama-server.exe 失败: {e}"))?;

        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if Self::is_server_running() {
                Self::spawn_background_warmup();
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(120));
        }
        Err("Nova 推理引擎启动超时（端口 18434 未响应）".to_string())
    }

    /// 移植自 iOS 端的 1-token 预热机制：在后台线程等待 `llama-server` 模型权重加载完毕（`/health` 200），
    /// 随后投递一次 1-token 前向推理，将 GGUF mmap 页与 Vulkan GPU 着色器提前预热进显存
    fn spawn_background_warmup() {
        std::thread::spawn(|| {
            use std::io::{Read, Write};
            let addr = SocketAddr::from(([127, 0, 0, 1], MANAGED_LLM_PORT));
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut ready = false;
            while Instant::now() < deadline {
                if let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(200)) {
                    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
                    let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
                    if s.write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                        .is_ok()
                    {
                        let mut buf = [0u8; 256];
                        if let Ok(n) = s.read(&mut buf) {
                            let head = String::from_utf8_lossy(&buf[..n]);
                            if head.contains("200") {
                                ready = true;
                                break;
                            }
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            if !ready {
                return;
            }
            if let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) {
                let _ = s.set_read_timeout(Some(Duration::from_secs(4)));
                let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
                let body = r#"{"prompt":"好","max_tokens":1,"temperature":0.0}"#;
                let req = format!(
                    "POST /v1/completions HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(req.as_bytes());
                let mut sink = [0u8; 512];
                let _ = s.read(&mut sink);
            }
        });
    }
}

/// 启动一次 curl 下载；`resume = true` 时带 `-C -` 从已有 `.part` 断点续传。
fn spawn_curl_download(url: &str, part_path: &Path, resume: bool) -> Result<std::process::Child, String> {
    let mut cmd = Command::new("curl.exe");
    cmd.args([
        "-L",
        "--fail",
        "--retry",
        "1",
        "--retry-delay",
        "1",
        "--connect-timeout",
        "10",
    ]);
    if resume {
        cmd.args(["-C", "-"]);
    }
    cmd.args(["-o", &part_path.to_string_lossy(), url])
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd.spawn()
        .map_err(|e| format!("无法调用系统下载器 curl.exe: {e}"))
}

/// 从单个地址下载。支持：
/// - 已有 `.part` 时用 `curl -C -` 断点续传（续传失败自动删残片重下一次）；
/// - 30 秒没有新字节就判定卡死，结束 curl 返回超时（避免界面一直停在「下载中」）；
/// - 进度里的速度按最近 400ms 的增量计算，而不是全程平均值。
fn download_single_url<F>(
    url: &str,
    part_path: &Path,
    dest: &Path,
    expected_bytes: u64,
    stage_label: &str,
    on_progress: &F,
) -> Result<(), String>
where
    F: Fn(&str),
{
    let mut resume = fs::metadata(part_path).map(|m| m.len() > 0).unwrap_or(false);
    let mut last_err = String::new();
    for attempt in 0..2 {
        if !resume && attempt > 0 {
            let _ = fs::remove_file(part_path);
        }
        let mut child = spawn_curl_download(url, part_path, resume)?;
        let mut last_size = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
        let mut last_change = Instant::now();
        let mut last_report = Instant::now();
        let mut prev_report_bytes = last_size;
        let mut stalled = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {
                    let cur = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
                    if cur != last_size {
                        last_size = cur;
                        last_change = Instant::now();
                    } else if last_change.elapsed() >= Duration::from_secs(30) {
                        let _ = child.kill();
                        let _ = child.wait();
                        stalled = true;
                        break None;
                    }
                    if last_report.elapsed() >= Duration::from_millis(400) {
                        let dt = last_report.elapsed().as_secs_f64().max(0.05);
                        let inst_mb = cur.saturating_sub(prev_report_bytes) as f64
                            / (1024.0 * 1024.0)
                            / dt;
                        prev_report_bytes = cur;
                        last_report = Instant::now();
                        let cur_mb = cur as f64 / (1024.0 * 1024.0);
                        let total_mb = expected_bytes.max(1) as f64 / (1024.0 * 1024.0);
                        let pct = ((cur as f64 / expected_bytes.max(1) as f64) * 100.0).min(99.9);
                        on_progress(&format!(
                            "{stage_label}  {pct:.0}%  ·  {cur_mb:.0}/{total_mb:.0} MB  ·  {inst_mb:.1} MB/s"
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
                Err(e) => {
                    let _ = child.kill();
                    return Err(format!("等待下载进程失败: {e}"));
                }
            }
        };
        match status {
            Some(s) if s.success() => {
                let final_len = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
                // 大文件至少达到预期体积的一半；小文件（如 charmap）只要非空即可。
                let min_bytes = if expected_bytes >= 1024 * 1024 {
                    (expected_bytes / 2).max(1024 * 1024)
                } else {
                    1
                };
                if final_len < min_bytes {
                    let _ = fs::remove_file(part_path);
                    return Err("下载的文件体积异常偏小".to_string());
                }
                let _ = fs::remove_file(dest);
                fs::rename(part_path, dest)
                    .map_err(|e| format!("重命名下载文件失败: {e}"))?;
                return Ok(());
            }
            Some(s) => {
                last_err = format!("下载返回非零状态码: {s}");
                if resume {
                    // 部分镜像不支持 Range：清掉残片从头再试一次
                    resume = false;
                    continue;
                }
                return Err(last_err);
            }
            None if stalled => return Err("下载超时（长时间无进度）".to_string()),
            None => return Err(last_err),
        }
    }
    Err(last_err)
}

/// 依次尝试多个下载地址（镜像），失败自动切换下一个；`.part` 残片会保留供续传。
fn download_file_with_progress<F>(
    urls: &[&str],
    dest: &Path,
    expected_bytes: u64,
    stage_label: &str,
    on_progress: &F,
) -> Result<(), String>
where
    F: Fn(&str),
{
    let part_path = dest.with_extension("part");
    let mut last_err = String::from("没有可用的下载地址");
    for (idx, &url) in urls.iter().enumerate() {
        if idx > 0 {
            on_progress(&format!("{stage_label}  切换备用下载源…"));
        }
        match download_single_url(url, &part_path, dest, expected_bytes, stage_label, on_progress) {
            Ok(()) => return Ok(()),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

#[inline]
fn gguf_align_up(value: usize, align: usize) -> usize {
    if align <= 1 {
        value
    } else {
        (value + align - 1) / align * align
    }
}

fn gguf_read_bytes<'a>(data: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], String> {
    let end = pos
        .checked_add(len)
        .ok_or_else(|| "GGUF 偏移溢出".to_string())?;
    let slice = data
        .get(*pos..end)
        .ok_or_else(|| "GGUF 文件不完整".to_string())?;
    *pos = end;
    Ok(slice)
}

fn gguf_read_u32(data: &[u8], pos: &mut usize) -> Result<u32, String> {
    let bytes: [u8; 4] = gguf_read_bytes(data, pos, 4)?
        .try_into()
        .map_err(|_| "GGUF 文件不完整".to_string())?;
    Ok(u32::from_le_bytes(bytes))
}

fn gguf_read_u64(data: &[u8], pos: &mut usize) -> Result<u64, String> {
    let bytes: [u8; 8] = gguf_read_bytes(data, pos, 8)?
        .try_into()
        .map_err(|_| "GGUF 文件不完整".to_string())?;
    Ok(u64::from_le_bytes(bytes))
}

fn gguf_read_string(data: &[u8], pos: &mut usize) -> Result<String, String> {
    let len = gguf_read_u64(data, pos)?;
    let len = usize::try_from(len).map_err(|_| "GGUF 字符串长度溢出".to_string())?;
    let bytes = gguf_read_bytes(data, pos, len)?;
    std::str::from_utf8(bytes)
        .map(|s| s.to_string())
        .map_err(|_| "GGUF 字符串不是有效 UTF-8".to_string())
}

fn gguf_skip_value(data: &[u8], pos: &mut usize, ty: u32) -> Result<(), String> {
    match ty {
        0 | 1 | 7 => {
            gguf_read_bytes(data, pos, 1)?;
        }
        2 | 3 => {
            gguf_read_bytes(data, pos, 2)?;
        }
        4 | 5 | 6 => {
            gguf_read_bytes(data, pos, 4)?;
        }
        8 => {
            gguf_read_string(data, pos)?;
        }
        9 => {
            let item_ty = gguf_read_u32(data, pos)?;
            let count = gguf_read_u64(data, pos)?;
            for _ in 0..count {
                gguf_skip_value(data, pos, item_ty)?;
            }
        }
        10 | 11 | 12 => {
            gguf_read_bytes(data, pos, 8)?;
        }
        _ => return Err(format!("不支持的 GGUF 元数据类型: {ty}")),
    }
    Ok(())
}

/// 星语 v1 `gpt2.gguf` 带有人名地名/分词附加头（`ent.*` / `seg.*` 张量）。llama.cpp 主线按标准
/// GPT-2 架构加载时只认 12 层主干的 148 个张量，会因张量数不符拒绝加载。这里保留全部元数据与
/// 主干张量，只裁掉这些附加头并重写张量偏移（32 字节对齐）。已经裁剪过的文件原样保留。
pub fn strip_nova_gpt2_extra_tensors(src: &Path, dest: &Path) -> Result<bool, String> {
    let data = fs::read(src).map_err(|e| format!("读取 GGUF 失败: {e}"))?;
    if data.len() < 24 || &data[0..4] != b"GGUF" {
        return Err("不是有效的 GGUF 模型文件".to_string());
    }
    let mut pos = 4usize;
    let version = gguf_read_u32(&data, &mut pos)?;
    let tensor_count =
        usize::try_from(gguf_read_u64(&data, &mut pos)?).map_err(|_| "张量数量溢出".to_string())?;
    let kv_count =
        usize::try_from(gguf_read_u64(&data, &mut pos)?).map_err(|_| "元数据数量溢出".to_string())?;

    let meta_start = pos;
    let mut alignment = 32usize;
    for _ in 0..kv_count {
        let key = gguf_read_string(&data, &mut pos)?;
        let ty = gguf_read_u32(&data, &mut pos)?;
        if key == "general.alignment" && ty == 4 {
            alignment = (gguf_read_u32(&data, &mut pos)? as usize).max(1);
        } else {
            gguf_skip_value(&data, &mut pos, ty)?;
        }
    }
    let meta_end = pos;

    struct TensorInfo {
        name: String,
        /// `n_dims + dims + ggml_type` 的原始字节，重写时原样拷贝
        tail: Vec<u8>,
        old_offset: u64,
    }
    let mut infos: Vec<TensorInfo> = Vec::with_capacity(tensor_count);
    for _ in 0..tensor_count {
        let name = gguf_read_string(&data, &mut pos)?;
        let tail_start = pos;
        let n_dims = gguf_read_u32(&data, &mut pos)?;
        for _ in 0..n_dims {
            gguf_read_u64(&data, &mut pos)?;
        }
        gguf_read_u32(&data, &mut pos)?;
        let tail_end = pos;
        let old_offset = gguf_read_u64(&data, &mut pos)?;
        infos.push(TensorInfo {
            name,
            tail: data[tail_start..tail_end].to_vec(),
            old_offset,
        });
    }
    let data_start = gguf_align_up(pos, alignment);
    if data_start > data.len() {
        return Err("GGUF 数据区偏移异常".to_string());
    }

    let keep: Vec<bool> = infos
        .iter()
        .map(|t| {
            !(t.name.starts_with("ent.")
                || t.name.starts_with("seg.")
                || t.name.starts_with("nova.ent.")
                || t.name.starts_with("nova.seg."))
        })
        .collect();
    if keep.iter().all(|k| *k) {
        if src != dest {
            let _ = fs::remove_file(dest);
            fs::copy(src, dest).map_err(|e| format!("复制 GGUF 失败: {e}"))?;
        }
        return Ok(false);
    }

    // 原始数据区按偏移排序，确定每个张量（含将被裁掉的）到下一个张量起点的字节跨度，
    // 这样保留张量不会把被裁张量的数据一并拷走。
    let mut order: Vec<usize> = (0..infos.len()).collect();
    order.sort_by_key(|&i| infos[i].old_offset);
    let mut span_end = vec![0usize; infos.len()];
    for (idx, &i) in order.iter().enumerate() {
        let end = if idx + 1 < order.len() {
            data_start.saturating_add(infos[order[idx + 1]].old_offset as usize)
        } else {
            data.len()
        };
        let start = data_start.saturating_add(infos[i].old_offset as usize);
        span_end[i] = end.min(data.len()).max(start);
    }

    let kept: Vec<usize> = (0..infos.len()).filter(|&i| keep[i]).collect();
    let mut new_offsets = vec![0u64; infos.len()];
    let mut data_len = 0usize;
    for &i in &kept {
        data_len = gguf_align_up(data_len, alignment);
        new_offsets[i] = data_len as u64;
        let start = data_start + infos[i].old_offset as usize;
        data_len += span_end[i] - start;
    }

    let mut out: Vec<u8> = Vec::with_capacity(data.len());
    out.extend_from_slice(b"GGUF");
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&(kept.len() as u64).to_le_bytes());
    out.extend_from_slice(&(kv_count as u64).to_le_bytes());
    out.extend_from_slice(&data[meta_start..meta_end]);
    for &i in &kept {
        out.extend_from_slice(&(infos[i].name.len() as u64).to_le_bytes());
        out.extend_from_slice(infos[i].name.as_bytes());
        out.extend_from_slice(&infos[i].tail);
        out.extend_from_slice(&new_offsets[i].to_le_bytes());
    }
    let new_data_start = gguf_align_up(out.len(), alignment);
    out.resize(new_data_start, 0);
    for &i in &kept {
        let target = new_data_start + new_offsets[i] as usize;
        if out.len() < target {
            out.resize(target, 0);
        }
        let start = data_start + infos[i].old_offset as usize;
        out.extend_from_slice(&data[start..span_end[i]]);
    }

    let tmp = dest.with_extension("strip.tmp");
    fs::write(&tmp, &out).map_err(|e| format!("写入裁剪后的 GGUF 失败: {e}"))?;
    let _ = fs::remove_file(dest);
    fs::rename(&tmp, dest).map_err(|e| format!("保存裁剪后的 GGUF 失败: {e}"))?;
    Ok(true)
}

/// 从 `.novaplugin`（ZIP）中只取出 `model.gguf`，保存为内置模型文件名。
fn extract_novaplugin_model(
    plugin_path: &PathBuf,
    dest_model: &PathBuf,
    min_bytes: u64,
) -> Result<(), String> {
    let temp_dir = plugin_path.with_extension("extract");
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).map_err(|e| format!("创建解压目录失败: {e}"))?;

    let mut cmd = Command::new("tar.exe");
    cmd.args([
        "-xf",
        &plugin_path.to_string_lossy(),
        "-C",
        &temp_dir.to_string_lossy(),
    ])
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let extracted = cmd.status().map(|s| s.success()).unwrap_or(false);
    if !extracted || !temp_dir.join("model.gguf").exists() {
        // 兜底用 PowerShell Expand-Archive（Windows 自带）
        let ps_cmd = format!(
            "Expand-Archive -Path '{}' -DestinationPath '{}' -Force",
            plugin_path.display(),
            temp_dir.display()
        );
        let mut ps = Command::new("powershell");
        ps.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_cmd])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(target_os = "windows")]
        {
            ps.creation_flags(CREATE_NO_WINDOW);
        }
        let ok = ps.status().map(|s| s.success()).unwrap_or(false);
        if !ok && !temp_dir.join("model.gguf").exists() {
            let _ = fs::remove_dir_all(&temp_dir);
            return Err("解压 .novaplugin 失败".to_string());
        }
    }
    let src = temp_dir.join("model.gguf");
    if !src.exists() {
        let _ = fs::remove_dir_all(&temp_dir);
        return Err("插件包内缺少 model.gguf".to_string());
    }
    let _ = fs::remove_file(dest_model);
    fs::rename(&src, dest_model).map_err(|e| format!("保存星语模型失败: {e}"))?;
    let len = fs::metadata(dest_model).map(|m| m.len()).unwrap_or(0);
    if len < min_bytes {
        let _ = fs::remove_file(dest_model);
        let _ = fs::remove_dir_all(&temp_dir);
        return Err("插件包内的 model.gguf 体积异常".to_string());
    }
    let _ = fs::remove_dir_all(&temp_dir);
    Ok(())
}

fn extract_zip_archive(zip_path: &PathBuf, dest_dir: &PathBuf) -> Result<(), String> {
    // 1. 优先使用 Windows 10/11 内置极速 `tar.exe -xf` 解压
    let mut cmd = Command::new("tar.exe");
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
        if status.success() {
            flatten_nested_llama_dir(dest_dir);
            if dest_dir.join("llama-server.exe").exists() {
                return Ok(());
            }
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
    flatten_nested_llama_dir(dest_dir);
    Ok(())
}

/// 若压缩包内含有一层子目录（如 `build/bin/llama-server.exe`），将其中的 `.exe` 与 `.dll` 提升至 `dest_dir` 根目录
fn flatten_nested_llama_dir(dest_dir: &PathBuf) {
    if dest_dir.join("llama-server.exe").exists() {
        return;
    }
    fn walk_and_move(curr: &PathBuf, root: &PathBuf) {
        let Ok(entries) = fs::read_dir(curr) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk_and_move(&path, root);
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                let lower = ext.to_ascii_lowercase();
                if matches!(lower.as_str(), "exe" | "dll") {
                    if let Some(name) = path.file_name() {
                        let _ = fs::rename(&path, root.join(name));
                    }
                }
            }
        }
    }
    walk_and_move(dest_dir, dest_dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 手工验证：裁剪星语 v1 `gpt2.gguf` 的 `ent.*`/`seg.*` 附加张量后可被 llama.cpp 主线加载。
    /// `cargo test -p ime-ai --features managed-llm live_strip_gpt2_v1_tensors -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_strip_gpt2_v1_tensors() {
        let src = PathBuf::from("D:/WorkSpace/nova-model/gpt2.gguf");
        if !src.exists() {
            println!("跳过：未找到 {}", src.display());
            return;
        }
        let dst = PathBuf::from("D:/tmp/rust_stripped.gguf");
        let stripped = strip_nova_gpt2_extra_tensors(&src, &dst).unwrap();
        assert!(stripped, "原始 gpt2.gguf 应包含 ent/seg 附加张量");
        let again = strip_nova_gpt2_extra_tensors(&dst, &dst).unwrap();
        assert!(!again, "已裁剪的文件不应再次裁剪");
        let len = fs::metadata(&dst).unwrap().len();
        println!("stripped -> {len} bytes (原 {} bytes)", fs::metadata(&src).unwrap().len());
    }
}
