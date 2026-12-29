//! 星语式 Nova 整句生成的进程内前缀树打分后端。
//!
//! 与 [`crate::LlmScorer`]（整句重排）不同，这里实现的是 `ime_ai::NovaScorer`：
//! 逐字 beam 在**前缀树**上推进，每个节点是一份 KV 序列，扩展时用 `kv_seq_cp` 复制父序列，
//! 一层的所有扩展合成一次 `decode`，紧接着把这一层每一行的 logprob 全部读完，再进入下一层。
//! 这正是星语 `tree_lm` 的做法，也是本机 Python 原型（eval1 v1 81.67% / Lite 78.68%）的产品化实现。
//!
//! # 为什么要「一次前向一批 + 立刻读完」
//!
//! 垫片层的 `ime_llm_logprobs` 只能读**最近一次** `decode` 产生的 logits 行（按 batch 下标索引）。
//! 因此调用方必须遵守：`begin`/`append` 之后，先把所有相关节点的 logprob 读完，
//! 再发起下一次 `append`——`NovaGenerator` 的逐字 beam 正是这个顺序。
//! 依赖方向仍是 `ime-llm → ime-ai`：本模块只用后端的窄接口 [`LmBackend`]，不碰 llama.cpp 结构体。

use crate::backend::{BatchItem, CancelFlag, DecodeOutcome, LmBackend};
use crate::LlmError;
use ime_ai::{NovaScoreSession, NovaScorer, ScoreError};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

/// 前缀树上的一个节点：一条 KV 序列，以及它在「最近一次前向」batch 中的 logits 行号。
#[derive(Debug, Clone, Copy)]
struct Node {
    seq: i32,
    /// 下一个 token 应写入的位置（= 该节点前缀长度）
    next_pos: i32,
    /// 该节点之后那一行 logits 在最近一次 decode 的 batch 下标
    row: usize,
    /// 是否仍在树中（释放后置 false）
    alive: bool,
}

/// 一个整句会话。所有方法都通过 `Arc<Mutex<Box<dyn LmBackend>>>` 访问同一个后端；
/// `NovaGenerator` 在一次 beam 内独占该会话（不会并发调用）。
struct Session {
    backend: Arc<Mutex<Box<dyn LmBackend>>>,
    cancel: Arc<CancelFlag>,
    nodes: Vec<Node>,
    /// 已释放、可复用的 seq 队列
    free: Vec<i32>,
    n_seq_max: i32,
}

/// 进程内星语打分器。`Send + Sync`：后端加锁，同一时刻只有一个 beam 在跑。
pub struct NovaLlmScorer {
    backend: Arc<Mutex<Box<dyn LmBackend>>>,
    cancel: Arc<CancelFlag>,
    model_id: String,
    short_tag: String,
}

impl NovaLlmScorer {
    /// 当前构建是否包含进程内 Nova 支持（与 [`crate::LlmScorer::is_supported`] 同一条件）。
    pub fn is_supported() -> bool {
        cfg!(any(feature = "llama", feature = "llama-dlopen"))
    }

    /// 按 Nova 逐字 beam 的需要放大并行序列 / logits 行数，保证 `beam_width` 条前缀分支各有 KV 序列，
    /// 且每层一次能读 `beam_width` 行 logits。
    ///
    /// `beam_width` 传 `NovaConfig::beam_width`（星语默认 20，PC 与 iOS 统一）。前缀树每层同时活跃的是
    /// 上一层的 beam 与本层新 append 的 beam（父节点在下一层开始前才释放），最多 `2 * beam_width` 条序列。
    pub fn load_for_nova(model_path: impl AsRef<Path>, beam_width: usize) -> Result<Self, LlmError> {
        // PC 与 iOS 统一束宽（星语活跃敲键值 20）：候选构造只有在束宽一致时才可能一致，
        // 平台差异只体现在内存相关参数（slots / n_ctx / threads）上，不再收紧 beam 本身。
        // 内存峰值由 Swift 侧的分级回退（v1→Lite→off）兜底。
        let width = beam_width.clamp(1, 32);
        // slots 仍是纯内存参数、不影响打分结果：iOS 按每层实际同时活跃的序列数取 2*beam
        // （beam=20 → 40 条），桌面与 PC 原型一致取 2*beam+8（beam=20 → 48 条）。
        #[cfg(target_os = "ios")]
        let slots = width.saturating_mul(2).max(16);
        #[cfg(not(target_os = "ios"))]
        let slots = (width.saturating_mul(2) + 8).max(32);
        // 逐字 beam 的最长上下文：[CLS] 1 + 上文最多 30 字 + 整句最多 24 音节 ≈ 55 token。
        // iOS 上把 n_ctx 从 256 收到 128（KV 缓存与计算缓冲随 n_ctx 线性增长），12 层 v1 的加载峰值
        // 和运行期内存占用都明显下降；128 仍留了一倍以上余量。桌面保持 256 不变。
        #[cfg(target_os = "ios")]
        let context_size = 128;
        #[cfg(not(target_os = "ios"))]
        let context_size = 256;
        // iOS 上自动线程数会取性能核（iPhone 13 为 2 核），逐字 beam 的整句推理会占满它们，
        // 与键盘主线程抢 CPU 造成打字卡顿。固定单线程：单次推理略慢，但推理在后台调度器上、
        // 击键只保留最后一帧，用户感知的是稳定跟手而非偶发掉帧。桌面保持自动多线程。
        #[cfg(target_os = "ios")]
        let threads = 1;
        #[cfg(not(target_os = "ios"))]
        let threads = 0;
        let opts = crate::LlmOptions {
            context_size,
            threads,
            gpu_layers: 0,
            max_parallel: slots as u32,
            max_outputs: slots as u32,
            use_mmap: true,
            repack_weights: false,
            verbose: false,
        };
        Self::load(model_path, opts)
    }

