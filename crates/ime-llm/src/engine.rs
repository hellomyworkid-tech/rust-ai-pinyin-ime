//! 与后端无关的打分引擎：把「上文 + 若干候选」变成 token 序列，规划共享前缀与分支的解码批次，
//! 并在多次调用之间复用算过的 token。
//!
//! 记号（与 `ime-ai` 的 `score_candidates_by_lm` 一致）：
//! - `common`：所有候选 token 序列的最长公共前缀长度
//! - `shared = max(1, common)`：每个候选只累加下标 `>= shared` 的 token 的对数概率
//!   （公共前缀部分对所有候选完全相同，比较时可以略去）
//!
//! 一次调用的解码过程：
//! 1. 所有候选要用到的 token 合成一棵前缀树（[`Plan`]），几个候选相同的开头只出现一次
//! 2. 以前算过的都留着（[`PrefixTree`]），这次用得上的不再算：留着的概率直接读，KV 单元接着往下算。
//!    下一次击键的候选大多接着这一次的，所以平常只剩新打出来的那几个字要算
//! 3. 公共前缀里没算过的，每 [`PREFIX_CHUNK_TOKENS`] 个 token 解码一次，每一块都不可中止
//!    （[`CancelFlag::set_shielded`]）：取消在块与块之间生效，算完的块留着。前缀只取决于上文，同一上文下的下一次击键
//!    要的是同一段前缀，所以正在算的那一块不扔掉；否则击键间隔短于一块的解码时间时，快速打字会让前缀永远算不完
//!    （手机上 2 个性能核大约就是这个量级）。代价是取消最多晚一块（≤16 个 token）才生效
//! 4. 候选分支里没算过的，按单批 logits 行数和并行序列数的上限分批算（[`Batch`]）。首选那条分支最先算；每算完一批
//!    就留下一批，后面的没算完就被取消，下一次击键照样能接着用。
//!    这一步可以暂停（[`CancelFlag::hold`]）：手指已经按在下一个键上时，正在算的多半用不上，先停下省电
//!
//! 任何一次 `decode` 都不超过 [`MAX_DECODE_TOKENS`] 个 token（参考实现 `score_naive` 也一样）。
//!
//! 没有可打分 token 的候选（空候选，或者它的 token 序列是其余所有候选的公共前缀）：只要别的候选有可打分的
//! token，它的得分就是 `-inf`，见 [`ScoringEngine::score_tokens`]。

use crate::backend::{BackendLimits, BatchItem, CancelFlag, DecodeOutcome, GenerateOptions, LmBackend};
use crate::text;
use ime_ai::CandidateScores;
use crate::tree::PrefixTree;

/// 可暂停区段的守卫：创建时进入，析构时离开
struct Pausable<'a>(&'a CancelFlag);

impl<'a> Pausable<'a> {
    fn new(flag: &'a CancelFlag) -> Self {
        flag.set_pausable(true);
        Self(flag)
    }
}

impl Drop for Pausable<'_> {
    fn drop(&mut self) {
        self.0.set_pausable(false);
    }
}

/// 不可中止区段的守卫：创建时进入，析构时离开
struct Shield<'a>(&'a CancelFlag);

impl<'a> Shield<'a> {
    fn new(flag: &'a CancelFlag) -> Self {
        flag.set_shielded(true);
        Self(flag)
    }
}

impl Drop for Shield<'_> {
    fn drop(&mut self) {
        self.0.set_shielded(false);
    }
}
use crate::LlmError;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

/// 最近一次打分调用的统计信息（用于观测缓存复用效果与耗时构成）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScoreStats {
    /// 候选数
    pub candidates: usize,
    /// 所有候选的公共 token 前缀长度
    pub common_prefix_tokens: usize,
    /// 以前算过、这次直接用的 token 数（公共前缀和候选分支都算在内，几个候选共同的 token 只算一个）
    pub reused_tokens: usize,
    /// 本次为公共前缀新解码的 token 数
    pub prefix_tokens_decoded: usize,
    /// 本次为各候选分支解码的 token 数（几个候选共同的 token 只算一次），连同以前算过、只是没留概率而重算的
    pub branch_tokens_decoded: usize,
    /// 后端 `decode` 调用次数
    pub decode_calls: usize,
    /// 候选分成几组来算（所有候选要用到的 token 不能同时放下时大于 1）
    pub groups: usize,
    /// 分词耗时（微秒）
    pub tokenize_us: u64,
    /// 公共前缀解码耗时（微秒）
    pub prefix_us: u64,
    /// 候选分支解码耗时（微秒）
    pub branch_us: u64,
    /// 整次调用耗时（微秒）
    pub total_us: u64,
}

/// 公共前缀每次 `decode` 的 token 数上限。
///
/// 每一块都在不可中止区段里解码（见模块文档第 3 步）：取消要等正在算的那一块算完才生效，这一块和之前算完的块
/// 都留在缓存里，下一个请求从那里接着算，算过的不会白算。所以块的大小决定的是前缀阶段的取消最多晚多久生效：
/// 16 个 token 在这台 Mac 上 2 线程约 60 ~ 75 ms。块越大 `decode` 次数越少，但每次击键的取消都可能晚得更多；
/// 整段前缀一次解码的话，取消要等整段算完（25 个新 token 在 2 线程下要 110 ~ 125 ms）。块越小取消越及时，
/// 但 `decode` 次数和每块多算的那一行 logits（见 [`Batch::fill`]）也越多。还不能超过 [`MAX_DECODE_TOKENS`]。
///
/// 击键比一块的解码时间还快时，被取消的请求也会把正在算的那一块算完，前缀照样一块一块推进
/// （测试 `fast_typing_cannot_starve_the_scorer`、`keystrokes_faster_than_one_prefix_chunk_still_make_progress`）。
/// 实测数据与分块对耗时的影响见 `lib.rs` 的「取消与分块」一节。
pub(crate) const PREFIX_CHUNK_TOKENS: usize = 16;

/// 任何一次 `decode` 的 token 数上限。
///
/// ggml 的注意力算子在一次 `decode` 的 token 数达到 64 时换用另一套（分块）内核，算出的 logits 与 63 个以内时
/// 不同（实测 Qwen3-0.6B：63 个以内与逐 token 解码逐位相同，64 个时同一行 logits 最大相差 0.77 nat）。
/// 把每次 `decode` 都压在 63 个以内，得分才不取决于这段文本是一次算完的还是接着缓存算的。
pub(crate) const MAX_DECODE_TOKENS: usize = 63;

/// 两个 token 序列的最长公共前缀长度
pub(crate) fn common_prefix_len(a: &[i32], b: &[i32]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

/// 一组 token 序列的最长公共前缀长度（空集合为 0，单个序列为其自身长度）
pub(crate) fn common_prefix_len_all(seqs: &[Vec<i32>]) -> usize {
    let Some(first) = seqs.first() else { return 0 };
    seqs[1..]
        .iter()
        .fold(first.len(), |acc, s| acc.min(common_prefix_len(first, s)))
}

/// 把一批输入切成若干次 `decode`：每块不超过 `max_items` 个 token、不超过 `max_outputs` 个需要 logits 的 token
pub(crate) fn split_chunks(items: &[BatchItem], max_items: usize, max_outputs: usize) -> Vec<Range<usize>> {
    let max_items = max_items.max(1);
    let max_outputs = max_outputs.max(1);
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let mut outputs = 0usize;
    for (i, item) in items.iter().enumerate() {
        let want = item.want_logits as usize;
        if i > start && (i - start >= max_items || outputs + want > max_outputs) {
            chunks.push(start..i);
            start = i;
            outputs = 0;
        }
        outputs += want;
    }
    if start < items.len() {
        chunks.push(start..items.len());
    }
    chunks
}

/// 从一行 logits 里读一个概率：`target` 的对数概率加到第 `unique` 个去重候选的得分上（`eos` 时加到句末增量上）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Read {
    pub unique: usize,
    pub target: i32,
    pub eos: bool,
}

/// 打分要用到的一个 token，和它之后要读的概率
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Want {
    /// 前一个 token 在同一组里的下标，总比自己的小；`None` 表示这是第一个 token
    pub parent: Option<usize>,
    pub token: i32,
    pub pos: usize,
    pub reads: Vec<Read>,
}

/// 候选的先后：开头相同的挨在一起（最长共同开头相同的排在后面），其余保持原来的先后，第一条仍是第一条。
/// 这就是前缀树的深度优先顺序，所以共用一个 token 的那几条总是连着的
fn branch_order(paths: &[&[i32]]) -> Vec<usize> {
    let mut order: Vec<usize> = Vec::with_capacity(paths.len());
    for (i, path) in paths.iter().enumerate() {
        let shared: Vec<usize> = order.iter().map(|&j| common_prefix_len(path, paths[j])).collect();
        let longest = shared.iter().copied().max().unwrap_or(0);
        let at = shared.iter().rposition(|&n| n == longest).map_or(0, |j| j + 1);
        order.insert(at, i);
    }
    order
}

/// 一次打分调用的规划（纯计算，不触碰后端，也不管哪些 token 已经算过）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub common: usize,
    /// 候选下标 → 去重后的序号；`None` 表示该候选没有可打分的 token
    /// （`uniques` 非空时得分为 `-inf`，否则所有候选都是 0）
    pub cand_to_unique: Vec<Option<usize>>,
    /// 去重后的序号 → 代表它的候选下标
    pub uniques: Vec<usize>,
    /// 要用到的 token。每一组是一棵前缀树，按深度优先排好，前 `common` 个就是公共前缀；
    /// 平常只有一组，放不下的候选分到下一组
    pub groups: Vec<Vec<Want>>,
}

impl Plan {
    #[cfg(test)]
    pub fn new(seqs: &[Vec<i32>], capacity: usize) -> Result<Self, LlmError> {
        let empty_tails: Vec<Vec<i32>> = vec![Vec::new(); seqs.len()];
        Self::new_with_eos(seqs, &empty_tails, capacity)
    }

    /// 构建带可选句末后缀（如 `"。"`）的规划：`common` 与去重只看基础候选 `seqs`，句末后缀 `eos_tails[i]`
    /// 接在候选后面，和候选一起算出 `log P("。" | prefix + cand)`。`capacity`：一组最多几个 token
    pub fn new_with_eos(
        seqs: &[Vec<i32>],
        eos_tails: &[Vec<i32>],
        capacity: usize,
    ) -> Result<Self, LlmError> {
        if seqs.iter().any(|s| s.is_empty()) || eos_tails.len() != seqs.len() {
            return Err(LlmError::Tokenize("分词结果为空序列".to_string()));
        }
        let common = common_prefix_len_all(seqs);
        let shared = common.max(1);

        let mut index: HashMap<(&[i32], &[i32]), usize> = HashMap::new();
        let mut uniques = Vec::new();
        let mut cand_to_unique = Vec::with_capacity(seqs.len());
        for (i, s) in seqs.iter().enumerate() {
            if s.len() <= shared {
                cand_to_unique.push(None);
                continue;
            }
            let u = *index.entry((s.as_slice(), eos_tails[i].as_slice())).or_insert_with(|| {
                uniques.push(i);
                uniques.len() - 1
            });
            cand_to_unique.push(Some(u));
        }

        // 每个候选（连同句末后缀）的 token；最后一个只被预测，不需要解码
        let full: Vec<Vec<i32>> = uniques.iter().map(|&c| [&seqs[c][..], &eos_tails[c][..]].concat()).collect();
        let paths: Vec<&[i32]> = full.iter().map(|f| &f[..f.len() - 1]).collect();
        let needed = paths.iter().map(|p| p.len()).max().unwrap_or(0);
        if needed > capacity {
            return Err(LlmError::ContextOverflow { needed, capacity });
        }
        let mut groups: Vec<Vec<Want>> = Vec::new();
        let mut last: Vec<usize> = Vec::new(); // 上一个候选的各个 token 在当前这一组里的下标
        for u in branch_order(&paths) {
            let path = paths[u];
            let same = groups.last().map_or(0, |group| {
                path.iter().zip(&last).take_while(|(&token, &i)| token == group[i].token).count()
            });
            if groups.last().is_some_and(|group| group.len() + path.len() - same <= capacity) {
                last.truncate(same);
            } else {
                last.clear();
                groups.push(Vec::new());
            }
            let group = groups.last_mut().expect("上面刚保证过至少有一组");
            for (pos, &token) in path.iter().enumerate().skip(last.len()) {
                group.push(Want { parent: last.last().copied(), token, pos, reads: Vec::new() });
                last.push(group.len() - 1);
            }
            for (next, &target) in full[u].iter().enumerate().skip(shared) {
                let eos = next >= seqs[uniques[u]].len();
                group[last[next - 1]].reads.push(Read { unique: u, target, eos });
            }
        }
        Ok(Self { common, cand_to_unique, uniques, groups })
    }
}

