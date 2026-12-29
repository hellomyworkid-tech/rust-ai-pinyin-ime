//! 星语 tree_lm 前缀树打分后端（GGUF 直读，完整支持 156 张量模型）。
//!
//! 与 [`crate::NovaLlmScorer`] 并列实现 `ime_ai::NovaScorer`：
//! - tree_lm 按名字取张量，天然容忍星语原版 GGUF 里的 `ent.*` / `seg.*` 辅助头，不删张量；
//! - 前缀树 KV 由 tree_lm 管理，节点共享祖先计算（`add`/`flush`/`logp`），与星语同源；
//! - 宿主选词、beam、缓存等上层逻辑不变。
//!
//! 垫片运行时 dlopen：Windows 找 `nova_tree_shim.dll`，Apple 找 `libnova_tree_shim.dylib`。
//! 搜索顺序为 `IME_NOVA_TREE_SHIM` 环境变量 → 模型目录 → 可执行文件目录 → 当前目录 →
//! Windows 的 `LOCALAPPDATA/RustAiPinyinIME`。没装 tree 垫片的旧构建可回退 llama.cpp。

use ime_ai::{NovaScoreSession, NovaScorer, ScoreError};
use libloading::Library;
use std::env;
use std::ffi::{c_char, c_double, c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const ABI_VERSION: i32 = 4;
const NOVA_TREE_ABORTED: i32 = -8;

type FnAbi = unsafe extern "C" fn() -> i32;
type FnLoad = unsafe extern "C" fn(
    *const c_char,
    i32,
    i32,
    *const c_char,
    *mut c_char,
    i32,
) -> *mut c_void;
type FnFree = unsafe extern "C" fn(*mut c_void);
type FnReset = unsafe extern "C" fn(*mut c_void);
type FnReleaseContext = unsafe extern "C" fn(*mut c_void) -> i64;
type FnEpoch = unsafe extern "C" fn(*const c_void) -> i64;
type FnInfo = unsafe extern "C" fn(*const c_void) -> i32;
type FnToken = unsafe extern "C" fn(*const c_void, i32, *mut c_char, i32) -> i32;
type FnTokenId = unsafe extern "C" fn(*const c_void, *const c_char) -> i32;
type FnBegin = unsafe extern "C" fn(*mut c_void, *const i32, i32, *mut c_char, i32) -> *mut c_void;
type FnRoot = unsafe extern "C" fn(*const c_void) -> i32;
type FnFreeSession = unsafe extern "C" fn(*mut c_void);
type FnAppend = unsafe extern "C" fn(*mut c_void, *const i32, *const i32, i32, *mut i32) -> i32;
type FnLogprob = unsafe extern "C" fn(*mut c_void, i32, *const i32, i32, *mut c_double) -> i32;
type FnSetCancel = unsafe extern "C" fn(*mut c_void, i32);

struct TreeApi {
    /// 从 bundle 路径 dlopen 的句柄；Apple 上符号若来自已由 Swift 用 RTLD_GLOBAL
    /// 加载的 AIPinyinAux.framework，则为 None（进程常驻，无需持有句柄）。
    _lib: Option<Library>,
    abi_version: FnAbi,
    load: FnLoad,
    free: FnFree,
    reset: FnReset,
    release_context: FnReleaseContext,
    epoch: FnEpoch,
    vocab_size: FnInfo,
    has_ent: FnInfo,
    has_seg: FnInfo,
    token: FnToken,
    token_id: FnTokenId,
    begin: FnBegin,
    root: FnRoot,
    free_session: FnFreeSession,
    append: FnAppend,
    logprob: FnLogprob,
    set_cancel: FnSetCancel,
}

// Library 只在本进程内读取导出符号，函数指针不跨线程共享状态；TreeLM 自身的并发由调用层串行化。
unsafe impl Send for TreeApi {}
unsafe impl Sync for TreeApi {}

static API: OnceLock<TreeApi> = OnceLock::new();
static API_INIT: Mutex<()> = Mutex::new(());

#[cfg(windows)]
const SHIM_FILE: &str = "nova_tree_shim.dll";
#[cfg(all(not(windows), target_vendor = "apple"))]
const SHIM_FILE: &str = "libnova_tree_shim.dylib";
#[cfg(all(not(windows), not(target_vendor = "apple")))]
const SHIM_FILE: &str = "libnova_tree_shim.so";

fn shim_candidates(model_path: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut add = |p: PathBuf| {
        if !paths.contains(&p) {
            paths.push(p);
        }
    };
    if let Some(v) = env::var_os("IME_NOVA_TREE_SHIM") {
        let p = PathBuf::from(v);
        if p.is_dir() {
            add(p.join(SHIM_FILE));
        } else {
            add(p);
        }
    }
    if let Some(dir) = model_path.parent().filter(|d| !d.as_os_str().is_empty()) {
        add(dir.join(SHIM_FILE));
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            add(dir.join(SHIM_FILE));
        }
    }
    if let Ok(cwd) = env::current_dir() {
        add(cwd.join(SHIM_FILE));
    }
    #[cfg(windows)]
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        let root = PathBuf::from(local).join("RustAiPinyinIME");
        add(root.join("local_llm").join(SHIM_FILE));
        add(root.join(SHIM_FILE));
    }
    // 让动态链接器按系统搜索路径再试一次裸文件名。
    add(PathBuf::from(SHIM_FILE));
    paths
}