    /// 从 GGUF 加载。未启用 `llama` / `llama-dlopen` 特性时返回 [`LlmError::Unsupported`]。
    pub fn load(model_path: impl AsRef<Path>, options: crate::LlmOptions) -> Result<Self, LlmError> {
        #[cfg(any(feature = "llama", feature = "llama-dlopen"))]
        {
            let backend = crate::llama::LlamaBackend::load(model_path.as_ref(), &options)?;
            let model_id = model_path
                .as_ref()
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok(Self::from_backend(Box::new(backend), model_id))
        }
        #[cfg(not(any(feature = "llama", feature = "llama-dlopen")))]
        {
            let _ = (model_path, options);
            Err(LlmError::Unsupported)
        }
    }

    /// 用任意后端构造（测试时注入假后端）。
    pub fn with_backend(backend: Box<dyn LmBackend>) -> Self {
        Self::from_backend(backend, "custom".to_string())
    }

    fn from_backend(mut backend: Box<dyn LmBackend>, model_id: String) -> Self {
        let cancel = Arc::new(CancelFlag::new());
        backend.install_cancel(Arc::clone(&cancel));
        Self {
            backend: Arc::new(Mutex::new(backend)),
            cancel,
            model_id,
            short_tag: "星语AI".to_string(),
        }
    }

    /// 自定义候选标签简称。
    pub fn set_short_tag(mut self, tag: impl Into<String>) -> Self {
        self.short_tag = tag.into();
        self
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    /// 取消当前 beam（协作式，在层与层之间生效）。
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// 释放推理上下文（KV 与计算缓冲），保留 mmap 权重；下次 `begin` 自动重建。
    /// 键盘收起 / 内存警告时调用，降低常驻内存。
    pub fn release_context(&self) {
        if let Ok(mut backend) = self.backend.lock() {
            backend.release_context();
        }
    }

    /// 提前重建被释放的上下文（键盘再次出现时在后台调用）。
    pub fn restore_context(&self) -> Result<(), LlmError> {
        let mut backend = self.backend.lock().map_err(|_| LlmError::Backend("打分后端锁被污染".to_string()))?;
        backend.restore_context()
    }

    fn lock(&self) -> Result<MutexGuard<'_, Box<dyn LmBackend>>, ScoreError> {
        self.backend.lock().map_err(|_| ScoreError::Failed("打分后端锁被污染".to_string()))
    }
}

impl NovaScorer for NovaLlmScorer {
    fn model_id(&self) -> String {
        self.model_id.clone()
    }

    fn short_tag(&self) -> String {
        self.short_tag.clone()
    }

    fn cancel(&self) {
        NovaLlmScorer::cancel(self);
    }

