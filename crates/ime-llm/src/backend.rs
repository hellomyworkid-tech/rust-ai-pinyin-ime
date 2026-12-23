//! 打分引擎与具体推理后端之间的窄接口。
//!
//! 引擎（`engine.rs`）只依赖这里的 [`LmBackend`]：真实实现是 llama.cpp 垫片（`llama.rs`，`llama` 特性），
//! 测试用实现是 [`crate::fake::FakeBackend`]。KV 操作的语义与 llama.cpp 的 `llama_memory_*` 一致。

use crate::LlmError;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// 单序列贪心文本生成选项（供语音整理等端侧生成任务使用）
#[derive(Debug, Clone, PartialEq)]
pub struct GenerateOptions {
    /// 本次生成的上下文上限（token）；0 表示使用默认 768
    pub context_size: u32,
    /// 最多生成的 token 数
    pub max_tokens: u32,
    /// 可选停止串（如 `<|im_end|>`）；为 `None` 时仅在 EOG token 处停止
    pub stop: Option<String>,
    /// 可选 LoRA GGUF 适配器路径（仅在本次生成期间临时挂载，不影响候选打分）
    pub lora_path: Option<PathBuf>,
    /// LoRA 缩放系数（<= 0 时默认 1.0）
    pub lora_scale: f32,
    /// 提示词里每次都一样的开头（系统提示词），完整提示词是它接上 `prompt`。
    /// 给了它，生成上下文、LoRA 和算过的开头会留到下次生成接着用，直到打分、`release_context` 或卸载模型；
    /// `prompt` 为空时只把开头准备好，返回空串。`None` 表示一次性生成，结束后立即释放
    pub fixed_prefix: Option<String>,
    /// 预计输出会大段照抄的文字（语音整理时就是还没整理的原话）。给了它，每一步顺带检查它接下来的几个 token，
    /// 和模型自己选的相同就直接收下，生成更快；输出仍由模型决定
    pub draft: Option<String>,
}

impl Default for GenerateOptions {
    fn default() -> Self {
        Self {
            context_size: 768,
            max_tokens: 160,
            stop: Some("<|im_end|>".to_string()),
            lora_path: None,
            lora_scale: 1.0,
            fixed_prefix: None,
            draft: None,
        }
    }
}

/// 一批解码输入中的一个 token
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchItem {
    pub token: i32,
    /// 在所属序列中的位置（从 0 起，必须紧接该序列已有的最后一个位置）
    pub pos: i32,
    /// 所属的第一个序列号，`0..n_seq_max`
    pub seq: i32,
    /// 从 `seq` 起连续几个序列共用这个 token（至少 1）：只算一次，只占一个 KV 单元。
    /// 这几个序列在它之前的内容必须完全相同
    pub n_seq: i32,
    /// 是否需要该 token 之后的下一 token 概率分布
    pub want_logits: bool,
}

/// 一次 `decode` 的非错误结局
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeOutcome {
    Ok,
    /// KV 缓存放不下本批；缓存状态与调用前相同
    NoKvSlot,
    /// 被取消或暂停；本批写入的位置已被后端移除，此前的缓存内容仍然有效
    Aborted,
}

/// 后端的容量上限
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendLimits {
    /// KV 单元总数（所有序列共用）
    pub n_ctx: usize,
    /// 单次 `decode` 的 token 数上限
    pub n_batch: usize,
    /// 并行序列数上限：`decode` 能用的序列号是 `0..n_seq_max`
    pub n_seq_max: usize,
    /// 除 `decode` 以外的操作能用的序列号是 `0..n_seq_ids`。`n_seq_max` 以后的只用来占住 KV 单元
    /// （一个单元要等所有序列都不要它了才释放）和留着概率分布（[`LmBackend::keep_row`]），不增加后端的缓冲
    pub n_seq_ids: usize,
    /// 单次 `decode` 中 `want_logits` 的 token 数上限
    pub n_outputs_max: usize,
}

/// 一次暂停（[`CancelFlag::hold`]）最多这么久，之后接着算。手指在一个键上通常停不到 0.1 秒；
/// 有了这个上限，调用方漏了 [`CancelFlag::resume`] 也不会一直停着
pub const HOLD_MAX: Duration = Duration::from_millis(300);

