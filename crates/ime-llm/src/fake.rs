//! 测试用的假后端：不需要任何模型文件，却严格模拟 llama.cpp KV 缓存的约束。
//!
//! - 「模型」是确定性的：下一 token 的对数概率只取决于（该序列到当前位置为止的全部 token，目标 token）的哈希，
//!   因此只要引擎把 KV 操作（复用、复制、搬动、移除）做错一步，得分就会与 [`FakeBackend::reference_score`] 不一致
//! - 违反容量上限（单批 token 数、logits 行数、序列号范围、位置不连续）会直接返回错误，
//!   这些情况在真实的 llama.cpp 里是断言失败
//! - KV 缓存和 llama.cpp 一样是一排单元，新的 token 放进从 `head` 起找到的空单元（`find_slot`）。
//!   解码前逐个检查用到的序列：位置从 0 起连着、每个单元都是接着前一个算出来的、单元的先后和位置的先后一致
//!   （llama.cpp 的注意力按单元的先后累加，乱了得分就不再和从头算一遍时逐位相同，见 `tree.rs`）
//! - 几个序列共用的 token 只占一个单元，并且要求它们在这个 token 之前的内容完全相同
//!   （llama.cpp 只按其中一个序列算注意力，内容不同时其余序列会算错）
//! - 取消与 llama.cpp 的中止回调一致：一批是否中止只看 [`CancelFlag::should_abort`]
//!   （不可中止区段里为 `false`，这一批照常算完），被中止的批不进缓存

use crate::backend::{BackendLimits, BatchItem, CancelFlag, DecodeOutcome, GenerateOptions, LmBackend};
use crate::LlmError;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