    fn begin(&self, base_tokens: &[i64]) -> Result<Box<dyn NovaScoreSession>, ScoreError> {
        if base_tokens.is_empty() {
            return Err(ScoreError::Failed("Nova 前缀 token 不能为空".to_string()));
        }
        let ticket = self.cancel.ticket();
        {
            let mut backend = self.lock()?;
            self.cancel.begin(ticket);
            backend.kv_clear();
            let n = base_tokens.len();
            let batch: Vec<BatchItem> = base_tokens
                .iter()
                .enumerate()
                .map(|(i, &t)| BatchItem {
                    token: t as i32,
                    pos: i as i32,
                    seq: 0,
                    want_logits: i + 1 == n,
                })
                .collect();
            match backend.decode(&batch) {
                Ok(DecodeOutcome::Ok) => {}
                Ok(other) => {
                    return Err(ScoreError::Failed(format!("Nova 前缀解码未成功: {other:?}")));
                }
                Err(e) => return Err(ScoreError::Failed(format!("Nova 前缀解码失败: {e}"))),
            }
        }
        let n_seq_max = { self.lock()?.limits().n_seq_max as i32 };
        if n_seq_max < 2 {
            return Err(ScoreError::Failed(format!("并行序列上限 {n_seq_max} 不足以做前缀树 beam")));
        }
        let root = Node {
            seq: 0,
            next_pos: base_tokens.len() as i32,
            row: base_tokens.len() - 1,
            alive: true,
        };
        Ok(Box::new(Session {
            backend: Arc::clone(&self.backend),
            cancel: Arc::clone(&self.cancel),
            nodes: vec![root],
            free: (1..n_seq_max).collect(),
            n_seq_max,
        }))
    }
}

impl NovaScoreSession for Session {
    fn append(&mut self, items: &[(usize, i64)]) -> Result<Vec<usize>, ScoreError> {
        if self.cancel.is_cancelled() {
            return Err(ScoreError::Cancelled);
        }
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let mut backend = self.backend.lock().map_err(|_| ScoreError::Failed("打分后端锁被污染".to_string()))?;
        let limits = backend.limits();
        if items.len() > limits.n_batch || items.len() > limits.n_outputs_max {
            return Err(ScoreError::Failed(format!(
                "一层扩展 {} 个超过后端上限 (batch {}, outputs {})",
                items.len(),
                limits.n_batch,
                limits.n_outputs_max
            )));
        }

        // 1) 为每个扩展分配 seq 并复制父序列的 KV；一次 decode 出这一整批。
        let mut batch: Vec<BatchItem> = Vec::with_capacity(items.len());
        let mut new_nodes: Vec<Node> = Vec::with_capacity(items.len());
        let mut parents_to_free: Vec<i32> = Vec::new();
        for (row, &(parent, token)) in items.iter().enumerate() {
            let parent_node = self.nodes.get(parent).copied().filter(|n| n.alive).ok_or_else(|| {
                ScoreError::Failed(format!("扩展引用了无效父节点 {parent}"))
            })?;
            let seq = if let Some(s) = self.free.pop() {
                s
            } else {
                return Err(ScoreError::Failed(format!(
                    "前缀树 seq 耗尽（上限 {}）：beam 过宽或层未及时释放",
                    self.n_seq_max
                )));
            };
            // 父序列的完整前缀复制到新 seq；之后父节点即可释放。
            backend.kv_seq_cp(parent_node.seq, seq, 0, -1);
            batch.push(BatchItem {
                token: token as i32,
                pos: parent_node.next_pos,
                seq,
                want_logits: true,
            });
            new_nodes.push(Node {
                seq,
                next_pos: parent_node.next_pos + 1,
                row,
                alive: true,
            });
            parents_to_free.push(parent_node.seq);
        }

        match backend.decode(&batch) {
            Ok(DecodeOutcome::Ok) => {}
            Ok(other) => {
                // 失败时刚分配的 seq 内容无意义，回收；KV 状态由后端保证未变或已回滚。
                for n in &new_nodes {
                    self.free.push(n.seq);
                }
                return Err(ScoreError::Failed(format!("Nova 扩展解码未成功: {other:?}")));
            }
            Err(e) => {
                for n in &new_nodes {
                    self.free.push(n.seq);
                }
                return Err(ScoreError::Failed(format!("Nova 扩展解码失败: {e}")));
            }
        }

        // 2) 旧父节点的 KV 已被复制，释放并回收 seq（去重：同一父可能被多个扩展引用）。
        parents_to_free.sort_unstable();
        parents_to_free.dedup();
        for seq in parents_to_free {
            backend.kv_seq_rm(seq, -1, -1);
            self.free.push(seq);
        }
        // 标记被本层当作父节点的句柄为死亡（root=0 也一并死亡，它的前缀已复制到新 seq）。
        let parent_handles: Vec<usize> = items.iter().map(|(p, _)| *p).collect();
        let mut seen = std::collections::HashSet::new();
        for p in parent_handles {
            if seen.insert(p) {
                if let Some(node) = self.nodes.get_mut(p) {
                    node.alive = false;
                }
            }
        }
        let base = self.nodes.len();
        self.nodes.extend(new_nodes);
        Ok((base..base + items.len()).collect())
    }