/// 符号来源：从 dlopen 的库句柄取，或从进程全局符号表取（Apple framework 已 RTLD_GLOBAL 加载）。
trait SymSource {
    unsafe fn get<T: Copy>(&self, name: &[u8]) -> Result<T, String>;
}

/// 从 dlopen 的库句柄取符号。
impl SymSource for Library {
    unsafe fn get<T: Copy>(&self, name: &[u8]) -> Result<T, String> {
        let sym = self
            .get::<T>(name)
            .map_err(|e| format!("tree shim 缺少符号 {}: {e}", String::from_utf8_lossy(name)))?;
        Ok(*sym)
    }
}

/// Apple 上 Swift 用 RTLD_GLOBAL 加载 AIPinyinAux.framework（内含 tree shim），
/// 用 dlopen(NULL) 句柄即可从进程全局符号表取到符号，避免 bundle 内路径 dlopen 在键盘沙盒里不可用。
#[cfg(target_vendor = "apple")]
struct GlobalSymbols(libloading::os::unix::Library);

#[cfg(target_vendor = "apple")]
impl SymSource for GlobalSymbols {
    unsafe fn get<T: Copy>(&self, name: &[u8]) -> Result<T, String> {
        let cname = std::ffi::CString::new(name).map_err(|e| e.to_string())?;
        let sym = self
            .0
            .get::<T>(cname.as_bytes_with_nul())
            .map_err(|e| format!("tree shim 全局符号缺失 {}: {e}", String::from_utf8_lossy(name)))?;
        Ok(*sym)
    }
}

/// 用给定的符号源组装 TreeApi 并校验 ABI。
/// `lib` 是 dlopen 得到的句柄，需由 TreeApi 持有防止被卸载；从全局符号表取时传 None。
fn build_api<S: SymSource + ?Sized>(src: &S, lib: Option<Library>) -> Result<TreeApi, String> {
    unsafe {
        let api = TreeApi {
            abi_version: src.get(b"nova_tree_abi_version\0")?,
            load: src.get(b"nova_tree_load\0")?,
            free: src.get(b"nova_tree_free\0")?,
            reset: src.get(b"nova_tree_reset\0")?,
            release_context: src.get(b"nova_tree_release_context\0")?,
            epoch: src.get(b"nova_tree_epoch\0")?,
            vocab_size: src.get(b"nova_tree_vocab_size\0")?,
            has_ent: src.get(b"nova_tree_has_ent\0")?,
            has_seg: src.get(b"nova_tree_has_seg\0")?,
            token: src.get(b"nova_tree_token\0")?,
            token_id: src.get(b"nova_tree_token_id\0")?,
            begin: src.get(b"nova_tree_begin\0")?,
            root: src.get(b"nova_tree_root\0")?,
            free_session: src.get(b"nova_tree_free_session\0")?,
            append: src.get(b"nova_tree_append\0")?,
            logprob: src.get(b"nova_tree_logprob\0")?,
            set_cancel: src.get(b"nova_tree_set_cancel\0")?,
            _lib: lib,
        };
        if (api.abi_version)() != ABI_VERSION {
            return Err(format!(
                "nova_tree_shim ABI 不匹配：编译期 {ABI_VERSION}，运行期 {}",
                (api.abi_version)()
            ));
        }
        Ok(api)
    }
}