fn mix(history: u64, token: i32) -> u64 {
    let mut h = history;
    for b in token.to_le_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

fn logprob_from(history: u64, target: i32) -> f64 {
    // splitmix64 收尾，映射到 (-12, 0]
    let mut x = mix(history, target) ^ 0x9e37_79b9_7f4a_7c15;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    -((x >> 11) as f64 / (1u64 << 53) as f64) * 12.0
}

/// 这个 token 属于哪几个序列
fn seqs_of(item: &BatchItem) -> std::ops::Range<i32> {
    item.seq..item.seq + item.n_seq
}

#[derive(Debug, Clone)]
struct Cell {
    token: i32,
    pos: i32,
    /// 属于哪几个序列；都不要它了就空出来
    seqs: BTreeSet<i32>,
    /// 到这个 token 为止（含）的 token 历史哈希
    history: u64,
}

/// 假后端的调用计数，用于断言缓存复用确实发生
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FakeCounters {
    pub decode_calls: usize,
    pub tokens_decoded: usize,
    /// 单次 decode 收到的最大 token 数（含被中止的那些批）
    pub max_batch_tokens: usize,
    /// 没有任何 token 请求 logits 的 decode 次数
    pub decodes_without_outputs: usize,
    pub kv_clears: usize,
    /// `kv_seq_move` 的调用次数
    pub kv_moves: usize,
    pub tokenize_calls: usize,
    /// `release_context` 的调用次数（释放时 KV 缓存一并清空）
    pub context_releases: usize,
    /// `generate` 的调用次数
    pub generate_calls: usize,
}

#[derive(Debug)]
pub struct FakeBackend {
    limits: BackendLimits,
    cells: Vec<Option<Cell>>,
    /// 从哪个单元起找空位
    head: usize,
    /// 最近一次 decode 各行的历史哈希（未请求 logits 的行为 `None`）
    rows: Vec<Option<u64>>,
    /// `keep_row` 留下的：序列号 → 历史哈希。这个序列清空时一起作废
    kept_rows: BTreeMap<i32, u64>,
    /// 分词时优先合并的多字符片段（模拟 BPE 跨越「前缀 / 候选」边界合并的情况）
    merges: Vec<(String, i32)>,
    cancel: Option<Arc<CancelFlag>>,
    /// 第 N 次（从 1 起）decode 调用返回 `Aborted`（见 [`FakeBackend::abort_on_decode()`]）
    abort_on_decode: Option<usize>,
    /// 第 N 次（从 1 起）decode 调用返回错误（见 [`FakeBackend::fail_on_decode()`]）
    fail_on_decode: Option<usize>,
    /// 第 N 次（从 1 起）decode 调用时触发取消标记（见 [`FakeBackend::cancel_on_decode()`]）
    cancel_on_decode: Option<usize>,
    /// 第 N 次（从 1 起）decode 调用时暂停，过一会儿由另一线程继续或取消（见 [`FakeBackend::hold_on_decode()`]）
    hold_on_decode: Option<(usize, fn(&CancelFlag))>,
    /// 累计成功解码的 token 数会超过这个值的 decode 在取消标记上记一次取消（见 [`FakeBackend::abort_after_tokens`]）
    abort_token_limit: Option<usize>,
    /// 为 `true` 时 `keep_row` 返回 `false`，模拟留不了概率的后端
    pub cannot_keep_rows: bool,
    /// `generate` 测试桩返回的预设文本（`None` 时返回 `LlmError::Unsupported`）
    pub generate_reply: Option<String>,
    /// 记录最近一次 `generate` 收到的 LoRA 路径
    pub last_generate_lora: Option<PathBuf>,
    pub counters: FakeCounters,
}

impl FakeBackend {
    pub fn new(limits: BackendLimits) -> Self {
        Self {
            limits,
            cells: vec![None; limits.n_ctx],
            head: 0,
            rows: Vec::new(),
            kept_rows: BTreeMap::new(),
            merges: Vec::new(),
            cancel: None,
            abort_on_decode: None,
            fail_on_decode: None,
            cancel_on_decode: None,
            hold_on_decode: None,
            abort_token_limit: None,
            cannot_keep_rows: false,
            generate_reply: None,
            last_generate_lora: None,
            counters: FakeCounters::default(),
        }
    }

    /// 与默认 [`crate::LlmOptions`] 相同的容量：n_ctx 256、8 条并行序列、单批 8 行 logits
    pub fn with_default_limits() -> Self {
        Self::new(BackendLimits { n_ctx: 256, n_batch: 256, n_seq_max: 8, n_outputs_max: 8, n_seq_ids: 256 })
    }

    /// 让分词器把 `piece` 合并成单个 token
    pub fn add_merge(&mut self, piece: &str) {
        let id = 0x20_0000 + self.merges.len() as i32;
        self.merges.push((piece.to_string(), id));
        // 长片段优先匹配
        self.merges.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    }

    /// 从现在起第 `nth` 次 decode 直接返回 `Aborted`，不看取消标记，不可中止区段里也一样。
    /// 用来检验引擎对 `Aborted` 的收尾；真实后端只在 [`CancelFlag::should_abort`] 为真时中止，
    /// 模拟取消请用 [`Self::cancel_on_decode()`] 或 [`Self::abort_after_tokens()`]
    pub fn abort_on_decode(&mut self, nth: usize) {
        self.abort_on_decode = Some(self.counters.decode_calls + nth);
    }

    /// 从现在起第 `nth` 次 decode 返回错误（真后端的计算失败）
    pub fn fail_on_decode(&mut self, nth: usize) {
        self.fail_on_decode = Some(self.counters.decode_calls + nth);
    }

    /// 从现在起第 `nth` 次 decode 算到一半时，另一线程在取消标记上调用 `cancel`。
    /// 这一批是否中止只看 [`CancelFlag::should_abort`]：不可中止区段里照常算完
    pub fn cancel_on_decode(&mut self, nth: usize) {
        self.cancel_on_decode = Some(self.counters.decode_calls + nth);
    }

    /// 从现在起第 `nth` 次 decode 算到一半时，另一线程按下了下一个键（[`CancelFlag::hold`]），
    /// 20 毫秒之后再做 `then`（[`CancelFlag::resume`] 或 [`CancelFlag::cancel`]）
    pub fn hold_on_decode(&mut self, nth: usize, then: fn(&CancelFlag)) {
        self.hold_on_decode = Some((self.counters.decode_calls + nth, then));
    }

    /// 模拟「下一次击键在固定时间后到来」：解码耗时大致与 token 数成正比，所以从现在起再成功解码 `budget` 个
    /// token 就到了时间。会让累计数超过它的那一次 decode（以及之后的每一次）算到一半时，取消标记上记一次取消；
    /// 这一批是否中止只看 [`CancelFlag::should_abort`]，与 llama.cpp 的中止回调相同：不可中止区段外整批作废、
    /// 不进缓存，区段里照常算完，由引擎在这一批之后检查取消。`None` 取消这个限制。
    /// 取消记在标记上，所以用这个功能的测试要像 `LlmScorer` 一样在每次请求前 `begin(ticket())`
    /// （没有安装取消标记时，超出的那一批直接返回 `Aborted`）。
    pub fn abort_after_tokens(&mut self, budget: Option<usize>) {
        self.abort_token_limit = budget.map(|b| self.counters.tokens_decoded + b);
    }

    /// 当前占用的 KV 单元数
    pub fn cells_used(&self) -> usize {
        self.cells.iter().flatten().count()
    }

    /// 序列 `seq` 占着哪几个单元，按位置排
    pub fn seq_cells(&self, seq: i32) -> Vec<usize> {
        let mut found: Vec<(i32, usize)> = Vec::new();
        for (i, cell) in self.cells.iter().enumerate() {
            if let Some(cell) = cell.as_ref().filter(|cell| cell.seqs.contains(&seq)) {
                found.push((cell.pos, i));
            }
        }
        found.sort_unstable();
        found.into_iter().map(|(_, i)| i).collect()
    }

    /// 序列 `seq` 当前缓存的 token
    pub fn seq_tokens(&self, seq: i32) -> Vec<i32> {
        self.seq_cells(seq).into_iter().filter_map(|i| Some(self.cells[i].as_ref()?.token)).collect()
    }

    /// 给 `n` 个 token 找空单元，与 llama.cpp 的 `llama_kv_cache::find_slot` 相同：从 `head` 起往后找，到头再从 0 起
    fn find_slot(&self, n: usize) -> Option<Vec<usize>> {
        let start = if self.head > self.cells_used() + 2 * n { 0 } else { self.head };
        let free: Vec<usize> =
            (start..self.cells.len()).chain(0..start).filter(|&i| self.cells[i].is_none()).take(n).collect();
        (free.len() == n).then_some(free)
    }

    fn check_seq(&self, seq: i32) {
        assert!((0..self.limits.n_seq_ids as i32).contains(&seq), "序列号 {seq} 越界");
    }

    pub fn tokenize_text(&self, text: &str) -> Vec<i32> {
        let mut tokens = Vec::new();
        let mut rest = text;
        'outer: while !rest.is_empty() {
            for (piece, id) in &self.merges {
                if rest.starts_with(piece.as_str()) {
                    tokens.push(*id);
                    rest = &rest[piece.len()..];
                    continue 'outer;
                }
            }
            let ch = rest.chars().next().unwrap_or('\u{fffd}');
            tokens.push(ch as i32);
            rest = &rest[ch.len_utf8()..];
        }
        tokens
    }

    /// 不经过任何缓存的参考得分：`sum_{i >= shared} log P(tokens[i] | tokens[..i])`
    pub fn reference_score(tokens: &[i32], shared: usize) -> f64 {
        let mut history = FNV_OFFSET;
        let mut total = 0.0;
        for (i, &t) in tokens.iter().enumerate() {
            if i >= shared {
                total += logprob_from(history, t);
            }
            history = mix(history, t);
        }
        total
    }
}