    fn logprob(&mut self, node: usize, targets: &[i64]) -> Result<Vec<f64>, ScoreError> {
        let n = self.nodes.get(node).copied().filter(|n| n.alive).ok_or_else(|| {
            ScoreError::Failed(format!("logprob 引用了无效节点 {node}"))
        })?;
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let mut backend = self.backend.lock().map_err(|_| ScoreError::Failed("打分后端锁被污染".to_string()))?;
        let ids: Vec<i32> = targets.iter().map(|&t| t as i32).collect();
        let mut out = vec![0.0f64; ids.len()];
        backend
            .logprobs(n.row, &ids, &mut out)
            .map_err(|e| ScoreError::Failed(format!("读取 logprob 失败: {e}")))?;
        Ok(out)
    }

    fn release(&mut self, node: usize) {
        let Some(mut n) = self.nodes.get(node).copied() else { return };
        if !n.alive {
            return;
        }
        n.alive = false;
        self.nodes[node] = n;
        if let Ok(mut backend) = self.backend.lock() {
            backend.kv_seq_rm(n.seq, -1, -1);
        }
        if (n.seq as usize) < self.n_seq_max as usize {
            self.free.push(n.seq);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeBackend;
    use crate::backend::BackendLimits;

    /// 用一个确定性的假后端跑完整的前缀树流程：根 → 一层两分支 → 读 logprob → 再一层。
    /// 只验证 KV 复用、行号映射与释放逻辑；数值正确性由 `FakeBackend` 的参考实现保证。
    #[test]
    fn prefix_tree_append_logprob_release() {
        let limits = BackendLimits { n_ctx: 256, n_batch: 16, n_seq_max: 8, n_outputs_max: 8 };
        let backend = FakeBackend::new(limits);
        let scorer = NovaLlmScorer::with_backend(Box::new(backend));
        let mut session = scorer.begin(&[101, 4906]).expect("begin");

        // 第一层：从 root 扩两个分支
        let l1 = session.append(&[(0, 100), (0, 200)]).expect("append layer 1");
        assert_eq!(l1.len(), 2);
        let lps = session.logprob(l1[0], &[1, 2, 3]).expect("logprob layer 1");
        assert_eq!(lps.len(), 3);
        // 第二层：每个分支再扩一个
        let l2 = session.append(&[(l1[0], 11), (l1[1], 22)]).expect("append layer 2");
        assert_eq!(l2.len(), 2);
        let lps2 = session.logprob(l2[1], &[7, 8]).expect("logprob layer 2");
        assert_eq!(lps2.len(), 2);
        session.release(l2[0]);
        session.release(l2[1]);
    }

    /// 真实模型端到端：经 Windows dlopen shim 加载 Nova Lite，跑一次前缀树 logprob。
    /// 需设置 IME_LLM_NOVA_MODEL=<gguf 路径> 且以 --features llama-dlopen 编译；默认跳过。
    /// 这是 PC 安装包「进程内 Nova」运行时路径的回归测试。
    #[test]
    fn nova_lite_inprocess_end_to_end() {
        let Some(path) = std::env::var_os("IME_LLM_NOVA_MODEL").filter(|p| !p.is_empty()) else {
            eprintln!("跳过 Nova 端到端测试：未设置 IME_LLM_NOVA_MODEL");
            return;
        };
        if !NovaLlmScorer::is_supported() {
            eprintln!("跳过 Nova 端到端测试：当前构建不含 llama/dlopen 后端");
            return;
        }
        let scorer = NovaLlmScorer::load_for_nova(&path, 8).expect("加载 Nova 模型");
        // GPT-2 charmap 前缀：CLS(101) + 一个常见汉字 token。具体值只用于验证全词表 logprob 可算。
        let mut session = scorer
            .begin(&[101, 4906])
            .expect("begin 应成功 decode 前缀");
        let nodes = session.append(&[(0, 3681), (0, 1283)]).expect("append 两个分支");
        let lps = session.logprob(nodes[0], &[4906, 3681, 1283]).expect("logprob");
        assert_eq!(lps.len(), 3);
        assert!(lps.iter().all(|v| v.is_finite()), "logprob 必须是有限值: {lps:?}");
        assert!(lps.iter().all(|&v| v <= 0.0 + 1e-6), "logprob 不应为正: {lps:?}");
        session.release(nodes[0]);
        session.release(nodes[1]);
    }
}
