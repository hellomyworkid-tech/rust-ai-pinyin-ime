//! 内置模型要下载的文件：官方发布的大小和 SHA-256。
//!
//! 数值的出处：
//! - 引擎压缩包：GitHub 发布页接口里附件的 `size` 和 `digest`
//!   （`gh api repos/ggml-org/llama.cpp/releases/tags/b11803`）；
//! - 引擎里的各个文件：从这两个压缩包里算出来的；
//! - 模型：Hugging Face 文件列表接口的 `lfs.oid`，和 ModelScope 接口的 `Sha256` 一致。
//!
//! 换 llama.cpp 版本时，压缩包和下面的文件清单要一起换，换完用真的压缩包跑一遍 `tests.rs` 里的
//! `official_archives_pass_every_check`。已经装好的旧引擎会对不上新清单，用户要重新下载一次。

use super::sha256::{self, Digest};
use std::io;
use std::path::Path;

/// 官方发布的一个文件应有的大小和 SHA-256
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Published {
    pub bytes: u64,
    pub sha256: Digest,
}

impl Published {
    pub const fn new(bytes: u64, sha256: &str) -> Self {
        Self { bytes, sha256: sha256::from_hex(sha256) }
    }

    /// 文件存在，并且大小和 SHA-256 都对得上。先比大小，对不上就不用读内容
    pub fn matches(&self, path: &Path) -> io::Result<bool> {
        match path.metadata() {
            Ok(meta) if meta.len() == self.bytes => Ok(sha256::of_file(path)? == self.sha256),
            Ok(_) => Ok(false),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// 引擎运行时用到的一个文件
#[derive(Debug, Clone, Copy)]
pub struct EngineFile {
    pub name: &'static str,
    pub file: Published,
    /// CPU 版的压缩包里没有它。没有不算错，有就必须对得上
    pub optional: bool,
}

/// `llama-b11803-bin-win-vulkan-x64.zip`
pub const ENGINE_VULKAN_ZIP: Published =
    Published::new(36_865_376, "01d38d95c7cb22eb615c2ea3269c9e1623d64b663b9df72c71de3ab1fec72716");
/// `llama-b11803-bin-win-cpu-x64.zip`：没有 `ggml-vulkan.dll`，其余文件和 Vulkan 版相同
pub const ENGINE_CPU_ZIP: Published =
    Published::new(24_069_022, "68a11f1f0ab78587bfc42071d2dbd4aa1b621357ddc375c1ee25a24e76d27954");

/// Qwen2.5-0.5B-Instruct-GGUF 的 `qwen2.5-0.5b-instruct-q4_k_m.gguf`
pub const QWEN_05B: Published =
    Published::new(491_400_032, "74a4da8c9fdbcd15bd1f6d01d621410d31c6fc00986f5eb687824e7b93d7a9db");
/// Qwen2.5-1.5B-Instruct-GGUF 的 `qwen2.5-1.5b-instruct-q4_k_m.gguf`
pub const QWEN_15B: Published =
    Published::new(1_117_320_736, "6a1a2eb6d15622bf3c96857206351ba97e1af16c30d7a74ee38970e434e9407e");

const fn required(name: &'static str, bytes: u64, sha256: &str) -> EngineFile {
    EngineFile { name, file: Published::new(bytes, sha256), optional: false }
}

const fn optional(name: &'static str, bytes: u64, sha256: &str) -> EngineFile {
    EngineFile { name, file: Published::new(bytes, sha256), optional: true }
}

/// `llama-server.exe` 和它会加载的全部 DLL（exe 本身只有 9 KB，代码都在 DLL 里）。
/// 压缩包里其余的是别的命令行工具，用不到。
pub const ENGINE_FILES: &[EngineFile] = &[
    required("llama-server.exe", 9_216, "0d97f4b3c296ed190a703b6031bdbea220380e69daff8f1e8d11e34da46b3067"),
    required("llama-server-impl.dll", 9_585_664, "618239c083c13a41eb8124aa639c22b12e02eec529eee4dd5e61bea8ffa595a0"),
    required("llama-common.dll", 8_211_968, "3c7d95fc0897cbe354862b9490518c206538096d225d7e486b980c7fb5e5aec2"),
    required("llama.dll", 3_603_456, "6ac2f850529ce78c3c03d1b9fd1e5ad64c3edf2f560ddcad4efe2ef8b02f4f52"),
    required("mtmd.dll", 1_929_216, "dbff0b099d9c67b3f5102b700eec313059f7d943077bfd164b2b8fdce6f8e471"),
    required("ggml.dll", 78_848, "362c9c841964ff432bac3368cbb95f2ed54baf58c6de893babcbb211eb3741e2"),
    required("ggml-base.dll", 805_376, "f56095d0ba732a53aa37687db83fbd480abb3303917203efd2c024dad6786705"),
    required("libomp.dll", 768_000, "a12116ba72d1d6820407cf30be23da04ce79d6bb8a71a5ee71759c5a1faa6f1c"),
    required("ggml-rpc.dll", 231_424, "6e5e033cfc594472253cf2c6c17be2ce45ad32d14a7d8c484cca82da24f405a8"),
    required("ggml-cpu-x64.dll", 913_920, "3225520daad35c9a4b1a1d8c6b8157ba85b0543d068f91030e95fe43efcf0de2"),
    required("ggml-cpu-sse42.dll", 920_576, "f15fb66e9f05dbf18fe236dffacccc02bbf8793b7224a7b83c44f1ac3a21d937"),
    required("ggml-cpu-sandybridge.dll", 1_294_848, "ed5f65ae40d95c9d6e711cf66772edb18413da21ad8ff5fb9a16605390f8988b"),
    required("ggml-cpu-ivybridge.dll", 1_305_600, "94a0b37bf764b7d398f476a4dd2c915b740e4f57fd82a5619a10e6d3214f11bb"),
    required("ggml-cpu-piledriver.dll", 1_298_432, "e3e051a823a79691ecbf83fb85c666ef65b411b849effd483f5438d4c3c5c4dd"),
    required("ggml-cpu-haswell.dll", 1_424_384, "74ff84c740d51d4b5c160dde4b60d571cc883c3419a93d6a023b7fe7b2ad9808"),
    required("ggml-cpu-skylakex.dll", 1_607_168, "8c26a605ac191ce8d96c1ab86fefdab86ec58609a10fae8f998c48304dc9ebf9"),
    required("ggml-cpu-cannonlake.dll", 1_613_824, "24057b5964d4db038628bb227c071b0b53e1278599c91fdf314a558504b648df"),
    required("ggml-cpu-cascadelake.dll", 1_587_200, "8f1e1c0d743096c3263a5f7059ef1fc90599d13ae7fdc6c04ac19d8093fa2062"),
    required("ggml-cpu-icelake.dll", 1_593_344, "86548d6e27ff7b527207a79582bf5b4c3e5b69336b1c99ac31225aa12ef826aa"),
    required("ggml-cpu-cooperlake.dll", 1_596_416, "bf1daffe67c669208dc2589224eb0c2b88d1ed12dab53d56a43cf2654aa4f5cd"),
    required("ggml-cpu-zen4.dll", 1_603_072, "58f63d83ab59b92a4ef186378bab57912e5ac310ae4633338e7374e811478891"),
    required("ggml-cpu-alderlake.dll", 1_419_264, "8fd27010d60a4baa72c55c5048d99008a0dbad9e75fc2dff328ce55e0f36201d"),
    required("ggml-cpu-sapphirerapids.dll", 1_873_408, "24115d9c409255ee6a996297bd3e02dda5ee3151e34bc7cb9ef4d74a48f5e943"),
    optional("ggml-vulkan.dll", 41_530_368, "bf57f32746eb890609f2d131bfe42c1a4c90467012355d92f5d5d84749eb01e0"),
];