/// 一次 `decode` 的输入。
///
/// 几条分支在这一批里共同的开头只算一次：那个 token 属于连续几个序列（[`BatchItem::n_seq`]）。例如公共前缀之后
/// 剩下「今天天」「今天添」「今日」三条，解码的是 今(0..3) 天(0..2) 天(0) 添(1) 日(2)。
#[derive(Debug, Default)]
struct Batch {
    items: Vec<BatchItem>,
    /// 与 `items` 一一对应：是这一组的第几个 [`Want`]
    wants: Vec<usize>,
    /// 每个序列接在前缀树的哪个节点后面
    after: Vec<Option<usize>>,
}

impl Batch {
    /// 从 `todo` 开头起，在上限以内尽量多拿几个。`nodes`：各个 [`Want`] 在前缀树里的编号，没算过的是 `None`
    fn fill(todo: &[usize], wants: &[Want], nodes: &[Option<usize>], max_items: usize, limits: &BackendLimits) -> Self {
        let mut batch = Self::default();
        let mut parents: Vec<Option<usize>> = Vec::new(); // 与 `items` 一一对应：前一个 token 在这一批里的下标
        let mut outputs = 0;
        for &i in todo {
            let want = &wants[i];
            // 前一个 token 没算过的话，它就在这一批里：先后是深度优先的
            let parent = want.parent.filter(|&p| nodes[p].is_none());
            let parent = parent.and_then(|p| batch.wants.iter().rposition(|&w| w == p));
            // 正好接在刚放进去的那个后面就沿用它的序列，否则另开一个
            let extends = parent.is_some() && parent == batch.items.len().checked_sub(1);
            let want_logits = !want.reads.is_empty();
            let fits = batch.items.len() < max_items
                && outputs + usize::from(want_logits) <= limits.n_outputs_max
                && batch.after.len() + usize::from(!extends) <= limits.n_seq_max;
            if !fits && !batch.items.is_empty() {
                break;
            }
            if !extends {
                let mut above = parent;
                while let Some(p) = above {
                    batch.items[p].n_seq += 1;
                    above = parents[p];
                }
                batch.after.push(match parent {
                    Some(p) => batch.after[batch.items[p].seq as usize],
                    None => want.parent.and_then(|p| nodes[p]),
                });
            }
            let seq = batch.after.len() as i32 - 1;
            batch.items.push(BatchItem { token: want.token, pos: want.pos as i32, seq, n_seq: 1, want_logits });
            batch.wants.push(i);
            parents.push(parent);
            outputs += usize::from(want_logits);
        }
        // 每一批至少要一行 logits，哪怕没人读（公共前缀靠前的几块就是这样）。llama.cpp 为「没有任何输出行」的一批
        // 构建的计算图布局不同，会多写脏约 1 MiB 的计算缓冲（tools/eval 默认用例集的峰值 phys_footprint 实测：
        // Qwen2.5-0.5B 70.5 → 71.4 MiB，Qwen3-0.6B 94.9 → 96.0 MiB）；多算一行之后峰值回到不分块时的水平
        // （70.3 / 94.8 MiB），冷缓存耗时比不请求时多 1% ~ 2%，与不分块时持平
        if let Some(last) = batch.items.last_mut().filter(|_| outputs == 0) {
            last.want_logits = true;
        }
        batch
    }
}

/// 各去重候选的得分和句末增量
struct Totals {
    scores: Vec<f64>,
    eos_deltas: Vec<f64>,
}

/// 从哪里读一行概率：以前算过的在前缀树的第几个节点，刚算完的是那一批里的第几个
enum Row {
    Kept(usize),
    Fresh(usize),
}

pub(crate) struct ScoringEngine<B: LmBackend> {
    backend: B,
    limits: BackendLimits,
    /// 算过的 token。第 `i` 个节点的 KV 单元由序列 `n_seq_max + i` 占住（那个序列里只有它一个），
    /// 概率也留在这个序列号名下。序列 `0..n_seq_max` 只在解码时临时拼出要接着算的那几条路径，算完就清空
    tree: PrefixTree,
    /// 最多留几个 token
    capacity: usize,
    /// KV 状态未知，下次使用前必须整体清空
    dirty: bool,
    cancel: Arc<CancelFlag>,
    stats: ScoreStats,
}

impl<B: LmBackend> ScoringEngine<B> {
    pub fn new(mut backend: B, cancel: Arc<CancelFlag>) -> Self {
        backend.install_cancel(Arc::clone(&cancel));
        let limits = backend.limits();
        // 留出 `n_seq_max` 个单元：只为概率重算的 token 要临时占用，一批里每个都单独占一个序列
        let capacity = limits.n_ctx.min(limits.n_seq_ids).saturating_sub(limits.n_seq_max);
        Self { backend, limits, tree: PrefixTree::default(), capacity, dirty: true, cancel, stats: ScoreStats::default() }
    }

    pub fn limits(&self) -> BackendLimits {
        self.limits
    }

    pub fn stats(&self) -> ScoreStats {
        self.stats
    }

    #[cfg(test)]
    pub fn backend(&self) -> &B {
        &self.backend
    }

    #[cfg(test)]
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// 丢弃跨调用的 KV 缓存（下次调用从头解码）
    pub fn invalidate(&mut self) {
        self.tree.nodes.clear();
        self.dirty = true;
    }

    /// 释放后端的推理上下文（KV 缓存与计算缓冲），保留模型。缓存记录随之作废，下次打分从头解码
    pub fn release_context(&mut self) {
        self.invalidate();
        self.backend.release_context();
    }

    /// 提前重建后端的推理上下文（不重建也行：下一次解码时后端会自动重建）
    pub fn restore_context(&mut self) -> Result<(), LlmError> {
        self.backend.restore_context()
    }

    /// 用同一个模型执行单序列贪心生成（可选挂载 LoRA）。
    /// 生成前会清空跨调用的打分 KV 缓存记录，确保下一次 `score` 干净重建。
    pub fn generate(&mut self, prompt: &str, options: &GenerateOptions) -> Result<String, LlmError> {
        if self.cancel.is_cancelled() {
            return Err(LlmError::Cancelled);
        }
        self.cancel.set_shielded(false);
        self.invalidate();
        let result = self.backend.generate(prompt, options);
        self.invalidate();
        result
    }

    /// 按 `text` 模块的规则构造每个候选的打分文本并整体分词。
    /// 前缀用进程内版本 [`text::lm_scoring_prefix_inprocess`]：长上文的窗口起点对齐到分句处
    /// （用户连续上屏时，新前缀以上一次的前缀开头，KV 缓存才接得上），英文上文末尾的空格保留一个。
    pub fn tokenize_candidates<S: AsRef<str>>(
        &mut self,
        context: &str,
        candidates: &[S],
    ) -> Result<Vec<Vec<i32>>, LlmError> {
        let prefix = text::lm_scoring_prefix_inprocess(context);
        let mut seqs = Vec::with_capacity(candidates.len());
        for c in candidates {
            let tokens = self.backend.tokenize(&text::lm_scoring_text(&prefix, c.as_ref()))?;
            if tokens.is_empty() {
                return Err(LlmError::Tokenize("分词结果为空序列".to_string()));
            }
            seqs.push(tokens);
        }
        Ok(seqs)
    }

    /// 批量打分：几个候选相同的开头只解码一次，以前算过的直接用
    pub fn score<S: AsRef<str>>(&mut self, context: &str, candidates: &[S]) -> Result<Vec<f64>, LlmError> {
        self.score_for_choice(context, candidates, false).map(|scores| scores.log_likelihood)
    }

    /// 选词用的打分：[`Self::score`] 的对数似然，加上每个候选的词元数；`sentence_end` 为 `true` 时在同一次批解码里
    /// 多算句末闭合分 `log P("。" | prefix + candidates[i])`（每个候选只多解 1 个 token，已经以句末标点结尾的不算，记 0）。
    pub fn score_for_choice<S: AsRef<str>>(
        &mut self,
        context: &str,
        candidates: &[S],
        sentence_end: bool,
    ) -> Result<CandidateScores, LlmError> {
        let started = Instant::now();
        self.stats = ScoreStats { candidates: candidates.len(), ..ScoreStats::default() };
        if candidates.is_empty() {
            return Ok(CandidateScores::default());
        }
        self.check_cancel()?;
        let seqs = self.tokenize_candidates(context, candidates)?;
        let tails = if sentence_end {
            self.tokenize_sentence_ends(context, candidates, &seqs)?
        } else {
            vec![Vec::new(); seqs.len()]
        };
        self.stats.tokenize_us = started.elapsed().as_micros() as u64;
        let result = self.score_tokens_with_eos(&seqs, &tails);
        self.stats.total_us = started.elapsed().as_micros() as u64;
        let (log_likelihood, ends) = result?;
        let common = self.stats.common_prefix_tokens;
        Ok(CandidateScores {
            log_likelihood,
            sentence_end: sentence_end.then_some(ends),
            token_counts: Some(seqs.iter().map(|s| s.len().saturating_sub(common)).collect()),
        })
    }

    /// 每个候选后面写上「。」时多出来的 token。已经以句末标点结尾的、空的，和加上「。」会改变前面切法的，返回空
    fn tokenize_sentence_ends<S: AsRef<str>>(
        &mut self,
        context: &str,
        candidates: &[S],
        seqs: &[Vec<i32>],
    ) -> Result<Vec<Vec<i32>>, LlmError> {
        let prefix = text::lm_scoring_prefix_inprocess(context);
        let mut tails = Vec::with_capacity(candidates.len());
        for (candidate, seq) in candidates.iter().zip(seqs) {
            let candidate = candidate.as_ref();
            let last = candidate.trim_end().chars().next_back();
            let closed = last.is_none_or(|ch| matches!(ch, '。' | '！' | '？' | '.' | '!' | '?'));
            let mut tail = Vec::new();
            if !closed {
                let with_period = format!("{candidate}。");
                let tokens = self.backend.tokenize(&text::lm_scoring_text(&prefix, &with_period))?;
                if let Some(rest) = tokens.strip_prefix(seq.as_slice()) {
                    tail = rest.to_vec();
                }
            }
            tails.push(tail);
        }
        Ok(tails)
    }

    /// 参考实现：每个候选都清空 KV、从头单独解码。结果应与 [`Self::score`] 在数值误差内一致，仅用于校验与对比
    /// （实测的误差范围见 `lib.rs` 的「数值一致性」一节）。
    pub fn score_naive<S: AsRef<str>>(&mut self, context: &str, candidates: &[S]) -> Result<Vec<f64>, LlmError> {
        let started = Instant::now();
        self.stats = ScoreStats { candidates: candidates.len(), ..ScoreStats::default() };
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        self.check_cancel()?;
        let seqs = self.tokenize_candidates(context, candidates)?;
        self.stats.tokenize_us = started.elapsed().as_micros() as u64;
        let result = self.score_tokens_naive(&seqs);
        self.stats.total_us = started.elapsed().as_micros() as u64;
        result
    }

    /// 对已分词的候选打分。
    ///
    /// 没有可打分 token 的候选（长度不超过 `shared`：空候选，或者它的 token 序列是其余所有候选的公共前缀）
    /// 得 `-inf`，前提是至少有一个候选有可打分的 token。这样的候选没有任何 token 参与比较，若记 0 分，
    /// 它会高于所有其它候选（对数概率之和恒不大于 0）而必然胜出，与上文无关；`-inf` 表示「不能选它」。
    /// 只有一个候选、或所有候选完全相同时没有可比较的 token，全部返回 0。
    ///
    /// `eos_tails[i]` 是第 `i` 个候选后面的句末 token，它们的对数概率单独累加，返回 `(得分, 句末增量)`。
    pub fn score_tokens_with_eos(
        &mut self,
        seqs: &[Vec<i32>],
        eos_tails: &[Vec<i32>],
    ) -> Result<(Vec<f64>, Vec<f64>), LlmError> {
        let plan = Plan::new_with_eos(seqs, eos_tails, self.capacity)?;
        self.stats.common_prefix_tokens = plan.common;
        self.stats.groups = plan.groups.len();
        if plan.uniques.is_empty() {
            // 只有一个候选，或所有候选完全相同：没有可比较的 token
            return Ok((vec![0.0; seqs.len()], vec![0.0; seqs.len()]));
        }
        if self.dirty {
            self.backend.kv_clear();
            self.dirty = false;
        }
        let n = plan.uniques.len();
        let mut totals = Totals { scores: vec![0.0; n], eos_deltas: vec![0.0; n] };
        for wants in &plan.groups {
            self.run_group(plan.common, wants, &mut totals)?;
        }
        let per_candidate = |totals: &[f64], none: f64| -> Vec<f64> {
            plan.cand_to_unique.iter().map(|u| u.map_or(none, |u| totals[u])).collect()
        };
        Ok((per_candidate(&totals.scores, f64::NEG_INFINITY), per_candidate(&totals.eos_deltas, 0.0)))
    }