/// Apple 上优先从进程全局符号表解析（Swift 已加载 AIPinyinAux.framework）。
#[cfg(target_vendor = "apple")]
fn load_api_from_global() -> Option<TreeApi> {
    let global = GlobalSymbols(libloading::os::unix::Library::this());
    build_api(&global, None).ok()
}

/// Apple 上 tree_lm 垫片编在 `AIPinyinAux.framework` 里（不单独发 `.dylib`）。
///
/// `.nova` 模式下键盘不会主动调用 Swift 的 `AuxBridgeLoader`，首次加载模型时框架还没被加载，
/// 全局符号表里自然取不到 `nova_tree_*`；而 Swift 的 `Bundle.load()` 也不保证 RTLD_GLOBAL。
/// 这里按与 `llama.rs` 相同的候选路径直接 dlopen 框架，再从该句柄按名取符号。
#[cfg(target_vendor = "apple")]
fn load_api_from_aux_framework() -> Option<TreeApi> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut add = |p: PathBuf| {
        if !candidates.contains(&p) {
            candidates.push(p);
        }
    };
    if let Ok(exe) = env::current_exe() {
        // 键盘扩展位于 AIPinyin.app/PlugIns/AIPinyinKeyboard.appex/AIPinyinKeyboard
        if let Some(app) = exe
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
        {
            add(app.join("Frameworks/AIPinyinAux.framework/AIPinyinAux"));
        }
        if let Some(dir) = exe.parent() {
            add(dir.join("Frameworks/AIPinyinAux.framework/AIPinyinAux"));
        }
    }
    add(PathBuf::from("@rpath/AIPinyinAux.framework/AIPinyinAux"));
    add(PathBuf::from(
        "@executable_path/../../Frameworks/AIPinyinAux.framework/AIPinyinAux",
    ));
    add(PathBuf::from(
        "@executable_path/Frameworks/AIPinyinAux.framework/AIPinyinAux",
    ));
    for path in candidates {
        let lib = match unsafe { Library::new(&path) } {
            Ok(lib) => lib,
            Err(_) => continue,
        };
        if let Ok(mut api) = build_api(&lib, None) {
            api._lib = Some(lib); // 持有句柄，防止符号函数指针悬空
            return Some(api);
        }
    }
    None
}

fn load_api(model_path: &Path) -> Result<TreeApi, String> {
    #[cfg(target_vendor = "apple")]
    {
        if let Some(api) = load_api_from_global() {
            return Ok(api);
        }
        // 自签名键盘里 AIPinyinAux.framework 已嵌入 .appex/Frameworks，Rust 直接从该路径
        // dlopen 取符号（Swift 预加载可能失败，不能只靠全局符号表）。
        if let Some(api) = load_api_from_aux_framework() {
            return Ok(api);
        }
    }

    let mut last = String::new();
    for path in shim_candidates(model_path) {
        // dlopen 失败只是"这个候选路径不对"，必须继续试下一个（例如模型目录没有 shim、
        // 但 LOCALAPPDATA/local_llm 有）；早期版本在这里用 `?` 直接返回，导致第一个候选
        // 不存在时整个加载失败，评测工具 / 非常规安装目录会踩到。
        let lib = match unsafe { Library::new(&path) } {
            Ok(lib) => lib,
            Err(e) => {
                last = format!("{}: {e}", path.display());
                continue;
            }
        };
        match build_api(&lib, None) {
            Ok(mut api) => {
                api._lib = Some(lib); // 持有句柄，防止符号函数指针悬空
                return Ok(api);
            }
            Err(e) => {
                last = format!("{}: {e}", path.display());
            }
        }
    }
    Err(format!("无法加载 tree_lm 垫片（{last}）"))
}

fn api(model_path: &Path) -> Result<&'static TreeApi, String> {
    if let Some(api) = API.get() {
        return Ok(api);
    }
    // 加载失败不写缓存：例如首次调用时 AIPinyinAux.framework 尚未按需加载，
    // 后续重试（下一次加载模型）仍应能成功。
    let _guard = API_INIT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(api) = API.get() {
        return Ok(api);
    }
    let loaded = load_api(model_path)?;
    let _ = API.set(loaded);
    API.get()
        .ok_or_else(|| "tree_lm 垫片初始化失败".to_string())
}

fn err_message(err: &[u8]) -> String {
    let n = err.iter().position(|b| *b == 0).unwrap_or(err.len());
    String::from_utf8_lossy(&err[..n]).into_owned()
}