impl LmBackend for FakeBackend {
    fn limits(&self) -> BackendLimits {
        self.limits
    }

    fn tokenize(&mut self, text: &str) -> Result<Vec<i32>, LlmError> {
        self.counters.tokenize_calls += 1;
        Ok(self.tokenize_text(text))
    }

    fn kv_clear(&mut self) {
        self.counters.kv_clears += 1;
        self.cells.fill(None);
        self.head = 0;
        self.rows.clear();
        self.kept_rows.clear();
    }

    fn kv_seq_rm(&mut self, seq: i32, p0: i32, p1: i32) -> bool {
        self.check_seq(seq);
        for (i, slot) in self.cells.iter_mut().enumerate() {
            let Some(cell) = slot else { continue };
            if cell.pos >= p0 && (p1 < 0 || cell.pos < p1) && cell.seqs.remove(&seq) && cell.seqs.is_empty() {
                *slot = None;
                self.head = self.head.min(i);
            }
        }
        if self.seq_cells(seq).is_empty() {
            self.kept_rows.remove(&seq);
        }
        true
    }

    fn kv_seq_cp(&mut self, src: i32, dst: i32, p0: i32, p1: i32) {
        self.check_seq(src);
        self.check_seq(dst);
        for cell in self.cells.iter_mut().flatten() {
            if cell.pos >= p0 && (p1 < 0 || cell.pos < p1) && cell.seqs.contains(&src) {
                cell.seqs.insert(dst);
            }
        }
        let tokens = self.seq_cells(dst);
        let mut positions: Vec<i32> = tokens.iter().filter_map(|&i| Some(self.cells[i].as_ref()?.pos)).collect();
        positions.dedup();
        assert_eq!(positions.len(), tokens.len(), "序列 {dst} 的同一个位置上有两个单元");
    }