    pub fn score_tokens_naive(&mut self, seqs: &[Vec<i32>]) -> Result<Vec<f64>, LlmError> {
        if seqs.iter().any(|s| s.is_empty()) {
            return Err(LlmError::Tokenize("分词结果为空序列".to_string()));
        }
        let common = common_prefix_len_all(seqs);
        let shared = common.max(1);
        self.stats.common_prefix_tokens = common;
        if seqs.iter().all(|s| s.len() <= shared) {
            // 只有一个候选，或所有候选完全相同：没有可比较的 token
            return Ok(vec![0.0; seqs.len()]);
        }
        self.invalidate();
        let t_branch = Instant::now();
        let chunk_items = self.limits.n_batch.min(MAX_DECODE_TOKENS);
        let mut scores = Vec::with_capacity(seqs.len());
        let mut out = [0.0f64; 1];
        for seq in seqs {
            if seq.len() <= shared {
                // 没有可打分的 token，而别的候选有：不能选它（与 `score_tokens` 相同）
                scores.push(f64::NEG_INFINITY);
                continue;
            }
            if seq.len() - 1 > self.limits.n_ctx {
                return Err(LlmError::ContextOverflow { needed: seq.len() - 1, capacity: self.limits.n_ctx });
            }
            self.backend.kv_clear();
            let items: Vec<BatchItem> = (0..seq.len() - 1)
                .map(|i| BatchItem { token: seq[i], pos: i as i32, seq: 0, n_seq: 1, want_logits: i + 1 >= shared })
                .collect();
            let mut total = 0.0f64;
            for range in split_chunks(&items, chunk_items, self.limits.n_outputs_max) {
                self.check_cancel()?;
                let chunk = &items[range.clone()];
                match self.decode(chunk)? {
                    DecodeOutcome::Ok => {}
                    DecodeOutcome::Aborted => return Err(LlmError::Cancelled),
                    DecodeOutcome::NoKvSlot => {
                        return Err(LlmError::ContextOverflow { needed: seq.len() - 1, capacity: self.limits.n_ctx })
                    }
                }
                self.stats.branch_tokens_decoded += chunk.len();
                for (row, item) in chunk.iter().enumerate() {
                    if item.want_logits {
                        let target = seq[item.pos as usize + 1];
                        self.checked(|backend| backend.logprobs(row, &[target], &mut out))?;
                        total += out[0];
                    }
                }
            }
            scores.push(total);
        }
        self.stats.branch_us = t_branch.elapsed().as_micros() as u64;
        self.stats.groups = seqs.len();
        Ok(scores)
    }