struct ModelHandle {
    ptr: *mut c_void,
    api: &'static TreeApi,
}

impl Drop for ModelHandle {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.api.free)(self.ptr) };
        }
    }
}
unsafe impl Send for ModelHandle {}
unsafe impl Sync for ModelHandle {}

/// 星语 tree_lm 打分器。
pub struct NovaTreeScorer {
    model: Arc<ModelHandle>,
    cancel: Arc<Mutex<bool>>,
    model_id: String,
}

impl NovaTreeScorer {
    /// 当前构建是否编入了 tree_lm 后端（不含垫片是否存在）。
    pub fn is_supported() -> bool {
        true
    }

    /// 从完整 GGUF 加载。`threads` <= 0 表示由 tree_lm 选 CPU 核数；`cap` 是前缀树节点上限。
    pub fn load(model_path: &Path, threads: i32, cap: i32) -> Result<Self, String> {
        let api = api(model_path)?;
        let path = CString::new(model_path.to_string_lossy().as_bytes())
            .map_err(|_| "模型路径含 NUL".to_string())?;
        let backend_dir = model_path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let backend = CString::new(backend_dir).unwrap_or_else(|_| CString::new("").unwrap());
        #[cfg(target_os = "ios")]
        {
            // iOS 键盘扩展的内存上限很低（部分机型约 77 MiB）。tree_lm 在 ARM 上默认把
            // Q8_0 矩阵权重 repack 到堆上的 REPACK buffer；完整 12 层模型约 110 MB 权重
            // 再叠加 KV 会被 Jetsam 杀掉。关闭 repack、保留 mmap，常驻匿名内存只剩 KV
            // 与计算缓冲；PC / macOS 不受影响。
            env::set_var("NOVA_TREE_NO_REPACK", "1");
            eprintln!("[nova] tree_lm repack=off on iOS (cap={cap}, threads={threads})");
        }
        let mut err = vec![0u8; 512];
        let ptr = unsafe {
            (api.load)(
                path.as_ptr(),
                threads,
                cap,
                backend.as_ptr(),
                err.as_mut_ptr() as *mut c_char,
                err.len() as i32,
            )
        };
        if ptr.is_null() {
            return Err(format!(
                "tree_lm 加载 {} 失败：{}",
                model_path.display(),
                err_message(&err)
            ));
        }
        let model_id = model_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Self {
            model: Arc::new(ModelHandle { ptr, api }),
            cancel: Arc::new(Mutex::new(false)),
            model_id,
        })
    }

    /// 模型是否带星语实体识别辅助头（完整 156 张量模型为 true）。
    pub fn has_ent(&self) -> bool {
        unsafe { (self.model.api.has_ent)(self.model.ptr) != 0 }
    }

    /// 模型是否带分词辅助头（完整 156 张量模型为 true）。
    pub fn has_seg(&self) -> bool {
        unsafe { (self.model.api.has_seg)(self.model.ptr) != 0 }
    }

    /// 词表大小（beam 里把汉字 UTF-8 映射到 token id 时用）。
    pub fn vocab_size(&self) -> usize {
        unsafe { (self.model.api.vocab_size)(self.model.ptr).max(0) as usize }
    }

    /// 放掉 KV / 掩码 / 计算缓冲（十几到几十 MB），权重保持只读 mmap 不动，返回释放的字节数。
    /// 0 表示没放（本来就没建，或 hybrid 模型不支持就地裁剪，需要整份卸载）。
    ///
    /// 键盘收起时用：不必重读一遍 GGUF（几百毫秒），下次打分在 shim 里按原参数重建缓冲、
    /// 从 root 重算一遍前缀。shim 内部有锁，可以从打分线程之外的线程调用。
    pub fn release_context(&self) -> u64 {
        let freed = unsafe { (self.model.api.release_context)(self.model.ptr) };
        freed.max(0) as u64
    }

    pub fn token_id(&self, token: &str) -> Option<i32> {
        let c = CString::new(token).ok()?;
        let id = unsafe { (self.model.api.token_id)(self.model.ptr, c.as_ptr()) };
        (id >= 0).then_some(id)
    }

    pub fn token(&self, id: i32) -> Option<String> {
        let mut buf = vec![0u8; 64];
        let n = unsafe {
            (self.model.api.token)(
                self.model.ptr,
                id,
                buf.as_mut_ptr() as *mut c_char,
                buf.len() as i32,
            )
        };
        if n <= 0 {
            return None;
        }
        let end = (n as usize).min(buf.len() - 1);
        Some(String::from_utf8_lossy(&buf[..end]).into_owned())
    }
}