/// 协作式取消标记，另外还能暂停。
///
/// 采用「世代」而不是单个布尔值：[`CancelFlag::cancel`] 让世代加一，每次打分在进入时领取当时的世代作为票据，
/// 票据过期即视为已取消。这样 `cancel()` 能取消所有在它之前发起的请求（包括还在排队等锁的），
/// 又不会误伤它之后才发起的请求。
///
/// 另有一个「不可中止」区段（[`CancelFlag::set_shielded`]）：区段内推理库的中止回调（[`CancelFlag::should_abort`]）
/// 不响应取消，取消照样记下，由引擎在区段结束后用 [`CancelFlag::is_cancelled`] 检查。
///
/// 暂停（[`CancelFlag::hold`]）是「结果多半用不上了，先别算」：只在「可暂停」区段（[`CancelFlag::set_pausable`]，
/// 引擎解码候选分支时）生效，正在算的那一批随即中止，引擎停在 [`CancelFlag::wait_while_held`] 里，不占处理器；
/// 继续（[`CancelFlag::resume`]）之后把那一批重算一遍，其余的不受影响。
#[derive(Debug)]
pub struct CancelFlag {
    epoch: AtomicU64,
    active: AtomicU64,
    shielded: AtomicBool,
    pausable: AtomicBool,
    /// 暂停到什么时候（从 `started` 起的微秒数）；0 表示没有暂停
    held_until: AtomicU64,
    started: Instant,
    /// 暂停中的引擎在 `wake` 上等；取消和继续都会叫醒它
    gate: Mutex<()>,
    wake: Condvar,
}

impl Default for CancelFlag {
    fn default() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            active: AtomicU64::new(0),
            shielded: AtomicBool::new(false),
            pausable: AtomicBool::new(false),
            held_until: AtomicU64::new(0),
            started: Instant::now(),
            gate: Mutex::new(()),
            wake: Condvar::new(),
        }
    }
}

impl CancelFlag {
    pub fn new() -> Self {
        Self::default()
    }

    /// 取消所有已发起但尚未完成的请求
    pub fn cancel(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.wake_holder();
    }

    /// 暂停候选分支的解码，直到 [`Self::resume`]、取消或者满 [`HOLD_MAX`]。
    /// 之后才发起的请求同样停在候选分支之前，所以发起新请求之前要先 [`Self::resume`]
    pub fn hold(&self) {
        let until = self.started.elapsed() + HOLD_MAX;
        self.held_until.store(until.as_micros() as u64, Ordering::SeqCst);
    }

    /// 结束暂停，没算完的接着算
    pub fn resume(&self) {
        if self.held_until.swap(0, Ordering::SeqCst) != 0 {
            self.wake_holder();
        }
    }

    /// 还要暂停多久；`None` 表示没有暂停
    fn hold_left(&self) -> Option<Duration> {
        match self.held_until.load(Ordering::SeqCst) {
            0 => None,
            until => Duration::from_micros(until).checked_sub(self.started.elapsed()).filter(|left| !left.is_zero()),
        }
    }