    fn check_cancel(&self) -> Result<(), LlmError> {
        if self.cancel.is_cancelled() {
            Err(LlmError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// 后端报错意味着 KV 状态未知：全部作废后再把错误交给调用方
    fn checked<T>(&mut self, call: impl FnOnce(&mut B) -> Result<T, LlmError>) -> Result<T, LlmError> {
        let result = call(&mut self.backend);
        if result.is_err() {
            self.invalidate();
        }
        result
    }

    fn decode(&mut self, batch: &[BatchItem]) -> Result<DecodeOutcome, LlmError> {
        self.stats.decode_calls += 1;
        self.checked(|backend| backend.decode(batch))
    }

    /// 前缀树的第 `node` 个节点由哪个序列占住
    fn keeper(&self, node: usize) -> i32 {
        (self.limits.n_seq_max + node) as i32
    }

    /// 各个要用到的 token 在前缀树里的编号，没算过的是 `None`
    fn locate(&mut self, wants: &[Want]) -> Vec<Option<usize>> {
        let mut nodes: Vec<Option<usize>> = Vec::with_capacity(wants.len());
        for want in wants {
            let node = match want.parent.map(|p| nodes[p]) {
                Some(None) => None, // 前一个 token 都没算过
                parent => self.tree.find(parent.flatten(), want.token),
            };
            nodes.push(node);
        }
        nodes
    }

    /// 腾地方：只留下最近用到的 `keep` 个 token（这一轮用到的都留），依次搬到最前面。
    /// 不留空位给新算的去填，单元的先后才和 token 的先后一致，见 [`PrefixTree`]
    fn make_room(&mut self, keep: usize) -> Result<(), LlmError> {
        let before = self.tree.nodes.len();
        let kept = self.tree.make_room(keep);
        for node in (0..before).filter(|node| kept.binary_search(node).is_err()) {
            self.backend.kv_seq_rm(self.keeper(node), -1, -1);
        }
        for (to, from) in kept.into_iter().enumerate().filter(|(to, from)| to != from) {
            let (from, to) = (self.keeper(from), self.keeper(to));
            self.checked(|backend| backend.kv_seq_move(from, to))?;
        }
        Ok(())
    }

    fn run_group(&mut self, common: usize, wants: &[Want], totals: &mut Totals) -> Result<(), LlmError> {
        // ---- 1. 以前算过的：直接读留着的概率
        self.tree.begin_round();
        let mut nodes = self.locate(wants);
        let missing = nodes.iter().filter(|node| node.is_none()).count();
        if self.tree.nodes.len() + missing > self.capacity {
            // 去掉一半，不是正好够用就停：每腾一次都要搬动留下的，不能每次击键都来一遍
            self.make_room((self.capacity / 2).saturating_sub(missing))?;
            nodes = self.locate(wants);
        }
        let mut todo = Vec::new();
        let mut rows_only = Vec::new();
        for (i, want) in wants.iter().enumerate() {
            match nodes[i] {
                None => todo.push(i),
                Some(node) if want.reads.is_empty() || self.tree.nodes[node].has_row => {
                    self.stats.reused_tokens += 1;
                    self.read(Row::Kept(node), &want.reads, totals)?;
                }
                Some(_) => rows_only.push(i),
            }
        }
        let prefix_len = todo.partition_point(|&i| i < common);
        // 算过、只是当时没留概率的，要重算一遍才有（很少见：千分之一左右）。它们占的单元用完就还，
        // 排在最后才不会在新算的中间留下空位
        todo.extend(rows_only);
        let (prefix, branches) = todo.split_at(prefix_len);

        // ---- 2. 公共前缀：每一块都算完才响应取消
        let started = Instant::now();
        let mut left = prefix;
        while !left.is_empty() {
            let n = self.step(left, wants, &mut nodes, PREFIX_CHUNK_TOKENS, true, totals)?;
            self.stats.prefix_tokens_decoded += n;
            left = &left[n..];
        }
        self.stats.prefix_us += started.elapsed().as_micros() as u64;

        // ---- 3. 候选分支：可以中途取消和暂停
        let started = Instant::now();
        let mut left = branches;
        while !left.is_empty() {
            let n = self.step(left, wants, &mut nodes, MAX_DECODE_TOKENS, false, totals)?;
            self.stats.branch_tokens_decoded += n;
            left = &left[n..];
        }
        self.stats.branch_us += started.elapsed().as_micros() as u64;
        Ok(())
    }

    /// 从 `todo` 开头起算一批：拼出要接着算的那几条路径，解码，新算的留下，读出要的概率。返回算了几个 token
    fn step(
        &mut self,
        todo: &[usize],
        wants: &[Want],
        nodes: &mut [Option<usize>],
        max_items: usize,
        shielded: bool,
        totals: &mut Totals,
    ) -> Result<usize, LlmError> {
        let batch = Batch::fill(todo, wants, nodes, max_items.min(self.limits.n_batch), &self.limits);
        let mut above: Vec<usize> = Vec::new();
        for (seq, &after) in (0..).zip(&batch.after) {
            // 和上一个序列相同的开头整段共享，其余逐个接上
            let path = self.tree.path(after);
            let same = path.iter().zip(&above).take_while(|(a, b)| a == b).count();
            if same > 0 {
                self.backend.kv_seq_cp(seq - 1, seq, 0, same as i32);
            }
            for &node in &path[same..] {
                self.backend.kv_seq_cp(self.keeper(node), seq, -1, -1);
            }
            above = path;
        }
        let result = self.decode_until_done(&batch.items, shielded);
        if result.is_ok() {
            for (row, (&i, item)) in batch.wants.iter().zip(&batch.items).enumerate() {
                let want = &wants[i];
                let node = match nodes[i] {
                    Some(node) => node, // 以前算过，这次只要它的概率
                    None => {
                        let node = self.tree.insert(want.parent.and_then(|p| nodes[p]), want.token);
                        self.backend.kv_seq_cp(item.seq, self.keeper(node), item.pos, item.pos + 1);
                        nodes[i] = Some(node);
                        node
                    }
                };
                if !want.reads.is_empty() {
                    let keeper = self.keeper(node);
                    let kept = self.checked(|backend| backend.keep_row(row, keeper))?;
                    self.tree.nodes[node].has_row = kept;
                    self.read(if kept { Row::Kept(node) } else { Row::Fresh(row) }, &want.reads, totals)?;
                }
            }
        }
        for seq in 0..batch.after.len() {
            self.backend.kv_seq_rm(seq as i32, -1, -1);
        }
        result.map(|()| batch.items.len())
    }

    /// 解码一批。`shielded`：算完才响应取消；否则可以中途取消，也可以暂停，继续之后把这一批重算一遍。
    /// 被中止的一批由后端撤掉
    fn decode_until_done(&mut self, items: &[BatchItem], shielded: bool) -> Result<(), LlmError> {
        let cancel = Arc::clone(&self.cancel);
        loop {
            if !shielded {
                cancel.wait_while_held();
            }
            if cancel.is_cancelled() {
                return Err(LlmError::Cancelled);
            }
            let outcome = if shielded {
                let _shield = Shield::new(&cancel);
                self.decode(items)?
            } else {
                let _pausable = Pausable::new(&cancel);
                self.decode(items)?
            };
            match outcome {
                DecodeOutcome::Ok => return Ok(()),
                // 不可中止区段里真后端不会中止，只有测试注入的 `abort_on_decode` 会
                DecodeOutcome::Aborted if shielded => return Err(LlmError::Cancelled),
                DecodeOutcome::Aborted => {}
                DecodeOutcome::NoKvSlot => {
                    // 留下的加上新算的不超过 `capacity`，不会走到这里
                    self.invalidate();
                    return Err(LlmError::Backend("KV 单元不够".to_string()));
                }
            }
        }
    }

    /// 读一行概率，加到各个候选的得分上
    fn read(&mut self, row: Row, reads: &[Read], totals: &mut Totals) -> Result<(), LlmError> {
        if reads.is_empty() {
            return Ok(());
        }
        let targets: Vec<i32> = reads.iter().map(|r| r.target).collect();
        let mut out = vec![0.0f64; targets.len()];
        match row {
            Row::Kept(node) => {
                let keeper = self.keeper(node);
                self.checked(|backend| backend.row_logprobs(keeper, &targets, &mut out))?
            }
            Row::Fresh(row) => self.checked(|backend| backend.logprobs(row, &targets, &mut out))?,
        }
        for (read, lp) in reads.iter().zip(&out) {
            let total = if read.eos { &mut totals.eos_deltas } else { &mut totals.scores };
            total[read.unique] += lp;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeBackend;
    use crate::text::LM_SCORE_PROMPT_PREFIX;

    fn limits(n_ctx: usize, n_seq_max: usize, n_outputs_max: usize) -> BackendLimits {
        BackendLimits { n_ctx, n_batch: n_ctx, n_seq_max, n_outputs_max, n_seq_ids: 1024 }
    }

    fn engine_with(backend: FakeBackend) -> ScoringEngine<FakeBackend> {
        ScoringEngine::new(backend, Arc::new(CancelFlag::new()))
    }

    fn default_engine() -> ScoringEngine<FakeBackend> {
        engine_with(FakeBackend::with_default_limits())
    }

    /// 不经过引擎、不经过任何缓存的期望得分
    fn reference(engine: &ScoringEngine<FakeBackend>, context: &str, candidates: &[&str]) -> Vec<f64> {
        let prefix = text::lm_scoring_prefix_inprocess(context);
        let seqs: Vec<Vec<i32>> = candidates
            .iter()
            .map(|c| engine.backend().tokenize_text(&text::lm_scoring_text(&prefix, c)))
            .collect();
        let shared = common_prefix_len_all(&seqs).max(1);
        // 没有可打分 token 的候选：别的候选有可打分的 token 时是 -inf，否则大家都是 0
        let empty = if seqs.iter().any(|s| s.len() > shared) { f64::NEG_INFINITY } else { 0.0 };
        seqs.iter()
            .map(|s| if s.len() <= shared { empty } else { FakeBackend::reference_score(s, shared) })
            .collect()
    }

    fn assert_scores_eq(actual: &[f64], expected: &[f64]) {
        assert_eq!(actual.len(), expected.len());
        for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
            // `a == e` 覆盖两边都是 -inf 的情况（相减得 NaN）
            assert!(a == e || (a - e).abs() < 1e-9, "候选 {i}: 实际 {a}，期望 {e}\n实际 {actual:?}\n期望 {expected:?}");
        }
    }

    /// 调用结束后：解码用的序列都空了；前缀树的第 `i` 个节点就在第 `i` 个单元里，由它自己的序列占住，再没有别的
    fn assert_clean_state(engine: &ScoringEngine<FakeBackend>) {
        let backend = engine.backend();
        for s in 0..backend.limits().n_seq_max as i32 {
            assert!(backend.seq_cells(s).is_empty(), "序列 {s} 未清理");
        }
        for (i, node) in engine.tree.nodes.iter().enumerate() {
            let keeper = engine.keeper(i);
            assert_eq!((backend.seq_cells(keeper), backend.seq_tokens(keeper)), (vec![i], vec![node.token]));
        }
        assert_eq!(backend.cells_used(), engine.tree.nodes.len());
        assert!(engine.tree.nodes.len() <= engine.capacity);
    }

    /// 「上文 + 候选」开头有几个 token 留着
    fn kept(engine: &ScoringEngine<FakeBackend>, context: &str, candidate: &str) -> usize {
        let text = text::lm_scoring_text(&text::lm_scoring_prefix_inprocess(context), candidate);
        let mut last = None;
        let tokens = engine.backend().tokenize_text(&text);
        let known = tokens.iter().take_while(|&&token| {
            let node = engine.tree.nodes.iter().position(|n| n.parent == last && n.token == token);
            last = node;
            node.is_some()
        });
        known.count()
    }

    const PROMPT_TOKENS: usize = 10; // 假分词器按字符切分，引导语共 10 个字符

    #[test]
    fn prompt_prefix_length_assumption_holds() {
        assert_eq!(LM_SCORE_PROMPT_PREFIX.chars().count(), PROMPT_TOKENS);
    }

    #[test]
    fn common_prefix_helpers() {
        assert_eq!(common_prefix_len(&[1, 2, 3], &[1, 2, 4]), 2);
        assert_eq!(common_prefix_len(&[1, 2], &[1, 2, 4]), 2);
        assert_eq!(common_prefix_len(&[], &[1]), 0);
        assert_eq!(common_prefix_len_all(&[]), 0);
        assert_eq!(common_prefix_len_all(&[vec![7, 8, 9]]), 3);
        assert_eq!(common_prefix_len_all(&[vec![7, 8, 9], vec![7, 8], vec![7, 8, 1]]), 2);
        assert_eq!(common_prefix_len_all(&[vec![1], vec![2]]), 0);
    }

    #[test]
    fn split_chunks_respects_both_caps() {
        let item = |want| BatchItem { token: 1, pos: 0, seq: 0, n_seq: 1, want_logits: want };
        // 只有最后一个需要 logits：只受 token 数限制
        let mut items = vec![item(false); 9];
        items.push(item(true));
        assert_eq!(split_chunks(&items, 4, 1), vec![0..4, 4..8, 8..10]);
        // 全部需要 logits：受行数限制
        let items = vec![item(true); 7];
        assert_eq!(split_chunks(&items, 100, 3), vec![0..3, 3..6, 6..7]);
        assert_eq!(split_chunks(&items, 2, 3), vec![0..2, 2..4, 4..6, 6..7]);
        assert!(split_chunks(&[], 4, 4).is_empty());
        // 上限为 0 时按 1 处理，不会死循环
        assert_eq!(split_chunks(&items[..2], 0, 0), vec![0..1, 1..2]);
    }

    #[test]
    fn plan_dedups_and_skips_candidates_without_scored_tokens() {
        let seqs = vec![
            vec![1, 2, 3, 4],    // 分支长度 1
            vec![1, 2, 5],       // 只差最后一个 token：不需要分支
            vec![1, 2, 3, 4],    // 与第 0 个重复
            vec![1, 2],          // 等于公共前缀：没有可打分的 token
            vec![1, 2, 6, 7, 8], // 分支长度 2
        ];
        let plan = Plan::new(&seqs, 64).unwrap();
        assert_eq!(plan.common, 2);
        assert_eq!(plan.uniques, vec![0, 1, 4]);
        assert_eq!(plan.cand_to_unique, vec![Some(0), Some(1), Some(0), None, Some(2)]);
        assert_eq!(plan.groups.len(), 1);
        assert_eq!(tokens(&plan.groups[0]), [(1, 0, None), (2, 1, Some(0)), (3, 2, Some(1)), (6, 2, Some(1)), (7, 3, Some(3))]);
        assert_eq!(
            reads(&plan.groups[0]),
            [vec![], vec![(0, 3), (1, 5), (2, 6)], vec![(0, 4)], vec![(2, 7)], vec![(2, 8)]]
        );
    }

    /// 一组里要用到的 token：(token, 位置, 前一个的下标)
    fn tokens(group: &[Want]) -> Vec<(i32, usize, Option<usize>)> {
        group.iter().map(|w| (w.token, w.pos, w.parent)).collect()
    }

    /// 每个 token 之后读哪些概率：(去重序号, 目标 token)
    fn reads(group: &[Want]) -> Vec<Vec<(usize, i32)>> {
        group.iter().map(|w| w.reads.iter().map(|r| (r.unique, r.target)).collect()).collect()
    }

    /// 一批里解码的内容：(token, 位置, 属于哪几个序列)
    fn layout(batch: &Batch) -> Vec<(i32, i32, Range<i32>)> {
        batch.items.iter().map(|it| (it.token, it.pos, it.seq..it.seq + it.n_seq)).collect()
    }

    #[test]
    fn plan_wants_the_shared_beginning_of_some_candidates_once() {
        // 0、2、3 都以「10 11」开头，其中 0 和 2 只差最后一个 token；4 是 0 的开头；1 与它们都不同
        let seqs = vec![
            vec![1, 10, 11, 12, 20],
            vec![1, 30, 31],
            vec![1, 10, 11, 12, 21],
            vec![1, 10, 11, 13, 22],
            vec![1, 10, 11],
        ];
        let plan = Plan::new(&seqs, 64).unwrap();
        assert_eq!((plan.common, plan.groups.len()), (1, 1));
        // 首选最先；共用的 token 排在接在它后面的 token 之前
        let one = [(1, 0, None), (10, 1, Some(0)), (11, 2, Some(1)), (12, 3, Some(2)), (13, 3, Some(2)), (30, 1, Some(0))];
        assert_eq!(tokens(&plan.groups[0]), one);
        assert_eq!(
            reads(&plan.groups[0]),
            [
                vec![(0, 10), (2, 10), (3, 10), (4, 10), (1, 30)],
                vec![(0, 11), (2, 11), (3, 11), (4, 11)],
                vec![(0, 12), (2, 12), (3, 13)],
                vec![(0, 20), (2, 21)],
                vec![(3, 22)],
                vec![(1, 31)],
            ]
        );

        // 句末后缀接在各自的候选后面，也照样合并；读到的概率算进句末增量
        let tails = vec![vec![99], vec![99], vec![99], vec![], vec![99, 98]];
        let plan = Plan::new_with_eos(&seqs, &tails, 64).unwrap();
        assert_eq!(
            tokens(&plan.groups[0]),
            [
                (1, 0, None),
                (10, 1, Some(0)),
                (11, 2, Some(1)),
                (12, 3, Some(2)),
                (20, 4, Some(3)),
                (21, 4, Some(3)),
                (13, 3, Some(2)),
                (99, 3, Some(2)),
                (30, 1, Some(0)),
                (31, 2, Some(8)),
            ]
        );
        let eos: Vec<(usize, usize, i32)> = (0..)
            .zip(&plan.groups[0])
            .flat_map(|(i, w)| w.reads.iter().filter(|r| r.eos).map(move |r| (i, r.unique, r.target)))
            .collect();
        assert_eq!(eos, [(2, 4, 99), (4, 0, 99), (5, 2, 99), (7, 4, 98), (9, 1, 99)]);
    }

    #[test]
    fn plan_shared_is_at_least_one() {
        // 首个 token 就不同：仍然只从下标 1 开始计分（与 HTTP 路径一致）
        let seqs = vec![vec![1, 2, 3], vec![9, 2, 3], vec![5]];
        let plan = Plan::new(&seqs, 64).unwrap();
        assert_eq!(plan.common, 0);
        assert_eq!(plan.cand_to_unique, vec![Some(0), Some(1), None]);
        assert_eq!(plan.groups.len(), 1);
        assert_eq!(tokens(&plan.groups[0]), [(1, 0, None), (2, 1, Some(0)), (9, 0, None), (2, 1, Some(2))]);
        assert_eq!(reads(&plan.groups[0]), [vec![(0, 2)], vec![(0, 3)], vec![(1, 2)], vec![(1, 3)]]);
    }

    #[test]
    fn plan_splits_candidates_that_do_not_fit_together() {
        let seqs: Vec<Vec<i32>> = (0..5).map(|k| vec![1, 2, 10 + k, 20 + k, 30 + k]).collect(); // 分支长度均为 2，没有共同的开头
        let first_tokens = |capacity: usize| -> Vec<Vec<i32>> {
            let plan = Plan::new(&seqs, capacity).unwrap();
            assert!(plan.groups.iter().all(|group| group.len() <= capacity && tokens(&group[..2]) == [(1, 0, None), (2, 1, Some(0))]));
            plan.groups.iter().map(|g| g.iter().filter(|w| w.pos == 2).map(|w| w.token).collect()).collect()
        };
        assert_eq!(first_tokens(12), [vec![10, 11, 12, 13, 14]]);
        // 每一组都要自己的公共前缀：11 个只放得下 4 条，5 个只放得下 1 条
        assert_eq!(first_tokens(11), [vec![10, 11, 12, 13], vec![14]]);
        assert_eq!(first_tokens(5), [[10], [11], [12], [13], [14]]);
        // 合并以后 6 个就放得下三条（不合并要 10 个）
        let merged: Vec<Vec<i32>> = (0..3).map(|k| vec![1, 10, 11, 20 + k, 9]).chain([vec![1, 5]]).collect();
        assert_eq!(Plan::new(&merged, 6).unwrap().groups.iter().map(Vec::len).collect::<Vec<_>>(), [6]);
        assert_eq!(Plan::new(&merged, 5).unwrap().groups.iter().map(Vec::len).collect::<Vec<_>>(), [5, 4]);
        // 单条都放不下
        assert_eq!(Plan::new(&seqs, 3).unwrap_err(), LlmError::ContextOverflow { needed: 4, capacity: 3 });
        // 空序列
        assert!(matches!(Plan::new(&[vec![1], vec![]], 8), Err(LlmError::Tokenize(_))));
    }

    #[test]
    fn a_batch_decodes_each_shared_beginning_once_and_respects_every_limit() {
        // 公共前缀「1」之后：10 11 {12 {20, 21}, 13}，30 31；每条最后一个 token 只被预测
        let seqs = vec![vec![1, 10, 11, 12, 20, 9], vec![1, 30, 31, 9], vec![1, 10, 11, 12, 21, 9], vec![1, 10, 11, 13, 9]];
        let wants = Plan::new(&seqs, 64).unwrap().groups.remove(0);
        let mut nodes = vec![None; wants.len()];
        nodes[0] = Some(0);
        let todo: Vec<usize> = (1..wants.len()).collect();
        let fill = |todo: &[usize], nodes: &[Option<usize>], max_items, limits| Batch::fill(todo, &wants, nodes, max_items, &limits);
        // 首选的分支在序列 0；共用的 token 属于连续的几个序列；每个序列都接在公共前缀后面
        let batch = fill(&todo, &nodes, 63, limits(64, 8, 8));
        let all = [
            (10, 1, 0..3),
            (11, 2, 0..3),
            (12, 3, 0..2),
            (20, 4, 0..1),
            (21, 4, 1..2),
            (13, 3, 2..3),
            (30, 1, 3..4),
            (31, 2, 3..4),
        ];
        assert_eq!(layout(&batch), all);
        assert_eq!(batch.after, [Some(0); 4]);
        assert_eq!(batch.wants, todo);
        // 各种上限：在放不下的那个之前停
        assert_eq!(fill(&todo, &nodes, 63, limits(64, 2, 8)).items.len(), 5);
        assert_eq!(fill(&todo, &nodes, 63, limits(64, 8, 3)).items.len(), 3);
        assert_eq!(fill(&todo, &nodes, 6, limits(64, 8, 8)).items.len(), 6);
        assert_eq!(fill(&todo, &nodes, 0, limits(64, 0, 0)).items.len(), 1, "至少一个，不会死循环");

        // 前三个算完了，留在前缀树的 5、6、7 号：后面的各自接在留着的后面
        (nodes[1], nodes[2], nodes[3]) = (Some(5), Some(6), Some(7));
        let batch = fill(&todo[3..], &nodes, 63, limits(64, 8, 8));
        assert_eq!(layout(&batch), [(20, 4, 0..1), (21, 4, 1..2), (13, 3, 2..3), (30, 1, 3..4), (31, 2, 3..4)]);
        assert_eq!(batch.after, [Some(7), Some(7), Some(6), Some(0)]);
        // 算过、只差概率的（11 和 12）排在最后，不和这一批里接在它们后面的混在一起
        let batch = fill(&[4, 5, 2, 3], &nodes, 63, limits(64, 8, 8));
        assert_eq!(layout(&batch), [(20, 4, 0..1), (21, 4, 1..2), (11, 2, 2..3), (12, 3, 3..4)]);
        assert_eq!(batch.after, [Some(7), Some(7), Some(5), Some(6)]);

        // 没人要读概率时，最后一个也要一行输出
        let prefix: Vec<Want> = (0..3).map(|i| Want { parent: (0..i).last(), token: 1, pos: i, reads: Vec::new() }).collect();
        let batch = Batch::fill(&[0, 1, 2], &prefix, &[None; 3], 63, &limits(64, 8, 8));
        assert_eq!(batch.items.iter().map(|item| item.want_logits).collect::<Vec<_>>(), [false, false, true]);
        assert_eq!((layout(&batch), batch.after), (vec![(1, 0, 0..1), (1, 1, 0..1), (1, 2, 0..1)], vec![None]));
    }

    #[test]
    fn batched_scores_match_reference() {
        let mut engine = default_engine();
        let cases: [(&str, &[&str]); 5] = [
            ("周末天气不错，我们", &["去公园完", "去公园万", "去公园晚", "去公园玩"]),
            ("他在婚礼上许下了", &["实验", "试验", "式样", "饰演", "食盐", "誓言", "试样", "失言"]),
            ("", &["你好", "拟好", "尼好"]),
            ("mixed 上文 ", &["AI 选词", "AI 炫词", "ai xuanci"]),
            ("这篇论文的", &["实验结果", "试验结果"]),
        ];
        for (context, candidates) in cases {
            let expected = reference(&engine, context, candidates);
            let actual = engine.score(context, candidates).unwrap();
            assert_scores_eq(&actual, &expected);
            assert_clean_state(&engine);
            // 参考实现走的是完全不同的解码路径，结果也必须一致
            let naive = engine.score_naive(context, candidates).unwrap();
            assert_scores_eq(&naive, &expected);
        }
    }

    #[test]
    fn degenerate_inputs() {
        let mut engine = default_engine();
        let none: [&str; 0] = [];
        assert!(engine.score("上文", &none).unwrap().is_empty());
        // 单个候选：没有可比较的 token，不触发任何解码
        assert_eq!(engine.score("上文", &["候选"]).unwrap(), vec![0.0]);
        assert_eq!(engine.backend().counters.decode_calls, 0);
        // 完全相同的候选
        assert_eq!(engine.score("上文", &["候选", "候选"]).unwrap(), vec![0.0, 0.0]);
        assert_eq!(engine.backend().counters.decode_calls, 0);
    }

    /// 没有可打分 token 的候选不能得 0 分：0 高于任何对数概率之和，它会不看上文就胜出
    #[test]
    fn candidate_without_scored_tokens_gets_negative_infinity() {
        let mut engine = default_engine();
        // 一个候选是其余所有候选的前缀
        let cands = ["去公园", "去公园玩", "去公园玩", "去公园完"];
        let expected = reference(&engine, "我们", &cands);
        assert_eq!(expected[0], f64::NEG_INFINITY);
        let actual = engine.score("我们", &cands).unwrap();
        assert_scores_eq(&actual, &expected);
        assert_eq!(actual[0], f64::NEG_INFINITY);
        assert!(actual[1..].iter().all(|s| s.is_finite() && *s < 0.0), "{actual:?}");
        assert_eq!(actual[1], actual[2]);
        assert_clean_state(&engine);
        // 参考实现给出同样的结果
        assert_scores_eq(&engine.score_naive("我们", &cands).unwrap(), &expected);

        // 空候选（分词后只剩前缀）
        let cands = ["", "去公园玩", "去公元万"];
        let actual = engine.score("周末天气不错，我们", &cands).unwrap();
        assert_eq!(actual[0], f64::NEG_INFINITY);
        assert!(actual[1].is_finite() && actual[2].is_finite(), "{actual:?}");
        assert_scores_eq(&actual, &reference(&engine, "周末天气不错，我们", &cands));
        assert_scores_eq(&engine.score_naive("周末天气不错，我们", &cands).unwrap(), &actual);
        // 最高分永远不是它
        let best = actual.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(i, _)| i).unwrap();
        assert_ne!(best, 0);

        // 只是其中一部分候选的前缀：它自己有可打分的 token，照常计分
        let cands = ["去公园", "去公园玩", "去工元"];
        let actual = engine.score("我们", &cands).unwrap();
        assert!(actual.iter().all(|s| s.is_finite()), "{actual:?}");
        assert_scores_eq(&actual, &reference(&engine, "我们", &cands));

        // 没有任何候选有可打分的 token（单个候选、全部相同、全部为空）：仍然全是 0，参考实现也一样
        assert_eq!(engine.score("上文", &["候选"]).unwrap(), vec![0.0]);
        assert_eq!(engine.score("上文", &["", ""]).unwrap(), vec![0.0, 0.0]);
        assert_eq!(engine.score_naive("上文", &["候选"]).unwrap(), vec![0.0]);
        assert_eq!(engine.score_naive("上文", &["候选", "候选"]).unwrap(), vec![0.0, 0.0]);

        // 首个 token 就不同时 shared 取 1：只有一个 token 的候选同样没有可打分的 token
        let seqs = [vec![1, 2, 3], vec![9, 2, 3], vec![5]];
        let (scores, _) = engine.score_tokens_with_eos(&seqs, &vec![Vec::new(); 3]).unwrap();
        assert!(scores[0].is_finite() && scores[1].is_finite());
        assert_eq!(scores[2], f64::NEG_INFINITY);
        assert_eq!(engine.score_tokens_naive(&seqs).unwrap()[2], f64::NEG_INFINITY);
    }

    #[test]
    fn everything_computed_is_reused_across_calls() {
        let mut engine = default_engine();
        let context = "周末天气不错，我们";
        let common = PROMPT_TOKENS + context.chars().count() + 2; // 候选都以「去公」开头

        // 第一次：冷缓存，公共前缀全部解码
        let first = ["去公园完", "去公园玩", "去公元万"];
        assert_scores_eq(&engine.score(context, &first).unwrap(), &reference(&engine, context, &first));
        let stats = engine.stats();
        assert_eq!(stats.common_prefix_tokens, common);
        assert_eq!((stats.reused_tokens, stats.prefix_tokens_decoded), (0, common));
        // 每个候选在「去公」之后还有两个 token，其中最后一个只被预测、不需要解码；前两个候选的「园」只算一次
        assert_eq!(stats.branch_tokens_decoded, 2);
        assert_eq!(stats.groups, 1);
        assert_eq!(engine.backend().counters.kv_clears, 1);
        assert_clean_state(&engine);

        // 第二次：同一上文、候选更长（下一次击键）。公共前缀和「园」「元」都算过，只有「玩」「晚」「万」是新的，一次算完
        let second = ["去公园玩吧", "去公园晚八", "去公元万把"];
        assert_scores_eq(&engine.score(context, &second).unwrap(), &reference(&engine, context, &second));
        let stats = engine.stats();
        assert_eq!((stats.reused_tokens, stats.prefix_tokens_decoded, stats.branch_tokens_decoded), (common + 2, 0, 3));
        assert_eq!(stats.decode_calls, 1);
        assert_clean_state(&engine);

        // 第三次：「去公园晚八」上屏后上文变长。不是首选也一样留着，只差当时只被预测、没有解码的「八」
        let committed = format!("{context}去公园晚八");
        let third = ["然后回家", "燃后回家", "然后会家"];
        assert_scores_eq(&engine.score(&committed, &third).unwrap(), &reference(&engine, &committed, &third));
        let stats = engine.stats();
        assert_eq!(stats.reused_tokens, PROMPT_TOKENS + context.chars().count() + 4);
        assert_eq!(stats.prefix_tokens_decoded, 1);
        assert_clean_state(&engine);

        // 第四次：换了一个完全不同的上文，只剩引导语可复用
        let other = "他在婚礼上许下了";
        let fourth = ["誓言", "食盐", "试验"];
        assert_scores_eq(&engine.score(other, &fourth).unwrap(), &reference(&engine, other, &fourth));
        assert_eq!(engine.stats().reused_tokens, PROMPT_TOKENS);
        assert_clean_state(&engine);

        // 第五次：回到第一次的上文和候选（比如退格）：全都留着，一个也不用算
        assert_scores_eq(&engine.score(context, &first).unwrap(), &reference(&engine, context, &first));
        assert_eq!((engine.stats().reused_tokens, engine.stats().decode_calls), (common + 2, 0));

        // 全程没有再清空过缓存
        assert_eq!(engine.backend().counters.kv_clears, 1);

        // 显式丢弃缓存后从头解码
        engine.invalidate();
        assert_scores_eq(&engine.score(other, &fourth).unwrap(), &reference(&engine, other, &fourth));
        assert_eq!(engine.stats().reused_tokens, 0);
        assert_eq!(engine.backend().counters.kv_clears, 2);
    }

    /// 算过、但当时没人要读它之后概率的 token：重算一遍取概率，不多留一份
    #[test]
    fn a_token_computed_without_its_row_is_decoded_again() {
        let mut engine = default_engine();
        let context = "今天";
        // 公共前缀到「…今天天」为止，没有读过「…今天」之后的概率
        engine.score(context, &["天气好", "天汽好"]).unwrap();
        let tokens = engine.tree.nodes.len();
        let cands = ["天气", "田七", "添砌"];
        let expected = reference(&engine, context, &cands);
        assert_scores_eq(&engine.score(context, &cands).unwrap(), &expected);
        let stats = engine.stats();
        assert_eq!(stats.common_prefix_tokens, PROMPT_TOKENS + 2);
        // 「田」「添」是新的，「今天」的第二个字重算；其余用留着的，包括「天气」的「天」
        assert_eq!((stats.reused_tokens, stats.prefix_tokens_decoded, stats.branch_tokens_decoded), (PROMPT_TOKENS + 2, 0, 3));
        assert_eq!(engine.tree.nodes.len(), tokens + 2);
        assert_clean_state(&engine);
        // 这一次留下了
        assert_scores_eq(&engine.score(context, &cands).unwrap(), &expected);
        assert_eq!(engine.stats().decode_calls, 0);
    }

    /// 留不了概率的后端：当场读，得分一样；下一次击键照样接着留下的 KV 单元算，只是要读概率的都得重算
    #[test]
    fn a_backend_that_cannot_keep_rows_still_scores_correctly() {
        let mut backend = FakeBackend::with_default_limits();
        backend.cannot_keep_rows = true;
        let mut engine = engine_with(backend);
        let context = "周末天气不错，我们";
        let common = PROMPT_TOKENS + context.chars().count() + 2;
        let first = ["去公园完", "去公元万"];
        assert_scores_eq(&engine.score(context, &first).unwrap(), &reference(&engine, context, &first));
        assert_clean_state(&engine);
        let second = ["去公园玩吧", "去公元万把"];
        assert_scores_eq(&engine.score(context, &second).unwrap(), &reference(&engine, context, &second));
        // 新的是「玩」「万」；「公」「园」「元」算过，为了概率重算
        let stats = engine.stats();
        assert_eq!((stats.reused_tokens, stats.prefix_tokens_decoded, stats.branch_tokens_decoded), (common - 1, 0, 5));
        assert_clean_state(&engine);
    }

    /// 放不下时留下最近用到的，去掉久没用到的，不从头重来
    #[test]
    fn making_room_keeps_what_was_used_recently() {
        // 引导语 10 个，每段上文连同候选 14 个：最多留 76 个，第五段放不下
        let capacity = 2 * (PROMPT_TOKENS + 2 * 14);
        let mut engine = engine_with(FakeBackend::new(limits(capacity + 4, 4, 4)));
        let contexts = ["一二三四五六七八", "甲乙丙丁戊己庚辛", "子丑寅卯辰巳午未", "天地玄黄宇宙洪荒", "金木水火土日月星"];
        let cands = ["东西南北", "春夏秋冬"];
        for context in &contexts[..4] {
            assert_scores_eq(&engine.score(context, &cands).unwrap(), &reference(&engine, context, &cands));
        }
        assert_eq!((engine.tree.nodes.len(), engine.capacity), (PROMPT_TOKENS + 4 * 14, capacity));
        // 第二段又用了一次
        engine.score(contexts[1], &cands).unwrap();
        assert_eq!((engine.stats().decode_calls, engine.backend().counters.kv_moves), (0, 0));

        // 第五段放不下，连同它留一半：引导语和刚用过的第二段在，其余的去掉，第二段搬到引导语后面
        assert_scores_eq(&engine.score(contexts[4], &cands).unwrap(), &reference(&engine, contexts[4], &cands));
        assert_clean_state(&engine);
        assert_eq!((engine.tree.nodes.len(), engine.backend().counters.kv_moves), (capacity / 2, 14));
        assert_eq!(engine.stats().reused_tokens, PROMPT_TOKENS);
        assert_eq!(contexts.map(|context| kept(&engine, context, cands[0]) - PROMPT_TOKENS), [0, 11, 0, 0, 11]);

        // 搬过的照样能直接用、能接着往下算，得分不变
        assert_scores_eq(&engine.score(contexts[1], &cands).unwrap(), &reference(&engine, contexts[1], &cands));
        assert_eq!(engine.stats().decode_calls, 0);
        let longer = ["东西南北中", "春夏秋冬夏"];
        assert_scores_eq(&engine.score(contexts[1], &longer).unwrap(), &reference(&engine, contexts[1], &longer));
        assert_eq!((engine.stats().reused_tokens, engine.stats().branch_tokens_decoded), (PROMPT_TOKENS + 14, 2));
        assert_clean_state(&engine);
        assert_eq!(engine.backend().counters.kv_clears, 1);
    }

    /// 后端报错：KV 状态未知，全部作废，下一次从头算
    #[test]
    fn a_backend_error_drops_everything_kept() {
        let mut engine = default_engine();
        let (context, cands) = ("他在婚礼上许下了", ["誓言", "食盐"]);
        engine.score(context, &cands).unwrap();
        engine.backend_mut().fail_on_decode(1);
        assert!(matches!(engine.score(context, &["试验室", "实验室"]).unwrap_err(), LlmError::Backend(_)));
        assert!(engine.tree.nodes.is_empty());
        assert_scores_eq(&engine.score(context, &cands).unwrap(), &reference(&engine, context, &cands));
        assert_eq!(engine.stats().reused_tokens, 0);
        assert_eq!(engine.backend().counters.kv_clears, 2);
        assert_clean_state(&engine);
    }

    #[test]
    fn small_limits_force_grouping_and_chunking() {
        // 3 条并行序列、单批最多 3 行 logits、KV 单元紧张
        let context = "上文";
        let candidates = [
            "一二三四五", "一二三四六", "一二七", "一八九十", "一二三四五", "一", "一甲乙丙丁戊", "一二", "一子丑寅", "一二三卯",
        ];
        let prefix_tokens = PROMPT_TOKENS + 2 + 1;
        let mut engine = engine_with(FakeBackend::new(limits(prefix_tokens + 9, 3, 3)));
        let expected = reference(&engine, context, &candidates);
        let actual = engine.score(context, &candidates).unwrap();
        assert_scores_eq(&actual, &expected);
        let stats = engine.stats();
        // 前缀之后一共 11 个不同的 token，一次最多放 6 个：分成两组，第二组接着用公共前缀
        assert_eq!(stats.groups, 2, "{stats:?}");
        assert_eq!((stats.prefix_tokens_decoded, stats.reused_tokens), (prefix_tokens, prefix_tokens));
        assert_eq!(stats.branch_tokens_decoded, 11);
        assert!(stats.decode_calls > stats.groups + 2, "每组还应按 logits 行数分块: {stats:?}");
        assert_clean_state(&engine);

        // 紧接着的下一次调用照常复用
        let next = ["一二三四五六", "一二三四五七"];
        assert_scores_eq(&engine.score(context, &next).unwrap(), &reference(&engine, context, &next));
        assert_eq!(engine.stats().reused_tokens, prefix_tokens);
        assert_clean_state(&engine);

        // 参考实现在同样的限制下也要分块
        assert_scores_eq(&engine.score_naive(context, &candidates).unwrap(), &expected);
    }

    #[test]
    fn joint_tokenization_across_the_prefix_boundary() {
        // 分词器把上文末尾的「们」与部分候选开头的「去」合并成一个 token，公共前缀因此变短
        let mut backend = FakeBackend::with_default_limits();
        backend.add_merge("们去");
        backend.add_merge("公园");
        let mut engine = engine_with(backend);
        let context = "周末我们";
        let candidates = ["去公园玩", "趣公园玩", "去公元万", "曲工元"];
        let expected = reference(&engine, context, &candidates);
        let actual = engine.score(context, &candidates).unwrap();
        assert_scores_eq(&actual, &expected);
        // 公共前缀 = 引导语 + 「周末我」，不包含被合并的「们」
        assert_eq!(engine.stats().common_prefix_tokens, PROMPT_TOKENS + 3);
        assert_clean_state(&engine);
    }

    #[test]
    fn candidate_too_long_for_context_is_an_error_not_a_panic() {
        let mut engine = engine_with(FakeBackend::new(limits(PROMPT_TOKENS + 6 + 4, 4, 4)));
        let err = engine.score("上文", &["短", "这个候选实在是太长了放不下"]).unwrap_err();
        assert!(matches!(err, LlmError::ContextOverflow { capacity, .. } if capacity == PROMPT_TOKENS + 6));
        // 引擎仍可继续使用
        let cands = ["好的", "号的"];
        assert_scores_eq(&engine.score("上文", &cands).unwrap(), &reference(&engine, "上文", &cands));
    }

    #[test]
    fn abort_during_prefix_keeps_previous_cache_valid() {
        let mut engine = default_engine();
        let (context, cands) = ("他在婚礼上许下了", ["誓言", "食盐", "试验"]);
        engine.score(context, &cands).unwrap();
        let tokens = engine.tree.nodes.len();

        // 换上文后的第一次 decode（公共前缀）被中止：什么也没添上，以前算过的一个不少
        engine.backend_mut().abort_on_decode(1);
        let other = "车快没油了，赶紧把";
        let cands2 = ["油箱加满", "邮箱加满", "油箱家满"];
        assert_eq!(engine.score(other, &cands2).unwrap_err(), LlmError::Cancelled);
        assert_eq!(engine.tree.nodes.len(), tokens);
        assert_eq!(kept(&engine, other, cands2[0]), PROMPT_TOKENS);
        assert_clean_state(&engine);

        assert_scores_eq(&engine.score(other, &cands2).unwrap(), &reference(&engine, other, &cands2));
        assert_eq!(engine.stats().reused_tokens, PROMPT_TOKENS);
        // 回到原来的上文：全都还在
        assert_scores_eq(&engine.score(context, &cands).unwrap(), &reference(&engine, context, &cands));
        assert_eq!(engine.stats().decode_calls, 0);
        assert_eq!(engine.backend().counters.kv_clears, 1);
    }

    #[test]
    fn cancel_during_branches_keeps_every_finished_batch() {
        let cancel = Arc::new(CancelFlag::new());
        let mut engine =
            ScoringEngine::new(FakeBackend::new(limits(256, 8, 2)), Arc::clone(&cancel));
        cancel.begin(cancel.ticket());
        let context = "周末天气不错，我们";
        let cands = ["去公园完了", "去公园玩了", "去公元万了"];
        let common = PROMPT_TOKENS + context.chars().count() + 2;

        // 前 2 次 decode 是公共前缀（30 个 token，分成 16 + 14 两块）；分支是「园完」「玩元」「万」三批，
        // 第 4 次 decode（分支的第二批）执行期间，另一线程调用了 cancel
        engine.backend_mut().cancel_on_decode(4);
        assert_eq!(engine.score(context, &cands).unwrap_err(), LlmError::Cancelled);
        // 分支的第一批是首选的「园完」，已经算完，和公共前缀一起留着
        assert_eq!((engine.tree.nodes.len(), kept(&engine, context, cands[0])), (common + 2, common + 2));
        assert_clean_state(&engine);

        // 票据未更新之前，后续请求在入口处就被拒绝，不触碰后端
        let calls = engine.backend().counters.decode_calls;
        assert_eq!(engine.score(context, &cands).unwrap_err(), LlmError::Cancelled);
        assert_eq!(engine.backend().counters.decode_calls, calls);

        // 用户又打了一个字，候选都接着首选：首选那条分支已经算好，只有「了」要算
        cancel.begin(cancel.ticket());
        let next = ["去公园完了吗", "去公园完了嘛"];
        assert_scores_eq(&engine.score(context, &next).unwrap(), &reference(&engine, context, &next));
        assert_eq!((engine.stats().reused_tokens, engine.stats().prefix_tokens_decoded), (common + 2, 1));
        assert_clean_state(&engine);

        // 同样的候选再来一次：接着被取消的地方算剩下的「玩」「元」「万」
        cancel.begin(cancel.ticket());
        assert_scores_eq(&engine.score(context, &cands).unwrap(), &reference(&engine, context, &cands));
        assert_eq!((engine.stats().reused_tokens, engine.stats().branch_tokens_decoded), (common + 2, 3));
        assert_clean_state(&engine);
    }

    #[test]
    fn holding_pauses_the_branches_and_continues_where_it_stopped() {
        let context = "周末天气不错，我们";
        let cands = ["去公园完了", "去公园玩了", "去公元万了"];
        let common = PROMPT_TOKENS + context.chars().count() + 2;
        let run = |nth: Option<usize>, then: fn(&CancelFlag)| {
            let cancel = Arc::new(CancelFlag::new());
            let mut engine = ScoringEngine::new(FakeBackend::new(limits(256, 8, 2)), Arc::clone(&cancel));
            cancel.begin(cancel.ticket());
            if let Some(nth) = nth {
                engine.backend_mut().hold_on_decode(nth, then);
            }
            let scores = engine.score(context, &cands);
            assert_clean_state(&engine);
            (scores, engine.backend().counters.decode_calls, engine.tree.nodes.len())
        };
        let (scores, calls, tokens) = run(None, CancelFlag::resume);
        let scores = scores.unwrap();
        // 前 2 次 decode 是公共前缀：照常算完，在分支之前停下，继续之后没有一批要重算
        for nth in [1, 2] {
            assert_eq!(run(Some(nth), CancelFlag::resume), (Ok(scores.clone()), calls, tokens));
        }
        // 分支的每一块：算到一半停下，继续之后只重算这一块
        for nth in 3..=calls {
            assert_eq!(run(Some(nth), CancelFlag::resume), (Ok(scores.clone()), calls + 1, tokens), "第 {nth} 批");
        }
        // 停下以后字母打出来了：这次请求作废，算完的留着。公共前缀不暂停，两块都算完
        assert_eq!(run(Some(1), CancelFlag::cancel), (Err(LlmError::Cancelled), 2, common));
        assert_eq!(run(Some(3), CancelFlag::cancel), (Err(LlmError::Cancelled), 3, common));
        assert_eq!(run(Some(4), CancelFlag::cancel), (Err(LlmError::Cancelled), 4, common + 2));
    }

    /// 0..n 的伪随机数，每次运行都一样
    fn random(mut state: u64) -> impl FnMut(usize) -> usize {
        move |n| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        }
    }

    /// 每个候选的得分和句末增量，都不经过引擎；没有可打分 token 的是 `None`
    fn expected_with_eos(seqs: &[Vec<i32>], tails: &[Vec<i32>]) -> Vec<Option<(f64, f64)>> {
        let shared = common_prefix_len_all(seqs).max(1);
        let score = |(seq, tail): (&Vec<i32>, &Vec<i32>)| {
            let full = [&seq[..], &tail[..]].concat();
            (seq.len() > shared).then(|| (FakeBackend::reference_score(seq, shared), FakeBackend::reference_score(&full, seq.len())))
        };
        seqs.iter().zip(tails).map(score).collect()
    }

    fn assert_matches_expected((scores, eos): &(Vec<f64>, Vec<f64>), expected: &[Option<(f64, f64)>], what: &str) {
        let empty = if expected.iter().any(Option::is_some) { f64::NEG_INFINITY } else { 0.0 };
        for (i, expected) in expected.iter().enumerate() {
            match expected {
                None => assert_eq!((scores[i], eos[i]), (empty, 0.0), "{what}候选 {i}"),
                Some((score, delta)) => {
                    assert!((scores[i] - score).abs() < 1e-9 && (eos[i] - delta).abs() < 1e-9, "{what}候选 {i}")
                }
            }
        }
    }

    /// 随机的候选（字母表很小，共同的开头很多）和随机的容量上限：得分、句末增量都和逐个从头算的一样，
    /// 放得下时每个不同的开头只解码一次，换一批候选也不重算。假后端会拒绝内容不同的序列共用 token
    #[test]
    fn random_candidates_with_shared_beginnings_match_reference() {
        let mut next = random(0x2545_f491_4f6c_dd1d);
        let (mut merged, mut roomy) = (0usize, 0usize);
        for round in 0..200 {
            let prefix: Vec<i32> = (0..next(4)).map(|i| 50 + i as i32).collect();
            let mut word = |min: usize, max: usize, letters: usize| -> Vec<i32> {
                (0..min + next(max - min + 1)).map(|_| 1 + next(letters) as i32).collect()
            };
            let calls: Vec<(Vec<Vec<i32>>, Vec<Vec<i32>>)> = (0..3)
                .map(|_| {
                    let seqs = (0..12).map(|_| [prefix.clone(), word(1, 6, 3)].concat()).collect();
                    (seqs, (0..12).map(|_| word(0, 2, 1).iter().map(|t| t + 90).collect()).collect())
                })
                .collect();
            let n_seq_max = 1 + next(14);
            let mut engine = engine_with(FakeBackend::new(limits(n_seq_max + 10 + next(120), n_seq_max, 1 + next(14))));
            let mut computed = std::collections::HashSet::new(); // 至今用到过的每个不同的开头
            let mut always_fits = true;
            for (seqs, tails) in &calls {
                engine.stats = ScoreStats::default();
                let result = engine.score_tokens_with_eos(seqs, tails).unwrap();
                assert_clean_state(&engine);
                let expected = expected_with_eos(seqs, tails);
                assert_matches_expected(&result, &expected, &format!("第 {round} 轮"));

                let before = computed.len();
                let mut wanted = std::collections::HashSet::new();
                let mut unmerged = 0usize;
                for i in (0..seqs.len()).filter(|&i| expected[i].is_some()) {
                    let full = [&seqs[i][..], &tails[i][..]].concat();
                    wanted.extend((1..full.len()).map(|n| full[..n].to_vec()));
                    unmerged += full.len() - 1;
                }
                computed.extend(wanted.iter().cloned());
                always_fits &= computed.len() <= engine.capacity;
                if always_fits {
                    let stats = engine.stats();
                    let decoded = stats.prefix_tokens_decoded + stats.branch_tokens_decoded;
                    assert_eq!(engine.tree.nodes.len(), computed.len(), "第 {round} 轮: {stats:?}");
                    assert_eq!((stats.groups, stats.reused_tokens + decoded), (1, wanted.len()), "第 {round} 轮: {stats:?}");
                    // 多出来的是算过、只差概率的
                    assert!(decoded >= computed.len() - before, "第 {round} 轮: {stats:?}");
                    roomy += 1;
                    merged += usize::from(wanted.len() < unmerged);
                }
            }
        }
        assert!(roomy > 100 && merged > 100, "用例应大多有共同的开头: {merged}/{roomy}");
    }

    /// 随机的一长串请求：上文时换时不换，候选有长有短，有的算到一半被取消、被打断或者停一下，留着的放不下时腾地方。
    /// 给出的得分始终和从头算的一样，留下的状态始终是对的
    #[test]
    fn a_long_random_session_stays_correct() {
        let mut next = random(0x9e37_79b9_7f4a_7c15);
        for cannot_keep_rows in [false, true] {
            let cancel = Arc::new(CancelFlag::new());
            let mut backend = FakeBackend::new(limits(26, 4, 4));
            backend.cannot_keep_rows = cannot_keep_rows;
            let mut engine = ScoringEngine::new(backend, Arc::clone(&cancel));
            let mut typed: Vec<i32> = Vec::new();
            let (mut finished, mut cancelled, mut reused, mut split) = (0usize, 0usize, 0usize, 0usize);
            for round in 0..500 {
                match next(8) {
                    0 => typed = vec![60 + next(3) as i32],
                    1 | 2 => typed.truncate(next(typed.len() + 1)),
                    _ if typed.len() < 14 => typed.push(1 + next(3) as i32),
                    _ => {}
                }
                let mut word = |max: usize| -> Vec<i32> { (0..next(max + 1)).map(|_| 1 + next(3) as i32).collect() };
                let seqs: Vec<Vec<i32>> = (0..6).map(|_| [&[50], &typed[..], &word(6)[..]].concat()).collect();
                let tails: Vec<Vec<i32>> = (0..6).map(|_| word(1).iter().map(|t| t + 90).collect()).collect();
                cancel.begin(cancel.ticket());
                engine.stats = ScoreStats::default();
                match next(120) {
                    0..=23 => engine.backend_mut().cancel_on_decode(1 + next(4)),
                    24..=47 => engine.backend_mut().abort_on_decode(1 + next(4)),
                    48 => engine.backend_mut().hold_on_decode(1 + next(3), CancelFlag::resume),
                    49 => engine.backend_mut().hold_on_decode(1 + next(3), CancelFlag::cancel),
                    _ => {}
                }
                match engine.score_tokens_with_eos(&seqs, &tails) {
                    Ok(result) => {
                        assert_matches_expected(&result, &expected_with_eos(&seqs, &tails), &format!("第 {round} 次"));
                        finished += 1;
                        reused += engine.stats().reused_tokens;
                        split += usize::from(engine.stats().groups > 1);
                    }
                    Err(e) => {
                        assert_eq!(e, LlmError::Cancelled);
                        cancelled += 1;
                    }
                }
                assert_clean_state(&engine);
            }
            let counters = engine.backend().counters;
            assert!(finished > 300 && cancelled > 50 && reused > 1000 && split > 10, "{finished} {cancelled} {reused} {split}");
            assert!(counters.kv_moves > 100 && counters.kv_clears == 1, "{counters:?}");
        }
    }

    #[test]
    fn many_calls_never_leak_cells() {
        let mut engine = engine_with(FakeBackend::new(limits(96, 4, 4)));
        let contexts = ["", "今天", "今天天气", "今天天气不错，", "换个话题", "今天天气不错，我们"];
        let pools: [&[&str]; 4] = [
            &["去公园玩", "去公园完", "趣公园玩", "去公元玩", "取公园玩", "去工园玩"],
            &["好", "号", "耗"],
            &["怎么回事", "怎么会是", "怎么回是", "咋么回事", "怎么回事"],
            &["a", "ab", "abc", "abd"],
        ];
        for round in 0..40 {
            let context = contexts[round % contexts.len()];
            let cands = pools[(round * 7 + 3) % pools.len()];
            let expected = reference(&engine, context, cands);
            assert_scores_eq(&engine.score(context, cands).unwrap(), &expected);
            assert_clean_state(&engine);
        }
        assert_eq!(engine.backend().counters.kv_clears, 1);
    }

    /// 一段较长的新前缀：冷缓存下公共前缀远超过一块
    const LONG_CONTEXT: &str = "今天上午我们在公司开了一个很长的会议，主要讨论下个季度的产品计划和人员安排";

    #[test]
    fn prefix_is_decoded_in_chunks_and_cancel_keeps_finished_chunks() {
        let mut engine = default_engine();
        let cands = ["然后回家", "燃后回家", "然后会家"];
        let common = PROMPT_TOKENS + LONG_CONTEXT.chars().count();
        assert!(common > 2 * PREFIX_CHUNK_TOKENS, "公共前缀要有三块");

        // 第 3 次 decode（公共前缀的第三块）被中止：前两块留在缓存里
        engine.backend_mut().abort_on_decode(3);
        assert_eq!(engine.score(LONG_CONTEXT, &cands).unwrap_err(), LlmError::Cancelled);
        assert_eq!(kept(&engine, LONG_CONTEXT, cands[0]), 2 * PREFIX_CHUNK_TOKENS);
        assert_eq!(engine.backend().counters.tokens_decoded, 2 * PREFIX_CHUNK_TOKENS);
        assert_clean_state(&engine);

        // 下一个请求从第三块接着算，不重算前两块
        assert_scores_eq(&engine.score(LONG_CONTEXT, &cands).unwrap(), &reference(&engine, LONG_CONTEXT, &cands));
        let stats = engine.stats();
        assert_eq!(stats.common_prefix_tokens, common);
        assert_eq!(stats.reused_tokens, 2 * PREFIX_CHUNK_TOKENS);
        assert_eq!(stats.prefix_tokens_decoded, common - 2 * PREFIX_CHUNK_TOKENS);
        assert!(engine.backend().counters.max_batch_tokens <= PREFIX_CHUNK_TOKENS);
        // 每一块都带一行输出（没有输出行的批会让 llama.cpp 多占一块计算缓冲，见 `Batch::fill` 里的说明）
        assert_eq!(engine.backend().counters.decodes_without_outputs, 0);
        assert_clean_state(&engine);
    }

    /// 取消在一块前缀算到一半时到达：这一块不可中止，照常算完并留在缓存里，取消在它之后、下一块之前生效
    #[test]
    fn cancel_during_a_prefix_chunk_lets_it_finish_and_keeps_it() {
        let cancel = Arc::new(CancelFlag::new());
        let mut engine = ScoringEngine::new(FakeBackend::with_default_limits(), Arc::clone(&cancel));
        let cands = ["然后回家", "燃后回家", "然后会家"];
        let common = PROMPT_TOKENS + LONG_CONTEXT.chars().count();
        assert!(common > 2 * PREFIX_CHUNK_TOKENS);

        // 冷缓存：第 1 次 decode（公共前缀的第一块）执行期间，另一线程调用了 cancel
        cancel.begin(cancel.ticket());
        engine.backend_mut().cancel_on_decode(1);
        assert_eq!(engine.score(LONG_CONTEXT, &cands).unwrap_err(), LlmError::Cancelled);
        let counters = engine.backend().counters;
        assert_eq!(counters.decode_calls, 1, "取消应当在第一块之后、第二块之前生效: {counters:?}");
        assert_eq!(counters.tokens_decoded, PREFIX_CHUNK_TOKENS, "正在算的那一块应当算完: {counters:?}");
        assert_eq!(kept(&engine, LONG_CONTEXT, cands[0]), PREFIX_CHUNK_TOKENS, "算完的那一块应当留在缓存里");
        assert!(!cancel.is_shielded(), "被取消之后不应仍在不可中止区段里");
        assert_clean_state(&engine);

        // 下一个请求从第二块接着算
        cancel.begin(cancel.ticket());
        assert_scores_eq(&engine.score(LONG_CONTEXT, &cands).unwrap(), &reference(&engine, LONG_CONTEXT, &cands));
        let stats = engine.stats();
        assert_eq!(stats.reused_tokens, PREFIX_CHUNK_TOKENS, "{stats:?}");
        assert_eq!(stats.prefix_tokens_decoded, common - PREFIX_CHUNK_TOKENS, "{stats:?}");
        assert_clean_state(&engine);
    }

    /// 用户敲得比「整段前缀的解码时间」快：每个请求只来得及解码 20 个 token 就被下一次击键取消。
    /// 整段前缀一次解码时，每个请求都在前缀算完之前被取消，永远没有结果；分块之后每个请求至少推进一块。
    #[test]
    fn fast_typing_cannot_starve_the_scorer() {
        // 与 LlmScorer 一样：每次请求前领取票据（时间到时假后端会在标记上记一次取消）
        let cancel = Arc::new(CancelFlag::new());
        let mut engine = ScoringEngine::new(FakeBackend::new(limits(256, 8, 8)), Arc::clone(&cancel));
        // 上一个词的请求：缓存里有引导语和另一段上文
        cancel.begin(cancel.ticket());
        engine.score("他在婚礼上许下了", &["誓言", "食盐"]).unwrap();

        // 同一上文下连续 6 次击键，候选逐次变长
        let pools: [&[&str]; 6] = [
            &["在", "再", "载"],
            &["在看", "再看", "在刊"],
            &["再考", "在考", "在烤"],
            &["再考虑", "在考虑", "再考率"],
            &["再考虑新", "在考虑新", "再考虑心"],
            &["再考虑新的", "在考虑新的", "再考虑心的"],
        ];
        let budget = 20;
        assert!(LONG_CONTEXT.chars().count() > budget, "新前缀必须超过一个请求来得及算的量");
        let mut outcomes = Vec::new();
        for pool in pools {
            engine.backend_mut().abort_after_tokens(Some(budget));
            cancel.begin(cancel.ticket());
            match engine.score(LONG_CONTEXT, pool) {
                Ok(scores) => {
                    assert_scores_eq(&scores, &reference(&engine, LONG_CONTEXT, pool));
                    outcomes.push(true);
                }
                Err(LlmError::Cancelled) => outcomes.push(false),
                Err(other) => panic!("意外错误: {other:?}"),
            }
            assert_clean_state(&engine);
            // 被取消的请求也留下了至少一块
            assert!(kept(&engine, LONG_CONTEXT, pool[0]) >= PROMPT_TOKENS + PREFIX_CHUNK_TOKENS);
        }
        // 37 个新 token：第一个请求的第二块超出时间，但前缀块不可中止，算完才停（推进 32 个）；
        // 第二个请求算完剩下的 5 个并给出结果，之后每次击键都有结果
        assert_eq!(outcomes, vec![false, true, true, true, true, true]);
    }

    #[test]
    fn keystrokes_faster_than_one_prefix_chunk_still_make_progress() {
        // 击键间隔短于一块前缀的解码时间（这里折算成 8 个 token，一块是 16 个）。
        // 前缀块可以中止时，每次请求的第一块都被打断，缓存一点也不增长，停手之后还得把整段前缀从头算一遍
        let cancel = Arc::new(CancelFlag::new());
        let mut engine = ScoringEngine::new(FakeBackend::new(limits(256, 8, 8)), Arc::clone(&cancel));
        let budget = 8;
        assert!(budget < PREFIX_CHUNK_TOKENS);
        let pool: &[&str] = &["再考虑新的", "在考虑新的", "再考虑心的"];
        let full_prefix = PROMPT_TOKENS + LONG_CONTEXT.chars().count();
        assert_eq!(full_prefix, 47);

        // 每次请求都被下一次击键取消，但前缀每次至少推进一块，分支算完的每一批也留着，几次击键之后照样有结果
        let mut kept_after = Vec::new();
        let scores = loop {
            engine.backend_mut().abort_after_tokens(Some(budget));
            cancel.begin(cancel.ticket());
            let result = engine.score(LONG_CONTEXT, pool);
            assert_clean_state(&engine);
            match result {
                Ok(scores) => break scores,
                Err(e) => assert_eq!(e, LlmError::Cancelled),
            }
            kept_after.push(engine.tree.nodes.len());
            assert!(kept_after.len() < 10, "没有推进: {kept_after:?}");
        };
        // 前缀 3 块（最后一块 15 个），分支 9 个 token、每批最多 8 行 logits
        assert_eq!(kept_after, [16, 32, 47, 55]);
        assert_scores_eq(&scores, &reference(&engine, LONG_CONTEXT, pool));
        let stats = engine.stats();
        assert_eq!((stats.reused_tokens, stats.prefix_tokens_decoded, stats.branch_tokens_decoded), (55, 0, 1), "{stats:?}");
    }

    #[test]
    fn branch_decodes_stay_abortable() {
        // 前缀已在缓存里时，取消要能在计算中途打断分支解码（分支只对这一组候选有用）
        let cancel = Arc::new(CancelFlag::new());
        let mut engine = ScoringEngine::new(FakeBackend::new(limits(256, 8, 8)), Arc::clone(&cancel));
        cancel.begin(cancel.ticket());
        engine.score(LONG_CONTEXT, &["在", "再"]).unwrap();
        let before = (engine.tree.nodes.len(), engine.backend().counters.tokens_decoded);
        assert_eq!(before.0, PROMPT_TOKENS + LONG_CONTEXT.chars().count());
        // 分支的第一批算到一半就到了下一次击键。分支有两批（9 个 token、每批最多 8 行 logits）：
        // 第一批必须在计算中途中止，而不是算完之后才由引擎在两批之间发现取消
        engine.backend_mut().abort_after_tokens(Some(1));
        cancel.begin(cancel.ticket());
        let result = engine.score(LONG_CONTEXT, &["再考虑新的", "在考虑新的", "再考虑心的"]);
        assert!(matches!(result, Err(LlmError::Cancelled)), "{result:?}");
        assert_eq!((engine.tree.nodes.len(), engine.backend().counters.tokens_decoded), before, "分支的第一批不应算完");
        assert_clean_state(&engine);
        assert!(!cancel.is_shielded(), "离开前缀解码之后不应仍在不可中止区段里");
    }

    #[test]
    fn no_decode_reaches_the_attention_kernel_switch() {
        // logits 行数上限放得很宽，让「单批 token 数」成为唯一的约束
        let wide = limits(1024, 8, 256);
        let context = "今天上午我们在公司开了一个很长的会议，主要讨论下个季度的产品计划和人员安排，大家都发表了自己的看法";
        let candidates = [
            "最后决定先把手头的项目做完，然后再考虑新的方向，下周一之前每个人都要提交一份详细的工作报告",
            "最后决定先把手头的项目做完，然后在考虑新的方向，下周一之前每个人都要提交一份详细的工作报告",
            "最后觉定先把手头的项目做完，然后再考虑新的方向，下周一之前每个人都要提交一份详细的工作抱告",
        ];
        let mut engine = engine_with(FakeBackend::new(wide));
        let expected = reference(&engine, context, &candidates);
        assert_scores_eq(&engine.score(context, &candidates).unwrap(), &expected);
        let stats = engine.stats();
        assert!(stats.branch_tokens_decoded > MAX_DECODE_TOKENS, "分支合起来要超过一批: {stats:?}");
        assert_eq!(stats.groups, 1);
        assert!(engine.backend().counters.max_batch_tokens <= MAX_DECODE_TOKENS, "{:?}", engine.backend().counters);
        assert_clean_state(&engine);

        // 参考实现：每个候选从头解码，前缀 + 候选远超过 63 个 token
        let one = engine.backend().tokenize_text(&text::lm_scoring_text(&text::lm_scoring_prefix_inprocess(context), candidates[0]));
        assert!(one.len() > MAX_DECODE_TOKENS + 20, "参考实现的一个候选要超过一批");
        let mut engine = engine_with(FakeBackend::new(wide));
        assert_scores_eq(&engine.score_naive(context, &candidates).unwrap(), &expected);
        assert!(engine.backend().counters.tokens_decoded > 3 * MAX_DECODE_TOKENS);
        assert!(engine.backend().counters.max_batch_tokens <= MAX_DECODE_TOKENS, "{:?}", engine.backend().counters);
    }

    /// 假分词器按字符切分：token 序列可以原样还原成文本
    fn detokenize(tokens: &[i32]) -> String {
        tokens.iter().map(|t| char::from_u32(*t as u32).unwrap()).collect()
    }

    #[test]
    fn latin_context_keeps_one_space_before_the_candidate() {
        let mut engine = default_engine();
        let seqs = engine.tokenize_candidates("I really love ", &["you", "yew"]).unwrap();
        assert_eq!(detokenize(&seqs[0]), format!("{LM_SCORE_PROMPT_PREFIX}I really love you"));
        assert_eq!(detokenize(&seqs[1]), format!("{LM_SCORE_PROMPT_PREFIX}I really love yew"));
        // 中文上文末尾的空白照旧去掉
        let seqs = engine.tokenize_candidates("今天天气 ", &["不错"]).unwrap();
        assert_eq!(detokenize(&seqs[0]), format!("{LM_SCORE_PROMPT_PREFIX}今天天气不错"));
    }

    /// 用户一段一段上屏，上文超过 48 个字符的窗口之后：固定窗口每上屏一次就向后滑，前缀从引导语之后就对不上，
    /// 每次都要把整段上文重算一遍；对齐到分句处的窗口在大多数步骤里只需要算新上屏的那几个字。
    #[test]
    fn long_text_keeps_reusing_the_cache_as_it_grows() {
        let pieces = [
            "今天上午", "我们", "开了", "一个", "很长的", "会，", "讨论", "下个季度", "的", "产品", "计划。", "大家",
            "都觉得", "时间", "有点", "紧张，", "但是", "只要", "安排", "得当，", "应该", "还是", "可以", "按时",
            "完成的。", "会后", "我", "把", "会议", "纪要", "整理", "好了，", "发到", "了", "群里，", "请", "各位",
            "有空", "的时候", "看一下，", "有问题", "随时", "找我。", "另外，", "周五", "下午", "还有", "一次",
            "评审，", "别忘了", "提前", "准备", "材料。",
        ];
        let cands = ["然后回家", "燃后回家", "然后会家"];
        let mut engine = default_engine();
        let mut text = String::new();
        let (mut steps, mut warm_steps, mut decoded) = (0usize, 0usize, 0usize);
        for piece in pieces {
            let before = text.chars().count();
            text.push_str(piece);
            assert_scores_eq(&engine.score(&text, &cands).unwrap(), &reference(&engine, &text, &cands));
            assert_clean_state(&engine);
            let stats = engine.stats();
            // 只统计上文已经超过窗口之后的步骤
            if before > text::LM_SCORE_CONTEXT_TAIL_CHARS {
                steps += 1;
                decoded += stats.prefix_tokens_decoded;
                // 「接上了」：除了新上屏的这几个字，前缀都来自缓存
                warm_steps += usize::from(stats.prefix_tokens_decoded <= piece.chars().count());
            }
        }
        assert!(steps >= 30, "用例应覆盖足够多的超窗步骤: {steps}");
        assert!(warm_steps * 10 >= steps * 8, "超窗之后绝大多数步骤应接上缓存: {warm_steps}/{steps}");
        // 固定窗口下每一步都要重算 48 个字符的上文
        assert!(decoded < steps * text::LM_SCORE_CONTEXT_TAIL_CHARS / 3, "超窗 {steps} 步共解码 {decoded} 个前缀 token");
    }

    #[test]
    fn sentence_ends_match_the_naive_period_delta_and_reuse_the_cache() {
        let mut engine = engine_with(FakeBackend::new(limits(256, 3, 4)));
        let cands = ["去公园玩", "去公元万", "去公园", "去", "去公园。"];
        let ctx = "周末天气不错，我们";
        let CandidateScores { log_likelihood: scores, sentence_end, token_counts } =
            engine.score_for_choice(ctx, &cands, true).unwrap();
        let eos = sentence_end.unwrap();
        assert_clean_state(&engine);

        let ref_base = reference(&engine, ctx, &cands);
        assert_scores_eq(&scores, &ref_base);
        // 词元数从第一处分歧算起（这些候选都以「去」开头）
        assert_eq!(token_counts.unwrap(), [3, 3, 2, 0, 3]);

        // 逐条验证 eos_deltas[i] 与单独追加 `"。"` 后的精确对数概率差完全一致
        let prefix = text::lm_scoring_prefix_inprocess(ctx);
        for (i, c) in cands.iter().enumerate() {
            if !scores[i].is_finite() || c.ends_with('。') {
                assert_eq!(eos[i], 0.0, "候选 {i} ({c}) 不应有句末增量");
                continue;
            }
            let base_seq = engine.backend().tokenize_text(&text::lm_scoring_text(&prefix, c));
            let eos_seq = engine
                .backend()
                .tokenize_text(&text::lm_scoring_text(&prefix, &format!("{c}。")));
            let expected_eos = FakeBackend::reference_score(&eos_seq, base_seq.len());
            assert!(
                (eos[i] - expected_eos).abs() < 1e-9,
                "候选 {i} ({c}): 实际 eos={} 期望 {expected_eos}",
                eos[i]
            );
        }

        // 紧接着用相同上文再算另一组候选：仍能复用公共前缀 KV 且结果精确
        let cands2 = ["大陆在售", "大路在手"];
        let CandidateScores { log_likelihood: scores2, sentence_end, .. } =
            engine.score_for_choice(ctx, &cands2, true).unwrap();
        let eos2 = sentence_end.unwrap();
        assert_clean_state(&engine);
        assert!(engine.stats().reused_tokens > 0);
        assert_scores_eq(&scores2, &reference(&engine, ctx, &cands2));
        for (i, c) in cands2.iter().enumerate() {
            let base_seq = engine.backend().tokenize_text(&text::lm_scoring_text(&prefix, c));
            let eos_seq = engine
                .backend()
                .tokenize_text(&text::lm_scoring_text(&prefix, &format!("{c}。")));
            let expected_eos = FakeBackend::reference_score(&eos_seq, base_seq.len());
            assert!((eos2[i] - expected_eos).abs() < 1e-9);
        }
    }
}