impl NovaScorer for NovaTreeScorer {
    fn model_id(&self) -> String {
        self.model_id.clone()
    }

    fn cancel(&self) {
        if let Ok(mut flag) = self.cancel.lock() {
            *flag = true;
        }
        unsafe { (self.model.api.set_cancel)(self.model.ptr, 1) };
    }

    fn reset(&self) {
        unsafe { (self.model.api.reset)(self.model.ptr) };
    }

    fn supports_persistent_nodes(&self) -> bool {
        true
    }

    fn node_epoch(&self) -> u64 {
        unsafe { (self.model.api.epoch)(self.model.ptr).max(0) as u64 }
    }

    fn begin(&self, base_tokens: &[i64]) -> Result<Box<dyn NovaScoreSession>, ScoreError> {
        if base_tokens.is_empty() {
            return Err(ScoreError::Failed("Nova 前缀 token 不能为空".to_string()));
        }
        if let Ok(mut flag) = self.cancel.lock() {
            *flag = false;
        }
        unsafe { (self.model.api.set_cancel)(self.model.ptr, 0) };
        let tokens: Vec<i32> = base_tokens.iter().map(|t| *t as i32).collect();
        let mut err = vec![0u8; 512];
        let handle = unsafe {
            (self.model.api.begin)(
                self.model.ptr,
                tokens.as_ptr(),
                tokens.len() as i32,
                err.as_mut_ptr() as *mut c_char,
                err.len() as i32,
            )
        };
        if handle.is_null() {
            return Err(ScoreError::Failed(format!(
                "tree_lm begin 失败：{}",
                err_message(&err)
            )));
        }
        let root = unsafe { (self.model.api.root)(handle) };
        Ok(Box::new(TreeSession {
            handle,
            root: root.max(0) as usize,
            model: Arc::clone(&self.model),
            cancel: Arc::clone(&self.cancel),
        }))
    }
}

struct TreeSession {
    handle: *mut c_void,
    root: usize,
    model: Arc<ModelHandle>,
    cancel: Arc<Mutex<bool>>,
}

// 一次 beam 只在一个后台线程上使用该会话（NovaScheduler 单 worker），裸指针不跨线程共享。
unsafe impl Send for TreeSession {}

impl Drop for TreeSession {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.model.api.free_session)(self.handle) };
        }
    }
}

impl NovaScoreSession for TreeSession {
    fn root(&self) -> usize {
        self.root
    }

    fn append(&mut self, items: &[(usize, i64)]) -> Result<Vec<usize>, ScoreError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        if self.cancel.lock().map(|v| *v).unwrap_or(false) {
            return Err(ScoreError::Cancelled);
        }
        let parents: Vec<i32> = items.iter().map(|(p, _)| *p as i32).collect();
        let tokens: Vec<i32> = items.iter().map(|(_, t)| *t as i32).collect();
        let mut out = vec![0i32; items.len()];
        let rc = unsafe {
            (self.model.api.append)(
                self.handle,
                parents.as_ptr(),
                tokens.as_ptr(),
                items.len() as i32,
                out.as_mut_ptr(),
            )
        };
        if rc == NOVA_TREE_ABORTED {
            return Err(ScoreError::Cancelled);
        }
        if rc != 0 {
            return Err(ScoreError::Failed(format!("tree_lm append 失败: {rc}")));
        }
        Ok(out.into_iter().map(|n| n as usize).collect())
    }

    fn logprob(&mut self, node: usize, targets: &[i64]) -> Result<Vec<f64>, ScoreError> {
        let ids: Vec<i32> = targets.iter().map(|t| *t as i32).collect();
        let mut out = vec![0.0f64; targets.len()];
        let rc = unsafe {
            (self.model.api.logprob)(
                self.handle,
                node as i32,
                ids.as_ptr(),
                ids.len() as i32,
                out.as_mut_ptr(),
            )
        };
        if rc != 0 {
            return Err(ScoreError::Failed(format!("tree_lm logprob 失败: {rc}")));
        }
        Ok(out)
    }

    fn release(&mut self, _node: usize) {
        // tree_lm 的前缀树节点由 begin 时的 truncate(0) 统一回收；单个节点无需单独释放。
    }
}