    /// 暂停中就停在这里，等到继续、当前请求被取消或者满 [`HOLD_MAX`]
    pub fn wait_while_held(&self) {
        if self.hold_left().is_none() {
            return;
        }
        // 检查和等待都拿着锁，叫醒它的一方要先拿到锁，所以不会错过
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        while !self.is_cancelled() {
            let Some(left) = self.hold_left() else { break };
            gate = self.wake.wait_timeout(gate, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn wake_holder(&self) {
        drop(self.gate.lock().unwrap_or_else(PoisonError::into_inner));
        self.wake.notify_all();
    }

    /// 领取当前世代作为票据（在请求入口、加锁之前调用）
    pub fn ticket(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// 声明持有 `ticket` 的请求开始执行（持有引擎锁期间调用）
    pub fn begin(&self, ticket: u64) {
        self.active.store(ticket, Ordering::SeqCst);
    }

    /// 当前正在执行的请求是否已被取消。只做两次原子读取，可在推理线程的中止回调里高频调用
    pub fn is_cancelled(&self) -> bool {
        self.epoch.load(Ordering::SeqCst) != self.active.load(Ordering::SeqCst)
    }

    /// 进入（`true`）/ 离开（`false`）不可中止区段。引擎用它包住公共前缀的每一块解码：同一上文下的
    /// 下一次请求要的是同一段前缀，算到一半扔掉只会在快速打字（击键间隔短于一块的解码时间）时永远算不完
    pub fn set_shielded(&self, shielded: bool) {
        self.shielded.store(shielded, Ordering::SeqCst);
    }

    pub fn is_shielded(&self) -> bool {
        self.shielded.load(Ordering::SeqCst)
    }

    /// 进入（`true`）/ 离开（`false`）可暂停区段。只有候选分支的解码可以暂停：公共前缀下一次击键照样要用；
    /// 文本生成（语音整理）与打字无关，也不该因为手指按在键上而停下
    pub fn set_pausable(&self, pausable: bool) {
        self.pausable.store(pausable, Ordering::SeqCst);
    }

    /// 推理库的中止回调用：当前请求已被取消，且不在不可中止区段里；或者在可暂停区段里被暂停
    pub fn should_abort(&self) -> bool {
        (self.is_cancelled() && !self.is_shielded())
            || (self.pausable.load(Ordering::SeqCst) && self.hold_left().is_some())
    }
}

/// 因果语言模型后端：分词、带 KV 缓存的批量解码、读取下一 token 的对数概率。
pub trait LmBackend: Send {
    fn limits(&self) -> BackendLimits;

    /// 把文本整体分词（不加 BOS 等特殊 token，不解析特殊 token 文本）
    fn tokenize(&mut self, text: &str) -> Result<Vec<i32>, LlmError>;

    /// 清空全部 KV 缓存
    fn kv_clear(&mut self);

    /// 从序列 `seq` 移除位置 `[p0, p1)`；`p0 < 0` 表示从头，`p1 < 0` 表示到末尾。
    /// 返回 `false` 表示后端无法做部分移除（移除整条序列不会失败）。
    fn kv_seq_rm(&mut self, seq: i32, p0: i32, p1: i32) -> bool;

    /// 让序列 `dst` 共享序列 `src` 在 `[p0, p1)` 内的缓存内容
    fn kv_seq_cp(&mut self, src: i32, dst: i32, p0: i32, p1: i32);

    /// 把序列 `src` 改成序列 `dst`：它的 KV 单元搬到最前面的空位，内容不变，留着的概率分布也跟着走。
    /// `dst` 和序列 0 必须是空的，`src` 的单元不能和别的序列共用
    fn kv_seq_move(&mut self, src: i32, dst: i32) -> Result<(), LlmError>;

    /// 解码一批 token。`Err` 表示后端状态未知，调用方必须清空 KV 后才能继续使用。
    fn decode(&mut self, batch: &[BatchItem]) -> Result<DecodeOutcome, LlmError>;

    /// 最近一次成功 `decode` 中，第 `batch_index` 个 token（必须 `want_logits`）之后各 `targets` 的对数概率
    /// （对整个词表做精确 log-softmax）。写入 `out[..targets.len()]`。
    fn logprobs(&mut self, batch_index: usize, targets: &[i32], out: &mut [f64]) -> Result<(), LlmError>;

    /// 把最近一次成功 `decode` 中第 `batch_index` 个 token（必须 `want_logits`）之后的概率分布留在序列号 `seq` 名下
    /// （覆盖原来的），以后用 [`Self::row_logprobs`] 读。返回 `false` 表示这个后端留不了，
    /// 只能趁下一次 `decode` 之前用 [`Self::logprobs`] 读
    fn keep_row(&mut self, _batch_index: usize, _seq: i32) -> Result<bool, LlmError> {
        Ok(false)
    }

    /// 读留在序列号 `seq` 名下的概率分布，含义同 [`Self::logprobs`]
    fn row_logprobs(&mut self, _seq: i32, _targets: &[i32], _out: &mut [f64]) -> Result<(), LlmError> {
        Err(LlmError::Unsupported)
    }

    /// 安装取消标记，让后端能在一次 `decode` 的计算中途响应取消。计算中途只按 [`CancelFlag::should_abort`]
    /// 决定是否中止，不能用 [`CancelFlag::is_cancelled`]：不可中止区段里的一批即使已被取消也要算完。
    /// 默认忽略（引擎仍会在两次 `decode` 之间检查）。
    fn install_cancel(&mut self, _flag: Arc<CancelFlag>) {}

    /// 释放推理上下文（KV 缓存与计算缓冲），保留模型本体。之后 KV 缓存视为空，
    /// 下一次 `decode` 由后端自动按原参数重建上下文。默认什么也不做（假后端与不支持的后端）。
    fn release_context(&mut self) {}

    /// 提前重建被 [`Self::release_context`] 释放的上下文；上下文已存在时直接返回 `Ok`
    fn restore_context(&mut self) -> Result<(), LlmError> {
        Ok(())
    }

    /// 用同一个已加载模型执行单序列贪心文本生成（可选挂载 LoRA）。调用后打分 KV 缓存失效；
    /// 生成上下文是否留到下次由 [`GenerateOptions::fixed_prefix`] 决定。
    fn generate(&mut self, _prompt: &str, _options: &GenerateOptions) -> Result<String, LlmError> {
        Err(LlmError::Unsupported)
    }
}

impl<B: LmBackend + ?Sized> LmBackend for Box<B> {
    fn release_context(&mut self) {
        (**self).release_context()
    }
    fn restore_context(&mut self) -> Result<(), LlmError> {
        (**self).restore_context()
    }
    fn generate(&mut self, prompt: &str, options: &GenerateOptions) -> Result<String, LlmError> {
        (**self).generate(prompt, options)
    }
    fn limits(&self) -> BackendLimits {
        (**self).limits()
    }
    fn tokenize(&mut self, text: &str) -> Result<Vec<i32>, LlmError> {
        (**self).tokenize(text)
    }
    fn kv_clear(&mut self) {
        (**self).kv_clear()
    }
    fn kv_seq_rm(&mut self, seq: i32, p0: i32, p1: i32) -> bool {
        (**self).kv_seq_rm(seq, p0, p1)
    }
    fn kv_seq_cp(&mut self, src: i32, dst: i32, p0: i32, p1: i32) {
        (**self).kv_seq_cp(src, dst, p0, p1)
    }
    fn kv_seq_move(&mut self, src: i32, dst: i32) -> Result<(), LlmError> {
        (**self).kv_seq_move(src, dst)
    }
    fn decode(&mut self, batch: &[BatchItem]) -> Result<DecodeOutcome, LlmError> {
        (**self).decode(batch)
    }
    fn logprobs(&mut self, batch_index: usize, targets: &[i32], out: &mut [f64]) -> Result<(), LlmError> {
        (**self).logprobs(batch_index, targets, out)
    }
    fn keep_row(&mut self, batch_index: usize, seq: i32) -> Result<bool, LlmError> {
        (**self).keep_row(batch_index, seq)
    }
    fn row_logprobs(&mut self, seq: i32, targets: &[i32], out: &mut [f64]) -> Result<(), LlmError> {
        (**self).row_logprobs(seq, targets, out)
    }
    fn install_cancel(&mut self, flag: Arc<CancelFlag>) {
        (**self).install_cancel(flag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 另开一个线程，过几毫秒做 `then`；返回这期间 `wait_while_held` 停了多久
    fn wait_until(flag: &Arc<CancelFlag>, then: fn(&CancelFlag)) -> Duration {
        let other = Arc::clone(flag);
        let begun = Instant::now();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            then(&other);
        });
        flag.wait_while_held();
        let waited = begun.elapsed();
        thread.join().unwrap();
        waited
    }

    #[test]
    fn a_hold_only_aborts_inside_a_pausable_region() {
        let flag = CancelFlag::new();
        flag.hold();
        assert!(!flag.should_abort() && !flag.is_cancelled());
        flag.set_pausable(true);
        assert!(flag.should_abort());
        flag.resume();
        assert!(!flag.should_abort());
        flag.hold();
        assert!(flag.should_abort());
        flag.set_pausable(false);
        assert!(!flag.should_abort());
    }

    #[test]
    fn a_hold_ends_on_resume_on_cancel_or_after_a_while() {
        let flag = Arc::new(CancelFlag::new());
        flag.begin(flag.ticket());
        let begun = Instant::now();
        flag.wait_while_held(); // 没有暂停，不等
        assert!(begun.elapsed() < HOLD_MAX);

        for (then, cancelled) in [(CancelFlag::resume as fn(&CancelFlag), false), (CancelFlag::cancel, true)] {
            flag.hold();
            let waited = wait_until(&flag, then);
            assert!((Duration::from_millis(15)..HOLD_MAX).contains(&waited), "停了 {waited:?}");
            assert_eq!(flag.is_cancelled(), cancelled);
        }

        // 已经取消的请求不等；调用方一直没有继续，到时间自己继续
        flag.wait_while_held();
        flag.begin(flag.ticket());
        flag.hold();
        flag.set_pausable(true);
        let waited = wait_until(&flag, |_| {});
        assert!(waited >= HOLD_MAX - Duration::from_millis(5), "停了 {waited:?}");
        assert!(!flag.should_abort());
    }
}