    fn kv_seq_move(&mut self, src: i32, dst: i32) -> Result<(), LlmError> {
        self.counters.kv_moves += 1;
        assert!(src > 0 && dst > 0 && self.seq_cells(0).is_empty() && self.seq_cells(dst).is_empty(), "{src} → {dst}");
        let from = self.seq_cells(src);
        let row = self.kept_rows.get(&src).copied();
        let mut moving: Vec<Cell> = from.iter().filter_map(|&i| self.cells[i].clone()).collect();
        assert!(!moving.is_empty() && moving.iter().all(|cell| cell.seqs.len() == 1), "序列 {src} 的单元不能和别的序列共用");
        self.kv_seq_rm(src, -1, -1);
        let to = self.find_slot(moving.len()).expect("刚空出来这么多");
        for (cell, &i) in moving.iter_mut().zip(&to) {
            cell.seqs = BTreeSet::from([dst]);
            self.cells[i] = Some(cell.clone());
            self.head = i + 1;
        }
        self.kept_rows.extend(row.map(|row| (dst, row)));
        Ok(())
    }

    fn decode(&mut self, batch: &[BatchItem]) -> Result<DecodeOutcome, LlmError> {
        self.counters.decode_calls += 1;
        self.counters.max_batch_tokens = self.counters.max_batch_tokens.max(batch.len());
        let call = self.counters.decode_calls;
        if self.fail_on_decode == Some(call) {
            return Err(LlmError::Backend("测试注入的失败".to_string()));
        }
        if batch.is_empty() || batch.len() > self.limits.n_batch {
            return Err(LlmError::Backend(format!("批大小 {} 超出 n_batch {}", batch.len(), self.limits.n_batch)));
        }
        let wanted = batch.iter().filter(|b| b.want_logits).count();
        self.counters.decodes_without_outputs += usize::from(wanted == 0 && !batch.is_empty());
        if wanted > self.limits.n_outputs_max {
            return Err(LlmError::Backend(format!(
                "请求 {wanted} 行 logits，超出 n_outputs_max {}",
                self.limits.n_outputs_max
            )));
        }
        // 各个序列现在的内容：（单元，到它为止的历史哈希）
        let mut paths: BTreeMap<i32, Vec<(usize, u64)>> = BTreeMap::new();
        for item in batch {
            if item.seq < 0 || item.n_seq < 1 || (item.seq + item.n_seq) as usize > self.limits.n_seq_max {
                return Err(LlmError::Backend(format!("序列号 {} 起的 {} 个越界", item.seq, item.n_seq)));
            }
            for s in seqs_of(item).filter(|s| !paths.contains_key(s)).collect::<Vec<_>>() {
                let mut path: Vec<(usize, u64)> = Vec::new();
                for i in self.seq_cells(s) {
                    let Some(cell) = &self.cells[i] else { continue };
                    let before = path.last().map_or(FNV_OFFSET, |&(_, history)| history);
                    if cell.pos as usize != path.len() || cell.history != mix(before, cell.token) {
                        return Err(LlmError::Backend(format!("序列 {s} 在位置 {} 接不上", cell.pos)));
                    }
                    path.push((i, cell.history));
                }
                paths.insert(s, path);
            }
        }
        let Some(slots) = self.find_slot(batch.len()) else { return Ok(DecodeOutcome::NoKvSlot) };
        let mut placed: Vec<Cell> = Vec::with_capacity(batch.len());
        for (item, &slot) in batch.iter().zip(&slots) {
            let path = paths[&item.seq].clone();
            if let Some(s) = seqs_of(item).find(|s| paths[s] != path) {
                return Err(LlmError::Backend(format!("序列 {} 和 {s} 的内容不同，不能共用一个 token", item.seq)));
            }
            // llama.cpp 要求每条序列的起始位置紧接缓存中的最后位置
            if item.pos < 0 || item.pos as usize != path.len() {
                return Err(LlmError::Backend(format!(
                    "序列 {} 位置不连续：缓存到 {}，本批给出 {}",
                    item.seq,
                    path.len(),
                    item.pos
                )));
            }
            let history = mix(path.last().map_or(FNV_OFFSET, |&(_, history)| history), item.token);
            for s in seqs_of(item) {
                paths.get_mut(&s).expect("上面刚查过").push((slot, history));
            }
            placed.push(Cell { token: item.token, pos: item.pos, seqs: seqs_of(item).collect(), history });
        }
        if let Some((s, path)) = paths.iter().find(|(_, path)| !path.is_sorted()) {
            return Err(LlmError::Backend(format!("序列 {s} 的单元先后和位置不一致: {path:?}")));
        }
        // 先模拟「这一批算到一半时另一线程调用了 cancel」，再像 llama.cpp 那样问中止回调
        if self.cancel_on_decode == Some(call) {
            if let Some(flag) = &self.cancel {
                flag.cancel();
            }
        }
        if let (Some((nth, then)), Some(flag)) = (self.hold_on_decode, &self.cancel) {
            if nth == call {
                flag.hold();
                let flag = Arc::clone(flag);
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    then(&flag);
                });
            }
        }
        let over_budget = self.abort_token_limit.is_some_and(|limit| self.counters.tokens_decoded + batch.len() > limit);
        if over_budget {
            // 「下一次击键」在这一批算到一半时到达：取消记在标记上
            if let Some(flag) = &self.cancel {
                flag.cancel();
            }
        }
        // 与 llama.cpp 一致：一批是否中止只看中止回调问的 `should_abort`（`llama.rs` 的 `abort_trampoline`）。
        // 不可中止区段里它是 false，这一批照常算完，由引擎在这一批之后检查取消。
        // 没有安装取消标记时没有地方记取消，超出时间的那一批直接中止
        let aborted = match &self.cancel {
            Some(flag) => flag.should_abort(),
            None => over_budget,
        };
        if self.abort_on_decode == Some(call) || aborted {
            // 与 llama.cpp 一致：被中止的批不会留在缓存里
            return Ok(DecodeOutcome::Aborted);
        }
        self.rows = batch.iter().zip(&placed).map(|(item, cell)| item.want_logits.then_some(cell.history)).collect();
        for (cell, i) in placed.into_iter().zip(slots) {
            self.cells[i] = Some(cell);
            self.head = i + 1;
        }
        self.counters.tokens_decoded += batch.len();
        Ok(DecodeOutcome::Ok)
    }

    fn logprobs(&mut self, batch_index: usize, targets: &[i32], out: &mut [f64]) -> Result<(), LlmError> {
        let Some(Some(history)) = self.rows.get(batch_index).copied() else {
            return Err(LlmError::Backend(format!("第 {batch_index} 行没有 logits")));
        };
        if out.len() < targets.len() {
            return Err(LlmError::Backend("输出缓冲不足".to_string()));
        }
        for (o, &t) in out.iter_mut().zip(targets) {
            *o = logprob_from(history, t);
        }
        Ok(())
    }

    fn keep_row(&mut self, batch_index: usize, seq: i32) -> Result<bool, LlmError> {
        self.check_seq(seq);
        let Some(Some(history)) = self.rows.get(batch_index).copied() else {
            return Err(LlmError::Backend(format!("第 {batch_index} 行没有 logits")));
        };
        if self.cannot_keep_rows {
            return Ok(false);
        }
        self.kept_rows.insert(seq, history);
        Ok(true)
    }

    fn row_logprobs(&mut self, seq: i32, targets: &[i32], out: &mut [f64]) -> Result<(), LlmError> {
        let Some(&history) = self.kept_rows.get(&seq) else {
            return Err(LlmError::Backend(format!("序列 {seq} 没有留着概率")));
        };
        for (o, &t) in out.iter_mut().zip(targets) {
            *o = logprob_from(history, t);
        }
        Ok(())
    }

    fn install_cancel(&mut self, flag: Arc<CancelFlag>) {
        self.cancel = Some(flag);
    }

    /// 模拟真实后端：释放上下文后 KV 缓存为空（不计入 `kv_clears`）
    fn release_context(&mut self) {
        self.counters.context_releases += 1;
        self.kv_clear();
        self.counters.kv_clears -= 1;
    }

    fn generate(&mut self, prompt: &str, options: &GenerateOptions) -> Result<String, LlmError> {
        self.counters.generate_calls += 1;
        self.last_generate_lora = options.lora_path.clone();
        // 与真实垫片保持一致：生成会释放原打分上下文
        self.release_context();
        if self.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            return Err(LlmError::Cancelled);
        }
        if prompt.is_empty() {
            return match options.fixed_prefix {
                Some(ref prefix) if !prefix.is_empty() => Ok(String::new()),
                _ => Err(LlmError::Backend("prompt 为空".to_string())),
            };
        }
        if let Some(ref lora) = options.lora_path {
            if !lora.is_file() {
                return Err(LlmError::Backend(format!("LoRA 文件不存在: {}", lora.display())));
            }
        }
        match &self.generate_reply {
            Some(reply) => {
                let mut out = reply.clone();
                if let Some(ref stop) = options.stop {
                    if !stop.is_empty() {
                        if let Some(idx) = out.find(stop) {
                            out.truncate(idx);
                        }
                    }
                }
                Ok(out)
            }
            None => Err(LlmError::Unsupported),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 序列 0 上位置 `pos` 的一个 token
    fn one_token(pos: i32) -> [BatchItem; 1] {
        [BatchItem { token: 1, pos, seq: 0, n_seq: 1, want_logits: true }]
    }

    /// 几个序列共用的 token 只占一个单元，撤掉其中一个序列不影响其余的；内容已经分开的序列不能再共用
    #[test]
    fn a_shared_token_takes_one_cell_and_needs_identical_history() {
        let item = |token, pos, seq, n_seq| BatchItem { token, pos, seq, n_seq, want_logits: true };
        let mut backend = FakeBackend::with_default_limits();
        // 0、1、2 共用「7」，1、2 再共用「8」，0 接「9」
        let batch = [item(7, 0, 0, 3), item(9, 1, 0, 1), item(8, 1, 1, 2)];
        assert_eq!(backend.decode(&batch).unwrap(), DecodeOutcome::Ok);
        assert_eq!(backend.cells_used(), 3);
        assert_eq!((backend.seq_tokens(0), backend.seq_tokens(1), backend.seq_tokens(2)), (vec![7, 9], vec![7, 8], vec![7, 8]));
        // 每一行的分布只取决于这个 token 之前的内容
        let mut out = [0.0];
        backend.logprobs(2, &[5], &mut out).unwrap();
        assert!((out[0] - (FakeBackend::reference_score(&[7, 8, 5], 2))).abs() < 1e-12);
        assert!(backend.kv_seq_rm(1, -1, -1));
        assert_eq!(backend.seq_tokens(2), [7, 8]);
        assert_eq!(backend.cells_used(), 3);
        // 序列 0 和 2 在位置 1 已经不同
        assert!(backend.kv_seq_rm(2, 1, -1));
        backend.decode(&[item(6, 1, 2, 1)]).unwrap();
        backend.kv_seq_cp(0, 1, -1, -1);
        assert!(backend.decode(&[item(5, 2, 1, 2)]).is_err());
        // 序列号越界、至少要属于一个序列
        assert!(backend.decode(&[item(5, 2, 7, 2)]).is_err());
        assert!(backend.decode(&[item(5, 2, 0, 0)]).is_err());
    }

    /// 拆成一个个单元再拼起来：拼错了、单元的先后乱了都要报错，不能悄悄给出一个分数
    #[test]
    fn a_reassembled_sequence_must_be_a_real_path_in_cell_order() {
        let item = |token, pos| BatchItem { token, pos, seq: 0, n_seq: 1, want_logits: true };
        let mut backend = FakeBackend::with_default_limits();
        let mut out = [0.0];
        // 单元 0、1 是「7 8」，单元 2、3 是「7 9」，分别由序列 10、11、12、13 占住
        for (first, second, keeper) in [(7, 8, 10), (7, 9, 12)] {
            backend.decode(&[item(first, 0), item(second, 1)]).unwrap();
            for pos in 0..2 {
                backend.kv_seq_cp(0, keeper + pos, pos, pos + 1);
                assert!(backend.keep_row(pos as usize, keeper + pos).unwrap());
            }
            backend.kv_seq_rm(0, -1, -1);
        }
        assert_eq!((backend.seq_cells(10), backend.seq_cells(13)), (vec![0], vec![3]));
        backend.row_logprobs(13, &[5], &mut out).unwrap();
        assert_eq!(out[0], FakeBackend::reference_score(&[7, 9, 5], 2));

        // 拼成「7 9」接着算，与从头算相同
        backend.kv_seq_cp(12, 0, -1, -1);
        backend.kv_seq_cp(13, 0, -1, -1);
        backend.decode(&[item(6, 2)]).unwrap();
        backend.logprobs(0, &[5], &mut out).unwrap();
        assert_eq!(out[0], FakeBackend::reference_score(&[7, 9, 6, 5], 3));
        backend.kv_seq_rm(0, -1, -1);
        // 少了一个位置：接不上
        backend.kv_seq_cp(13, 0, -1, -1);
        assert!(backend.decode(&[item(6, 2)]).is_err());
        backend.kv_seq_rm(0, -1, -1);

        // 去掉「7 8」，把「7 9」依次搬到最前面，概率跟着走；序列清空以后概率就没有了
        backend.kv_seq_rm(10, -1, -1);
        backend.kv_seq_rm(11, -1, -1);
        assert!(backend.row_logprobs(10, &[5], &mut out).is_err());
        backend.kv_seq_move(12, 10).unwrap();
        backend.kv_seq_move(13, 11).unwrap();
        assert_eq!((backend.seq_cells(10), backend.seq_cells(11), backend.cells_used()), (vec![0], vec![1], 2));
        backend.row_logprobs(11, &[5], &mut out).unwrap();
        assert_eq!(out[0], FakeBackend::reference_score(&[7, 9, 5], 2));
        assert!(backend.row_logprobs(13, &[5], &mut out).is_err());

        // 新算的填进了前面空出来的单元：接在它后面的旧单元排在它前面，不能这样用
        backend.kv_seq_rm(10, -1, -1);
        backend.decode(&[item(7, 0)]).unwrap();
        assert_eq!(backend.seq_cells(0), [0]);
        backend.kv_seq_rm(0, -1, -1);
        backend.kv_seq_move(11, 10).unwrap();
        backend.decode(&[item(7, 0)]).unwrap();
        backend.kv_seq_cp(10, 0, -1, -1);
        assert_eq!(backend.seq_cells(0), [1, 0]);
        assert!(backend.decode(&[item(6, 2)]).is_err());
    }

    /// 与 llama.cpp 的中止回调一样，一批是否中止只看 `should_abort`：已取消的请求在不可中止区段里照常算完，
    /// 离开区段后才中止。引擎的测试靠这一点检查不可中止区段（`llama.rs` 的中止回调问的也是它）
    #[test]
    fn decode_aborts_only_when_should_abort_says_so() {
        let mut backend = FakeBackend::with_default_limits();
        let flag = Arc::new(CancelFlag::new());
        backend.install_cancel(Arc::clone(&flag));

        // 请求被取消，但在不可中止区段里：这一批照常算完并进缓存
        flag.begin(flag.ticket());
        flag.cancel();
        flag.set_shielded(true);
        assert!(flag.is_cancelled() && !flag.should_abort());
        assert_eq!(backend.decode(&one_token(0)).unwrap(), DecodeOutcome::Ok);
        assert_eq!(backend.seq_tokens(0).len(), 1);
        // 离开区段：同一个取消让下一批中止，不进缓存
        flag.set_shielded(false);
        assert!(flag.should_abort());
        assert_eq!(backend.decode(&one_token(1)).unwrap(), DecodeOutcome::Aborted);
        assert_eq!(backend.seq_tokens(0).len(), 1);

        // 第 N 次 decode 时另一线程取消：同样只看 should_abort
        flag.begin(flag.ticket());
        backend.cancel_on_decode(1);
        flag.set_shielded(true);
        assert_eq!(backend.decode(&one_token(1)).unwrap(), DecodeOutcome::Ok);
        assert!(flag.is_cancelled());
        flag.set_shielded(false);
        assert_eq!(backend.decode(&one_token(2)).unwrap(), DecodeOutcome::Aborted);

        // 时间到（超出 token 预算）：取消记在标记上，是否中止仍然只看 should_abort
        flag.begin(flag.ticket());
        backend.abort_after_tokens(Some(0));
        flag.set_shielded(true);
        assert_eq!(backend.decode(&one_token(2)).unwrap(), DecodeOutcome::Ok);
        assert!(flag.is_cancelled(), "超出预算的那一批应当在取消标记上记一次取消");
        flag.set_shielded(false);
        assert_eq!(backend.decode(&one_token(3)).unwrap(), DecodeOutcome::Aborted);
        assert_eq!(backend.seq_tokens(0).len(), 3);

        // 新请求领取新票据后，超出预算的那一批同样先记下取消，在区段外整批中止
        flag.begin(flag.ticket());
        assert_eq!(backend.decode(&one_token(3)).unwrap(), DecodeOutcome::Aborted);
        assert_eq!(backend.seq_tokens(0).len(), 3);
        // 取消限制之后恢复正常
        backend.abort_after_tokens(None);
        flag.begin(flag.ticket());
        assert_eq!(backend.decode(&one_token(3)).unwrap(), DecodeOutcome::Ok);
        assert_eq!(backend.seq_tokens(0).len(), 4);
    }
}
