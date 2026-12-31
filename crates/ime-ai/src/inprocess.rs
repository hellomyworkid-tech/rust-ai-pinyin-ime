//! 不经过 HTTP 的大模型选词后端接口：进程内打分器与宿主选词器。
//!
//! Windows 版的大模型选词通过 HTTP 访问本机 `llama-server` 或云端接口（见 `openai_client`）。
//! iOS 键盘扩展里没有子进程，也不适合在 Rust 一侧发起网络请求，因此 [`crate::DualModeAiOrchestrator`]
//! 另外提供两个挂载点，二者都沿用原有的「后台计算 → 写入 `llm_cache` → 触发刷新回调」流程：
//!
//! 1. [`CandidateScorer`]：进程内打分器（`ime-llm` 用 llama.cpp 实现）。后台线程把上文与候选池交给它，
//!    得到每个候选的精确对数似然，与其余信号合成总分（[`total_scores`]），由 [`choose_by_total`] 决定首选
//! 2. [`HostChooser`]：宿主选词器。调度器通过回调把请求（编号、缓存键、上文、拼音、候选文本）交给宿主
//!    （Swift 一侧调用 FoundationModels 的系统模型，或用 URLSession 访问云端），宿主算完后调用
//!    [`ChooserHandle::deliver`] 把选中的文本送回来
//!
//! 两者同时安装时只使用打分器；只有在没有安装打分器时才使用宿主选词器。两者都没有安装时，
//! 调度器的行为与之前完全相同（HTTP 路径）。
//!
//! 本模块不依赖任何推理库：`ime-ai` 只定义接口，具体实现由依赖它的 crate 或宿主提供。
//!
//! # 过期与取消
//!
//! 每次 `rerank` 都会重新登记「最新一次击键在等哪个缓存键」（候选池 + 上文 + 拼音；不需要大模型时为空）：
//!
//! - **同一个键再次重排**（候选窗刷新、光标移动）：在途的工作继续，不重复投递；
//! - **键变了或不再需要结果**：在途的打分通过 [`CandidateScorer::cancel`] 中途退出；等待中的宿主请求作废，
//!   宿主收到 [`ChooserEvent::Cancel`]，之后为该编号送达的答复返回 [`ChooserDelivery::Stale`]；
//! - **下一个键已经按下、字母还没打出来**（[`crate::DualModeAiOrchestrator::hold_llm_work`]）：在途的打分多半马上作废，
//!   先通过 [`CandidateScorer::hold`] 停下省电；字母打出来时它被取消，没打出来就接着算；
//! - **任务不会堆积**：后台线程每次只取队列里最新的一个任务，较早的直接丢弃。即使打分器完全不响应取消，
//!   同一时刻也至多一个任务在执行、一个在排队；宿主一侧同一时刻至多一个等待中的请求；
//! - **取消来得太晚**（后台线程刚通过过期检查、还没进入 `score`，取消就已发出）：这次打分会跑完，
//!   结果对它自己的键仍然正确，照常写入缓存，但不触发刷新回调；代价只是多算一次；
//! - **用户上屏让结果作废**：`invalidate_cache_for_pinyin`（用户选词 / 上屏时调用）之前投递的打分任务，
//!   即使之后才算完也不写缓存——那次清理本来就是要去掉它。同一输入之后再次重排时会重新投递；
//! - **打分器或宿主回调 panic**：后台线程接住 panic 继续工作，只清理出事的那一个任务（不写缓存、不再等它），
//!   同一输入下次重排时重新请求；
//! - **打分结果不可用**（含 NaN，或全部是 `-inf`）：按打分失败处理，不写缓存、不打标签；
//! - **宿主请求超时**（[`HostChooser::timeout`]）：迟到的答复一律丢弃——候选列表在用户敲完几秒之后突然换首选，
//!   比不换更糟。请求还登记着时，答复返回 [`ChooserDelivery::TimedOut`]；同一输入再次重排（重新发出请求）、
//!   输入变了或结束之后，旧请求随之作废，宿主收到 [`ChooserEvent::Cancel`]，此后的答复返回 [`ChooserDelivery::Stale`]。
//!   超时之后 `inprocess_result_pending` 即返回 `false`；同一输入下次重排时会重新发出请求（又开始等）；
//! - **刷新回调**只在「结果刚写入缓存，且最新一次击键等的正是这个键」时触发，每个结果至多一次。
//!   打分器的结果在后台线程上触发，宿主选词器的结果在调用 [`ChooserHandle::deliver`] 的线程上触发。

use ime_core::decoder::WHOLE_WORD_MEMORY_MAX;
use ime_core::pinyin::can_segment_as_clean_full_syllables;
use ime_core::{Candidate, TRIGRAM_POOL_MAX_GAP};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// 交给进程内打分器 / 宿主选词器的候选池上限
pub const SCORING_POOL_MAX: usize = 12;
/// 有三元分时，候选池里按规则排序进来的候选至多这么多，其余名额留给三元模型看好的整句
const REGULAR_POOL_MAX: usize = 8;
/// 池里已有 [`SMALL_POOL`] 个候选时，靠三元分进池的门槛从 [`TRIGRAM_POOL_MAX_GAP`] 收紧到这么多（`log10`）。
/// 真人写的 3,668 句里，补充的整句落后 0.5 以内的每 12 条有 1 条是正确答案，0.5～1 每 36 条，1～1.5 每 93 条，
/// 1.5～2 每 518 条。不收紧，全键盘打字时模型每个键要多算一成，6,103 句里只多对 3 句
const CROWDED_POOL_TRIGRAM_GAP: f32 = 1.5;
/// 池里不足这么多个时不收紧：多算几个很便宜，而只剩一个候选时模型根本不会被调用（「饭吃了嘛」会挡住「饭吃了吗」）
const SMALL_POOL: usize = 4;
/// 三元分比第一名低这么多（`log10`，即概率差一万倍）、代价又比当前首选高出 [`HOPELESS_COST_GAP`] 的规则候选，
/// 不值得让模型算。收紧到 3.0 能再省 5% 的计算，但真人写的句子里会多丢几条正确答案
const HOPELESS_TRIGRAM_GAP: f32 = 4.0;
/// 见 [`HOPELESS_TRIGRAM_GAP`]
const HOPELESS_COST_GAP: f32 = 1.0;

/// 空闲态下一词异步重排候选头段上限（保持单批 <= 8 路并行）
pub const NEXT_WORD_SCORING_MAX: usize = 8;

/// 空闲态下一词异步重排时的词长归一化指数（`log P(w | ctx) / len(w)^alpha`）：
/// 避免端侧语言模型系统性偏袒单字高频词，同时保留多字固定搭配（如「配置很高」「安排一下」）的语义优势。
pub const NEXT_WORD_LEN_NORM_ALPHA: f64 = 0.75;

/// 空闲态下一词重排缓存容量上限
pub(crate) const NEXT_WORD_CACHE_MAX_ENTRIES: usize = 128;

/// 打分器的错误类型
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScoreError {
    /// 请求被 [`CandidateScorer::cancel`] 取消
    #[error("打分请求已取消")]
    Cancelled,
    #[error("打分失败: {0}")]
    Failed(String),
}

/// 打分器对一批候选的答复，各列与候选一一对应，只在同一次调用的候选之间可比
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CandidateScores {
    /// 每个候选在上文之后的对数似然，见 [`CandidateScorer::score`]
    pub log_likelihood: Vec<f64>,
    /// 句末闭合分 `log P("。" | 上文 + 候选)`；没有请求、或打分器不支持时为 `None`
    pub sentence_end: Option<Vec<f64>>,
    /// 每个候选被模型切成几个词元（除去共同的开头）；打分器不知道时为 `None`
    pub token_counts: Option<Vec<usize>>,
}

/// 进程内候选打分器。
///
/// 实现必须是 `Send + Sync`：[`CandidateScorer::score`] 在调度器的后台线程上调用，
/// [`CandidateScorer::cancel`] 在击键线程上调用。
pub trait CandidateScorer: Send + Sync {
    /// 模型标识（如 GGUF 文件名）。参与结果缓存键，更换模型后旧缓存自然失效。
    fn model_id(&self) -> String;

    /// 采纳结果时显示在候选标签里的简称（`[{简称} 优选]`）
    fn short_tag(&self) -> String {
        "端侧AI".to_string()
    }

    /// 返回每个候选在上文之后的对数似然（自然对数），顺序与 `candidates` 一致。
    ///
    /// 分数只需在同一次调用的候选之间可比。打分文本应按 [`crate::lm_text`] 的规则构造
    /// （引导语 + 上文末尾 + 规范化后的候选）：前缀用 [`crate::lm_text::lm_scoring_prefix_inprocess`]，
    /// 上文不超过 48 个字符时与 HTTP 路径的文本逐字节相同。
    ///
    /// 某个候选没有可比的分数时返回 `-inf`（它永远不会被选中）；含 NaN 或全部为 `-inf` 的结果按打分失败处理，
    /// 见 [`scores_are_usable`]。
    fn score(&self, context: &str, candidates: &[String]) -> Result<Vec<f64>, ScoreError>;

    /// 选词用的打分：对数似然之外，再附上裁决要用的词元数，`sentence_end` 为 `true` 时另附句末闭合分。
    /// 默认只有对数似然。
    fn score_for_choice(
        &self,
        context: &str,
        candidates: &[String],
        _sentence_end: bool,
    ) -> Result<CandidateScores, ScoreError> {
        let log_likelihood = self.score(context, candidates)?;
        Ok(CandidateScores { log_likelihood, ..CandidateScores::default() })
    }

    /// 协作式取消：让所有在此之前发起、尚未完成的 [`CandidateScorer::score`] 尽快返回
    /// [`ScoreError::Cancelled`]，并且不影响之后发起的请求。在击键线程上调用，不得阻塞。
    fn cancel(&self);

    /// `true`：结果多半用不上了，在途的和之后发起的打分先停下，不占处理器；`false`：接着算。
    /// 停下时仍要响应 [`Self::cancel`]，并且过一小段时间要自己接着算，不能一直等 `false`。
    /// 默认什么也不做（照常算完）。在击键线程上调用，不得阻塞。
    fn hold(&self, _held: bool) {}
}

/// 发给宿主选词器的一次请求
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChooserRequest {
    /// 请求编号（单调递增）；答复时原样传回 [`ChooserHandle::deliver`]
    pub id: u64,
    /// 结果缓存键（宿主可用来合并重复请求，不需要解析其内容）
    pub cache_key: String,
    /// 光标前的上文
    pub context: String,
    /// 当前的拼音输入串
    pub pinyin: String,
    /// 候选文本，第 0 项是当前首选。宿主只能从中选一个
    pub candidates: Vec<String>,
}

/// 调度器发给宿主选词器的事件
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChooserEvent {
    /// 新的选词请求
    Request(ChooserRequest),
    /// 编号为 `id` 的请求已经作废（用户继续输入、等待超时、安装了打分器，或选词器被卸载 / 替换），
    /// 宿主可以中止对应的任务。之后再为该编号送达的答复会被忽略。
    ///
    /// 不保证在同一编号的 [`ChooserEvent::Request`] 之后到达：请求先登记、后在后台线程上发出，
    /// 这期间别的线程安装打分器或更换选词器，会在它自己的线程上先发出 `Cancel`，同一编号的 `Request` 随后才到。
    /// 宿主要么按编号记住已经作废的请求，要么照常处理迟到的 `Request`——它的答复只会得到
    /// [`ChooserDelivery::Stale`]，不影响正确性。
    Cancel { id: u64 },
}

/// 宿主选词器的回调。应当立刻返回（把实际推理放进宿主自己的异步任务）。
///
/// 调用线程不固定：
/// - [`ChooserEvent::Request`]，以及因用户继续输入、等待超时而发出的 [`ChooserEvent::Cancel`]，
///   在调度器的后台线程上调用；
/// - 安装打分器（`set_candidate_scorer`）或安装 / 卸载 / 替换选词器（`set_host_chooser`）时作废等待中的请求，
///   `Cancel` 在**调用这两个方法的线程**上同步发出，此时调用方往往还持有它自己的锁
///   （经 `ime-ffi` 调用时是会话锁）。
///
/// 因此回调里不能再调用调度器所有者的任何会加锁的接口（否则自己等自己），也不要假设事件之间的线程亲和性。
/// 两个线程上的事件没有先后保证，见 [`ChooserEvent::Cancel`]。回调里 panic 会被后台线程接住，那一次请求作废。
pub type ChooserCallback = Arc<dyn Fn(ChooserEvent) + Send + Sync>;

/// 宿主选词器的注册信息
#[derive(Clone)]
pub struct HostChooser {
    /// 后端标识（如 `apple_fm`、`cloud`）。参与结果缓存键
    pub backend_id: String,
    /// 采纳结果时显示在候选标签里的简称（`[{简称} 优选]`）
    pub short_tag: String,
    /// 单次请求的等待时限：超过后不再等它，迟到的答复被丢弃（见 [`ChooserDelivery::TimedOut`]）
    pub timeout: Duration,
    pub callback: ChooserCallback,
}

impl HostChooser {
    /// 默认等待时限
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(4000);

    pub fn new(backend_id: impl Into<String>, short_tag: impl Into<String>, callback: ChooserCallback) -> Self {
        Self {
            backend_id: backend_id.into(),
            short_tag: short_tag.into(),
            timeout: Self::DEFAULT_TIMEOUT,
            callback,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

/// [`ChooserHandle::deliver`] 对一次答复的处理结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChooserDelivery {
    /// 已采纳：写入结果缓存；若最新一次击键仍在等这个结果，同时触发刷新回调
    Accepted,
    /// 宿主表示没有结果（`None` 或空串）：请求结束，不写缓存，候选保持规则重排的结果
    NoAnswer,
    /// 答复的文本不在该请求的候选池内：丢弃
    Implausible,
    /// 编号不是当前等待中的请求（已经作废：被更新的击键或超时后重新发出的请求取代、不再需要结果、换了后端；
    /// 已经答复过；或从未发出）：丢弃
    Stale,
    /// 请求还登记着，但超过等待时限才送达：丢弃（超时的请求作废之后才送达的是 [`Self::Stale`]）
    TimedOut,
}

/// 挑选交给进程内打分器 / 宿主选词器的候选池，第 0 项是当前首选。模型每多算一句就多花一份时间和电，
/// 所以名额给还有希望的候选：
///
/// - 规则候选按当前排序取前 [`REGULAR_POOL_MAX`] 个，三元模型和规则都不看好的跳过（[`HOPELESS_TRIGRAM_GAP`]）。
///   个人记忆词、用了三元模型看不到的词的候选（没有三元分）不会因此被跳过；
/// - 剩下的名额按三元分从高到低，给离第一名不到 [`TRIGRAM_POOL_MAX_GAP`] 的整句：规则没想到的（`[三元备选]`），
///   和规则排在后面的。池里已有几个候选时，这个门槛收紧到 [`CROWDED_POOL_TRIGRAM_GAP`]；
/// - 没有三元分时（英文、中英混输、简拼）按当前排序取前 [`SCORING_POOL_MAX`] 个。
///
/// 合理性约束：
///
/// 1. 必须覆盖整段输入——只覆盖部分输入的前缀候选与整句候选长度不同，似然不可比；
/// 2. 文本（忽略显示用空格）去重；纯 ASCII 候选另外忽略大小写，只留排在前面的那个
///    （`Docker` / `docker` 是同一个词的两种写法，哪种写法更「通顺」不该由语言模型决定）；
/// 3. 剔除模糊音纠错候选（`[纠错…]`，当前首选除外）——语言模型只知道哪个词更常见，
///    不知道用户实际敲的是哪个音，放进池里只会让更常见的近音词顶掉用户敲对的词（「自拍」→「指派」）；
/// 4. 当前首选是词库整词（单段、非纠错）时，只允许其它整词参与——与 HTTP 路径相同的保护，
///    防止「可以 + 乐」这类多段拼凑推翻词库整词；
/// 5. 当前首选是用户原样敲出来的英文（文本是纯 ASCII，且编码 [`Candidate::preedit`] 去掉分隔符后的字母数等于
///    [`Candidate::consumed_len`]，如 `CPU<cpu>`、`Intel<intel>`、`bug<bug>`），或者是带这样的英文词、每个字母都敲全了的
///    整句（「这个 cached 有问题」）时，剔除要猜字母的候选（[`guesses_untyped_letters`]）：简拼展开（`菜谱<cai'pu>`、
///    `失去了<shi'qu'le>`）、英文补全（`intelligent<intelligent>`），和有的字只敲了声母的（`cached` 下的「cache 的」）。
///    理由与第 3 条相同：模型只看得到上文之后哪个词更通顺，看不到用户敲的就是 c-p-u。
///    一个字母都不用猜的候选不受影响（`AI<ai>` 与 `爱<ai>`、`API<api>` 与 `阿批<a'pi>` 是真正的歧义，仍交给模型，
///    只是中文要领先一截才换，见 [`total_scores`]）。
///    英文是因为用户选过才排到第一时，解码器本来更看好的中文也不剔除：`went` 本来先出「问题<wen'ti>」，
///    选过一次 went 之后，「他遇到的」后面还是由模型在两者之间定，选过的那次按先验算。
///    选过一次英文，再用 Qwen2.5-0.5B 测同一串字母（剔除 → 不剔除，括号里是没有这份记忆时）：
///    上文该出中文的 349 句对 49 → 301（315），中文里夹这个英文词的 101 句对 96 → 88（54），整句英文 45 句都对（39）。
///
/// 第 5 条只管「首选里的英文敲全了」这一种情况，其余的候选池与原来完全相同：
/// - 首选本身就是简拼展开或补全时（`pc` → 赔偿、`mac` → 马车、`java` → JavaScript），池里的候选都是同一类猜测，
///   敲全了的候选（`Mac<mac>`、`java<java>`）也照常参与；
/// - 首选是中文时不剔除。全拼输入下绝大多数候选的编码本来就与输入等长（`shiyan` → 实验 / 誓言 / 食盐）；
///   少数更长的（`qigu` 下的 `齐国<qi'guo>`）是解码器对「还没敲完」的预测，中文词之间用似然比较是公平的，
///   实测模型没有因此改错过（`phrase_split_cases.tsv` 里有 15 个这样的池）。而且中文整句的编码不能按字母数判断
///   是否敲全：`卫星城镇有<wei'xing'cheng'zhen y>` 末尾的简拼只显示敲出来的那个字母，
///   与 `卫星城真有<… zhen'you>` 其实是同一类候选；
/// - 没有编码信息的候选（`preedit` 为空）、输入里带用户自己敲的分隔符（`consumed_len` 比字母数多）时同样不剔除。
///
/// 与 HTTP 路径的 [`crate::OpenAiCompatibleClient::filter_plausible_candidates`]（上限 4 个，并按解码代价差剔除）
/// 相比，这里不单凭代价差剔除，上限也宽得多：那条过滤是为了防止 Top-256 近似打分与生成式选择题被凑数候选带偏；
/// 在中文同音词之间，精确的整词表对数似然能把不通顺的候选压到很低，只按代价过滤、只取前 4 个反而会把语境需要的
/// 低频同音词（如「誓言」「边城」）挡在候选池外。各种候选池策略的实测对照见 `tools/eval --explore`。
///
/// 但似然**不能**拿来让中文词与用户原样敲出的英文竞争，这正是第 5 条的来历：英文缩写接在中文上文之后，
/// 似然天然低于常见的中文词。没有第 5 条时，任意不相关的上文之后敲 `cpu`，Qwen2.5-0.5B 会把首选从 CPU 换成
/// 「菜谱」，`sql` → 失去了，`intel` → intelligent，`docker` → docker。`data/eval/english_cases.tsv`（68 个规则重排
/// 本来就对的英文 / 中英混输用例）上，没有第 5 条与大小写去重时 Qwen2.5-0.5B 改错 13 个、Qwen3-0.6B 改错 6 个，
/// 有了之后都是 0 个；其余用例集的候选池一个都没有变。
///
/// `top_memory` 是当前首选的个人记忆强度（[`UserMemory::boost`]），首选不是靠个人记忆排在第一时为 0
pub fn select_scoring_pool(candidates: &[Candidate], top_memory: f32) -> Vec<Candidate> {
    let max_len = candidates.iter().map(|c| c.consumed_len).max().unwrap_or(0);
    let mut top_is_exact_word = false;
    let mut top_code_letters = String::new();
    let mut top_trigram_score: Option<f32> = None;
    let mut top_cost = 0.0f32;
    // 首选是带精确英文词的中英混输整句（如「趁现在 AI」，不能让纯中文「趁现在艾」顶掉）
    let mut top_is_exact_bilingual = false;
    // 首选是用户原样敲出来的英文，或者带英文的整句，而且没有一个字母是猜的（第 5 条）
    let mut top_spells_out_english = false;
    let best_trigram = candidates
        .iter()
        .filter(|c| c.consumed_len == max_len)
        .filter_map(|c| c.trigram_score)
        .filter(|s| s.is_finite())
        .reduce(f32::max);
    let regular_cap = if best_trigram.is_some() { REGULAR_POOL_MAX } else { SCORING_POOL_MAX };
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<Candidate> = Vec::with_capacity(SCORING_POOL_MAX);
    // 靠三元分进池的：（比三元第一名落后多少，候选）
    let mut by_trigram: Vec<(f32, &Candidate)> = Vec::new();
    for c in candidates {
        if c.consumed_len != max_len
            || c.text.is_empty()
            || matches!(c.tag.as_str(), "[联想补全]" | "[记忆联想]")
        {
            continue;
        }
        let is_supplement = c.tag == TRIGRAM_SUPPLEMENT_TAG;
        let trigram_gap = best_trigram
            .zip(c.trigram_score.filter(|s| s.is_finite()))
            .map(|(best, score)| best - score);
        let near_best_trigram = trigram_gap.is_some_and(|gap| gap < TRIGRAM_POOL_MAX_GAP);
        let c_letters = code_letters_normalized(&c.preedit);
        let input_letter_len = typed_letter_count(c);
        let mut hopeless = false;
        if out.is_empty() {
            top_is_exact_word = c.segments.len() == 1 && !is_correction(c) && c.l1_cost < 13.55;
            top_code_letters = c_letters;
            top_trigram_score = c.trigram_score;
            top_cost = c.l1_cost;
            let full_code = top_code_letters.len() == input_letter_len;
            top_is_exact_bilingual = !c.text.is_ascii()
                && c.tag == "[中英混输]"
                && full_code
                && c.text.bytes().any(|b| b.is_ascii_alphabetic());
            top_spells_out_english =
                is_typed_english(c) || (top_is_exact_bilingual && !guesses_untyped_letters(c));
        } else {
            let is_diff_reading_same_len = !top_code_letters.is_empty()
                && top_code_letters.len() == input_letter_len
                && c_letters.len() == input_letter_len
                && c_letters != top_code_letters;
            let is_context_supported_split =
                c.segments.len() == 2 && c.l1_inferred_colloc_bonus > 0.0;
            let beats_top_without_memory =
                top_memory > 0.0 && c.l1_cost < top_cost + top_memory.min(WHOLE_WORD_MEMORY_MAX);
            let is_trigram_preferred_long_split = c.text.chars().count() >= 3
                && match (c.trigram_score, top_trigram_score) {
                    _ if is_supplement => true,
                    (Some(score), Some(top)) => score > top,
                    // 首选用了三元模型看不到的词，没有分数可比：只放行三元模型看好的
                    _ => near_best_trigram,
                };
            if is_correction(c)
                || (top_is_exact_word
                    && c.segments.len() != 1
                    && !is_diff_reading_same_len
                    && !is_context_supported_split
                    && !is_trigram_preferred_long_split)
                || (top_spells_out_english && guesses_untyped_letters(c) && !beats_top_without_memory)
                || (top_is_exact_bilingual && !c.text.bytes().any(|b| b.is_ascii_alphabetic()))
            {
                continue;
            }
            hopeless = trigram_gap.is_some_and(|gap| gap >= HOPELESS_TRIGRAM_GAP)
                && c.l1_cost - top_cost >= HOPELESS_COST_GAP
                && !c.tag.starts_with("[记忆");
        }
        if !is_supplement && !hopeless && out.len() < regular_cap {
            if seen.insert(pool_dedupe_key(&c.text)) {
                out.push(c.clone());
            }
        } else if let Some(gap) = trigram_gap.filter(|_| near_best_trigram) {
            by_trigram.push((gap, c));
        }
    }
    by_trigram.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (gap, c) in by_trigram {
        let room = if gap < CROWDED_POOL_TRIGRAM_GAP { SCORING_POOL_MAX } else { SMALL_POOL };
        if out.len() >= room {
            break;
        }
        if seen.insert(pool_dedupe_key(&c.text)) {
            out.push(c.clone());
        }
    }
    out
}

/// 三元模型补进来的整句（规则解码器没有给出）的标签
const TRIGRAM_SUPPLEMENT_TAG: &str = "[三元备选]";

/// 候选是模糊音 / 错键纠错猜出来的，不是用户原样敲出来的音。易错音里只有近义的那类（`[错音·近义]`）算：
/// 普通的 `[错音]`（如 `hundun` →「馄饨」）用户就是这么读的
pub(crate) fn is_correction(c: &Candidate) -> bool {
    c.tag.starts_with("[纠错") || c.tag.starts_with("[错音·近义")
}

/// 这个候选对应用户敲的几个字母（用户自己敲的分隔符不算；没有分段信息时按输入长度算）
fn typed_letter_count(c: &Candidate) -> usize {
    if c.segment_spans.is_empty() {
        c.consumed_len
    } else {
        c.segment_spans.iter().map(|s| s.end.saturating_sub(s.start)).sum()
    }
}

/// 候选里有没有猜出来的字母：编码比敲的长（`菜谱<cai'pu>`、`intelligent`），或者有的字只敲了声母。
/// 后一种光数字母看不出来：`cached` 下的「cache 的」，编码展示串只显示敲出来的那个 `d`。
/// 自造词的编码可能没有分隔符（「谭宁」是 `tanning`），所以看整段能不能拆成完整的音节
fn guesses_untyped_letters(c: &Candidate) -> bool {
    code_letters_normalized(&c.preedit).len() > typed_letter_count(c)
        || c.segment_spans.iter().any(|s| !s.text.is_ascii() && !can_segment_as_clean_full_syllables(&s.code_key))
}

/// 用户原样敲全的英文：文本是纯 ASCII，编码的字母数正好等于敲的字母数（`cache<cache>`，不是 `intelligent<intel>`）
fn is_typed_english(c: &Candidate) -> bool {
    c.text.is_ascii() && code_letters_normalized(&c.preedit).len() == typed_letter_count(c)
}

/// 候选编码（[`Candidate::preedit`]）剥离音节分隔符 `'` 与空白并小写化后的纯字母串
pub(crate) fn code_letters_normalized(preedit: &str) -> String {
    preedit
        .chars()
        .filter(|c| *c != '\'' && !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// 候选池去重用的键：去掉显示用空格；纯 ASCII 文本另外忽略大小写
fn pool_dedupe_key(text: &str) -> String {
    let bare = strip_whitespace(text);
    if bare.is_ascii() {
        bare.to_ascii_lowercase()
    } else {
        bare
    }
}

/// 候选池文本的指纹，放进结果缓存键里：同一上文 + 拼音下，候选池会随固定分段（选了前缀候选再撤销）而变，
/// 为旧池算出的结果不能算作新池的缓存命中，在途的旧池任务也不能算作「正在算这一个」。
/// 只要求在进程内稳定（缓存不落盘）。
pub(crate) fn pool_fingerprint(pool: &[String]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    pool.hash(&mut hasher);
    hasher.finish()
}

/// 一组分数能不能用来裁决：含 NaN（数值故障），或者没有任何一个高于 `-inf`（没有一个候选打得出分），都不能。
/// 个别候选为 `-inf` 是合法的（打分器表示「这个候选没有可比的分数，不能选它」）。
pub fn scores_are_usable(scores: &[f64]) -> bool {
    !scores.iter().any(|s| s.is_nan()) && scores.iter().any(|s| *s > f64::NEG_INFINITY)
}

/// 候选和敲的字母是什么关系。英文和中文之间怎么比要看它，见 [`total_scores`]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Spelling {
    /// 敲全的英文（`page`）
    English,
    /// 猜的英文长词（敲 `page` 时的 pages）
    LongerEnglish,
    /// 每个字都敲全了拼音的中文（`page` 下的「怕个」）
    Chinese,
    /// 其余：有字母是猜的或改过的中文、中英混写
    #[default]
    Other,
}

impl Spelling {
    fn of(c: &Candidate) -> Self {
        if is_typed_english(c) {
            Self::English
        } else if c.text.is_ascii() {
            Self::LongerEnglish
        } else if is_correction(c) || guesses_untyped_letters(c) || c.text.bytes().any(|b| b.is_ascii_alphabetic()) {
            Self::Other
        } else {
            Self::Chinese
        }
    }
}

/// 一个候选在模型分之外参与裁决的信号，来自解码器、三元模型和个人记忆，用法见 [`total_scores`]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CandidateSignals {
    /// 三元分（`log10`，含多音词读音先验）。没有三元分、或用了三元模型看不到的词时为 `None`
    pub trigram_score: Option<f32>,
    /// 极端不对称的多音词按次要读音敲出来时的罚分（nat）
    pub reading_penalty: f32,
    /// 用户选定几个字之后，这个候选换掉没动过的字的罚分（nat）
    pub change_cost: f32,
    /// 解码路径上相邻两个词的语料搭配（「去｜冲绳」）
    pub adjacent_evidence: f32,
    /// 句式规则加上的证据，见 [`Candidate::l1_grammar_evidence`]
    pub grammar_evidence: f32,
    /// 隔着别的词推出来的搭配（「私立｜好像都要｜住校」），和句末构式（「内容｜里吧」「改明天了」）
    pub inferred_evidence: f32,
    /// 个人记忆，见 [`UserMemory::prior`]
    pub memory_prior: f32,
    /// 解码器代价，越小越好
    pub l1_cost: f32,
    /// 规则解码器没有给出、由三元模型补进来的整句。它的 `l1_cost` 是合成的，不参与裁决
    pub is_supplement: bool,
    /// 模糊音 / 错键纠错猜出来的，见 [`is_correction`]（只有当前首选可能是）
    pub is_correction: bool,
    /// 文本里「她」「它」的个数，见 [`UNMARKED_PRONOUN_PRIOR`]
    pub marked_pronouns: u8,
    pub spelling: Spelling,
}

impl CandidateSignals {
    pub fn new(c: &Candidate, memory: UserMemory) -> Self {
        Self {
            trigram_score: c.trigram_score,
            reading_penalty: c.l1_reading_penalty,
            change_cost: c.l1_change_cost,
            adjacent_evidence: c.l1_colloc_bonus - c.l1_grammar_evidence,
            grammar_evidence: c.l1_grammar_evidence,
            inferred_evidence: c.l1_inferred_colloc_bonus,
            memory_prior: memory.prior(),
            l1_cost: c.l1_cost,
            is_supplement: c.tag == TRIGRAM_SUPPLEMENT_TAG,
            is_correction: is_correction(c),
            marked_pronouns: c.text.chars().filter(|ch| matches!(ch, '她' | '它')).count().min(9) as u8,
            spelling: Spelling::of(c),
        }
    }
}

/// 句末闭合分 `log P("。" | 上文 + 候选)` 的系数。取 1 正好是「这句话到此说完」的对数概率，
/// 但用户常常只打半句，所以打个折
const SENTENCE_END_WEIGHT: f64 = 0.55;
/// 每个词元补回多少。「冲绳」「住校」「编译」不在模型的词表里，要逐字拼出来，「重生」「注销」「变异」是一个词元；
/// 小模型对要拼的词估得偏低，与它们在句子里合不合适无关。只按「词元数 − 词数」补试过，没有更好
const TOKEN_BONUS: f64 = 1.2;
/// 三元分（`log10`）的系数
const TRIGRAM_WEIGHT: f64 = 0.75;
/// 池里有三元分、这个候选没有时，按池里最低的再低这么多算
const TRIGRAM_MISSING_GAP: f64 = 0.5;
/// 相邻搭配证据的系数，只算当前首选也有的那部分，以 [`ADJACENT_EVIDENCE_CAP`] 封顶
const ADJACENT_EVIDENCE_WEIGHT: f64 = 2.5;
const ADJACENT_EVIDENCE_CAP: f64 = 1.75;
/// 比当前首选多出来的相邻搭配证据的系数：解码器排首选时已经用过它，候选又多，总有几个碰巧凑出搭配
/// （「只剩最后｜一角」），所以轻得多
const EXTRA_ADJACENT_EVIDENCE_WEIGHT: f64 = 0.6;
const EXTRA_ADJACENT_EVIDENCE_CAP: f64 = 3.0;
/// 没有上文时，句式证据（「游了半小时｜泳」）的系数。隔着别的词，小模型和三元模型常常看不出来
const GRAMMAR_EVIDENCE_WEIGHT: f64 = 3.0;
/// 没有上文时，间接搭配证据（「内容｜里吧」「私立｜好像都要｜住校」）的系数
const INFERRED_EVIDENCE_WEIGHT: f64 = 2.5;
/// 有上文时上面两种证据的系数：模型看得更准，规则要让得过明确的上文（「病毒｜还是先变异」「警方已经｜证实」）
const STRUCTURE_EVIDENCE_WEIGHT_WITH_CONTEXT: f64 = 2.0;
/// 三元模型补进来的整句要扣的分：规则没想到的句子，要求模型多一点把握
const SUPPLEMENT_PENALTY: f64 = 1.75;
/// 没有上文时，解码器代价每比当前首选高 1 扣多少。有上文时不扣：代价里含个人记忆，而且上文比词频可靠
const COST_WEIGHT_WITHOUT_CONTEXT: f64 = 0.45;
/// 整池都没有三元分时（内置小词库、中英混输），词频只剩解码器代价这一个来源，要重一些
const COST_WEIGHT_WITHOUT_TRIGRAM: f64 = 1.0;
/// 没有上文时给当前首选加的分：上面各项之外，解码器还用了整词、切分、语法等规则。有上文时模型看得更准，不加
const TOP_PRIOR_WITHOUT_CONTEXT: f64 = 0.7;
/// 没有上文时，每个「她」「它」扣多少。三个字同音，没有上文多半看不出指谁：同一句只换代词，模型分差的中位数
/// 只有约 0.5，对错各半，所以偏向最常用的「他」。有上文时模型分得很清楚（中位数约 3），不扣
const UNMARKED_PRONOUN_PRIOR: f64 = 1.0;
/// 当前首选是纠错结果时要扣的分：用户多半没有打错，精确的候选只要差不多通顺就该用它
const CORRECTION_PENALTY: f64 = 2.0;
/// 有上文时给敲全的英文加的分：同一串字母最常见的中文，代价每比 [`COMMON_CHINESE_COST`] 高 1 就加 1，最多加这么多。
/// 来历和测量见 [`total_scores`]
const TYPED_ENGLISH_LEAD_MAX: f64 = 4.0;
/// 解码器代价不高于这个数的中文算常见：「我们」7.2、「立刻」7.9、「那么」9.1。「次」「爱」在 10 上下，「擦车」14.1，「喝热」17.1
const COMMON_CHINESE_COST: f64 = 9.5;

/// 个人记忆强度（`UserDict::user_boost`，每次默认上屏 +2.8、主动改选 +6.5、上限 12，约 7 天半衰期）
/// 折算成对数似然时乘的系数。0.25 意味着空格接受过的词最多相当于 3 nat 的先验。
///
/// # 为什么不让个人记忆直接挡住模型
///
/// 原先的做法（HTTP 路径仍然如此）是：首选一旦带 `[记忆·N次]` 标签就不再请求大模型。问题在于同一串拼音
/// 在不同上文里要选不同的词（「做实验」/「立下誓言」），而个人记忆不分上文——用户上屏过其中一个之后，
/// 这串拼音就再也轮不到模型，剩下的只有「上次用的那个」。用 `crates/ime-ffi/examples/ffi_session`
/// 模拟用户连续输入并上屏（107 个同音异境用例 `data/eval/alternating_cases.tsv`，Qwen2.5-0.5B；
/// 每轮把全部用例换个顺序输入一遍，首选不对就像用户一样改选）：
///
/// | 做法 | 第 1~6 轮首选正确数（共 107） |
/// |---|---|
/// | 没有任何记忆（每个用例换新引擎） | 106 |
/// | 记忆挡住模型（原先的做法） | 46 → 32 → 21 → 10 → 11 → 17 |
/// | 记忆作先验，系数 0.25（另加上文相关的纠正记忆；这一行是加主动改选倍数之前测的） | 103 → 107 → 107 → 107 → 107 → 107 |
/// | 同上，系数 0.5 / 1.0 | 103 → 107 → … / 102 → 106 → 107 → … |
///
/// 换一批上文（`alternating_cases_b.tsv`，拼音与目标相同、上文不同）接着输入：原先的做法 47 → 34 → 19，
/// 记忆作先验 103 → 107 → 107，与没有记忆时模型在这批用例上的成绩（103）相同。加上主动改选的倍数之后的会话结果见下面。
///
/// # 系数怎么定：三个方向不同的测试
///
/// - **习惯词**（`ffi_session --skew 8`）：同一拼音里先把一个词用空格连续上屏 8 遍（记忆强度到上限），
///   再在各自的上文里输入其余的同音词（共 63 个）。上文是对的，记忆不该挡住模型。
/// - **教会的词**（`ffi_session --teach 5`，`data/eval/habit_neutral_cases.tsv`）：44 组拼音，每组在一个中性上文里
///   把模型没选的那个同音词主动改选出来，再看换一个中性上文时它还在不在首位。只算第 1 行确实经过改选的组
///   （Qwen3 34 组、Qwen2.5 37 组；其余的组第一次就已经是首选）。上文给不出判断，该听用户的。
/// - **反过来**（`ffi_session --teach 3`，`data/eval/habit_reversal_cases.tsv`）：同样教会一个词之后，
///   同音的另一个词出现在它自己明确的上文里，看模型还能不能选对。上文是对的，记忆不该挡住模型。
///
/// 结果（Qwen3-0.6B / Qwen2.5-0.5B；习惯词一列是 2026-11-11 测的，后两列 2026-11-12；「教会的词」「反过来」的分母都是 34 / 37）：
///
/// | 做法 | 习惯词（共 63） | 教会的词：换个上文仍在首位 | 反过来：另一个词仍能选对 |
/// |---|---|---|---|
/// | 记忆不影响模型 | 62 / 62 | 1 / 10 | 34 / 37 |
/// | 原先的做法（记忆挡住模型） | 0 / 0 | 34 / 37 | 0 / 0 |
/// | 一律按 0.1 折算 | 58 / 59 | 1 / 11 | 34 / 37 |
/// | 一律按 0.25 折算 | 54 / 58 | 9 / 13 | 34 / 37 |
/// | 一律按 0.5 折算 | — / 48 | 19 / 22 | 33 / 36 |
/// | 空格 0.25，主动改选再乘 2 | 54 / 58 | 19 / 22 | 33 / 36 |
/// | **空格 0.25，主动改选再乘 3（现在的做法）** | **54 / 58** | **25 / 29** | **30 / 33** |
/// | 空格 0.25，主动改选再乘 4 | 54 / 58 | 32 / 34 | 27 / 28 |
/// | 空格 0.25，主动改选再乘 6（这一行另加了「有争议时不放大」，对后两项没有影响） | 54 / 58 | 34 / 36 | 7 / 9 |
///
/// - 只用一个系数顾不全：主动改选过的词在「一律按 0.5」和「改选乘 2」下的先验本来就一样（0.5 × 6.5 = 0.25 × 2 × 6.5），
///   后两项也就一样；但前者把空格接受的习惯也加倍，Qwen2.5 的习惯词少对 10 个（Qwen3 没测）。
///   区别在用户做了什么：空格接受只说明用户不反对，主动改选说明模型对这个用户选错了，所以两种记忆分开折算。
/// - 改选的倍数在「教会的词」和「反过来」之间此消彼长：两项加起来，倍数 3 时 Qwen3 55、Qwen2.5 62，
///   倍数 4 时 59、62，最多；倍数 6 时「反过来」只剩 7 / 9，倍数 10 时全错。
/// - 取 3 不取 4，看同音异境的会话模拟（同一批上文 3 轮 / 换一批上文 3 轮，共 107）：
///   倍数 1 时两个模型都是 103→107→107 / 103→107→107；倍数 3 时 Qwen3 103→107→107 / 105→107→107，
///   Qwen2.5 103→106→107 / 104→107→107；倍数 4 时 Qwen3 103→106→106 / 103→107→107，
///   Qwen2.5 103→106→107 / 104→105→107，又多错几条。差得不多，但两项加起来 4 也没有明显好处（Qwen3 多 4、Qwen2.5 持平），
///   取不那么激进的 3。
/// - 也试过「这串拼音已有两个以上带记忆的词时不放大」：倍数 3 时会话后几轮全对，但换一批上文的第一轮
///   少对 1–2 条（主动改选的记忆本来在帮忙），另外三项不变，所以没有采用。
/// - 「教会的词」原先按每组后 4 行合计（共 176）统计，把第一次就是首选、没经过改选的组也算了进去
///   （倍数 3 时 160 / 161，倍数 4 时 169 / 168），现在只算教过的组。
///
/// 2026-12-24 裁决改成一步加总（[`total_scores`]）后，系数没有变，用 Qwen2.5 新旧两个量化文件重测（改前 → 改后）：
/// 习惯词 59 → 57、59 → 58（共 63），教会的词 29/38 → 31/37、29/39 → 30/37，反过来 35/38 → 32/37、36/39 → 34/37，
/// 同音异境的会话模拟第 2 轮起仍然全对（只有旧文件第 3 轮错 1 句）。
///
/// 模型判断错误、需要用户纠正、而且上文末尾完全相同的地方，另由上文相关的纠正记忆（`UserDict::record_context_choice`）记住。
///
/// 改过的整句（`UserDict::record_sentence_choice`）换了上文再打，用同样的先验：改过一次相当于 4.9 nat。
/// 同一句换了上文，和同音的另一句出现在自己的上文里，两头都量过（全键盘，Qwen2.5-0.5B）：
///
/// | 先验（nat） | 0（没有记忆） | 1.5 | 2.3 | 3.8 | **4.9** | 6.8 |
/// |---|---|---|---|---|---|---|
/// | 改过的 7 个字以上的句子，换了上文仍排首位（共 203） | 65 | 117 | 136 | 169 | **182** | 193 |
/// | 改过一句之后，同音的另一句在自己的上文里排首位（共 30） | 28 | 25 | 24 | 23 | **21** | 15 |
///
/// 只差「他」「她」「它」的不在这 30 句里，`ime-session` 给它们的先验少 3 nat，见那里的 `OTHER_PERSON_BOOST_GAP`。
pub const USER_PRIOR_WEIGHT: f64 = 0.25;

/// 主动改选过（没要首选、点了这个词）的词，个人记忆强度再乘的倍数：最多相当于 9 nat 的先验。
///
/// 空格接受首选只说明用户不反对，主动改选才说明「对我来说模型选错了」。只按记忆强度一视同仁时，
/// 两种情况分不开：系数大了，空格养成的习惯会盖过上文给出的明确判断；系数小了，用户纠正过的词换个上文又被模型换掉。
/// 测量见 [`USER_PRIOR_WEIGHT`] 的表（习惯词、教会的词、反过来三个测试）。由 [`UserMemory::prior`] 乘上它：调用方（`ime-session`）
/// 只需交出记忆强度，并说明这个词有没有主动改选过
pub const EXPLICIT_CHOICE_PRIOR_FACTOR: f32 = 3.0;

/// 调用方交给调度器的某个候选文本的个人记忆（见 [`crate::DualModeAiOrchestrator::rerank_with_user_priors`]）。
///
/// 两处用法取不同的值：
/// - 进程内打分器的先验用 [`Self::prior`]：主动改选过的词乘 [`EXPLICIT_CHOICE_PRIOR_FACTOR`]；
/// - [`crate::ChooserMemoryPolicy::Contested`] / `Taught` 判断「近期有没有用过」时，拿没乘倍数的 [`Self::boost`]
///   与 [`crate::CONTESTED_MEMORY_MIN`] 比较——那个门槛按记忆强度本身定，见它的说明；`Taught` 另看 [`Self::explicit`]。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct UserMemory {
    /// 时间衰减后的记忆强度（`ime-core` 的 `UserDict::user_boost`：空格上屏一次 +2.8、主动改选一次 +6.5、
    /// 上限 12、半衰期约 7.3 天），没有记忆为 0
    pub boost: f32,
    /// 这个词是否被主动改选过（`UserWordRecord::explicit_count > 0`）
    pub explicit: bool,
}

impl UserMemory {
    /// 参与裁决的先验：主动改选过的词乘 [`EXPLICIT_CHOICE_PRIOR_FACTOR`]。
    /// 记忆强度只取有限的正数，负数、NaN、无穷大都按 0 算
    pub fn prior(self) -> f32 {
        if !(self.boost.is_finite() && self.boost > 0.0) {
            return 0.0;
        }
        if self.explicit {
            self.boost * EXPLICIT_CHOICE_PRIOR_FACTOR
        } else {
            self.boost
        }
    }
}

/// 裁决：把每个候选的各项信号折算成 nat，和模型分加成一个总分，总分最高的就是首选（[`choose_by_total`]）。
///
/// # 为什么一步加总，不设「领先多少才换」的门槛
///
/// 2026-12-24 以前分两步：先按模型分、词频和搭配证据定一个首选，换掉它要领先 2.3；再加上三元分和句末分，
/// 换掉第一步的结果又要领先 2.0 以上。规则和三元模型的意见已经在分数里，门槛等于把它们重复算了一遍：
/// 真人写的 3,668 句里，模型选对了、却被门槛和罚分压住的有 162 句。现在每项信号只按自己的份量算一次。
///
/// 首选正确的句数（真实引擎，Qwen2.5-0.5B，每句都是新引擎，括号里是变好 / 变差的句数）：
///
/// | 用例 | 两步 | 一步 |
/// |---|---|---|
/// | 真人写的 3,668 句 | 2,857 | 2,946（123 / 34） |
/// | 以前修过的 1,927 句 | 1,841 | 1,851（19 / 9） |
/// | 日常短句 508 条（全拼、九宫格各 254） | 351 | 358（12 / 5） |
/// | 故意打错音、错键的 2,000 句 | 740 | 738（2 / 4） |
/// | 模型写的 5,600 句 | 4,309 | 4,459（209 / 59） |
/// | 另外新写、没有用来调系数的 484 条（全拼、九宫格各 242） | 369 | 374（11 / 6） |
///
/// 系数是看着前五组定的：交叉验证（用其中五分之四定系数，在剩下五分之一上算分）说明第一行大约虚高 12 句；最后一行没有参与。
/// 单独把任何一个系数挪动 15%，前三组合计变化不超过 0.3%。
/// 模型自己写的句子不能单独拿来定系数：它们偏向模型，会让其他信号显得没用。
///
/// # 几项信号为什么这样算（比例都在第一行那 3,668 句上统计）
///
/// - **词元数**（[`TOKEN_BONUS`]）：答案和模型分最高的对手切得一样多时，答案的模型分低于对手的占 18%；答案多一个词元时占 38%，
///   少一个时只占 4%。
/// - **相邻搭配**：首选有搭配时，答案 86% 也有；首选没有、别的候选有时，答案在有搭配的里面只占 15%。所以只认首选也有的那部分，
///   别的候选多出来的算得很轻。
/// - **句式证据**：和相邻搭配混在一起会被一起封顶。离合词拆开这类最强的，有差别的 13 句里 10 句指向答案，以前修过的 18 句全对，
///   而模型和三元分都看不出来。
///
/// # 敲全的英文，中文要领先一截才能换掉
///
/// 接在中文后面，模型对英文词的估分偏低，逐字拼出来的中文又按词元数加分，敲全的英文就常被换成没有意义的中文：
/// `here` → 喝热，`sure` → 速热，`late` → 拉特。解码器自己也会先出中文：普通英文词没有词频，代价一律是 15.65，
/// 少见的中文也比它便宜，`tune` → 图呢，`tuna` → 吐纳，这时模型又不肯换过来。
/// 还有一条线索没有用上：这串字母当拼音念，念得出常见的词吗。除了「我们」（`women`）这样常见的词，敲的是英文词，要的多半就是英文。
///
/// 所以有上文时给敲全的英文（[`Spelling::English`]）加分，加多少看对手里最常见的中文有多常见（解码器代价）：
/// 不高于 [`COMMON_CHINESE_COST`] 的不加，每高 1 加 1，最多 [`TYPED_ENGLISH_LEAD_MAX`]。所有中文面对同一道门槛，
/// 它们之间的先后不变。上文明确时模型领先得多，照样换得过去（「感冒了要多｜喝热」领先 13）。
/// 没有上文时代价已经全数计入，不用再加。
///
/// 只在首选也敲全了的时候加（英文，或每个字都敲全拼音的中文）。首选里有字母是猜的（`went` → 问题）时，
/// 用户习惯只敲声母，两边都有可能，仍由模型定。这样也不会加给没打完的词：`accepti` 这种照敲的字母，
/// 只有拼不成完整的拼音、或者首选是猜的英文时，解码器才放进候选。
///
/// 猜的长词（[`Spelling::LongerEnglish`]）得分再高，也由敲全的词接替，和解码器里的排法一样（`apple` 在 AppleWatch 前面）：
/// 模型看好 Facebook，说明这里该是英文，而用户敲的是 `face`。用户选过那个长词的，记忆会让它当首选，这时不接替。
///
/// Qwen2.5-0.5B 首选正确的句数（「改后」包括 [`select_scoring_pool`] 第 5 条剔除只敲了声母的候选）：
///
/// | 用例 | 改前 | 改后 |
/// |---|---|---|
/// | 解码器先出英文，该出英文的 181 句 | 150 | 175 |
/// | 同上，该出中文的 84 句，专挑和英文词撞的 | 73 | 65 |
/// | 同上，后来另写的：该出英文 106 句 | 86 | 103 |
/// | 同上，该出中文 60 句 | 55 | 48 |
/// | 解码器先出中文，该出英文的 150 句 | 77 | 108 |
/// | 同上，该出中文的 168 句 | 161 | 161 |
/// | 真实句子里拼音正好也是英文词的 5,796 处中文 | 3,638 | 3,637 |
/// | 真人和模型写的 2,200 句 | 1,382 | 1,385 |
///
/// 换不过去的中文多是译名（阿曼达和 Amanda），在第 2 位附近，选过一次就按个人记忆算。
/// 两个参数在 9～10、3.5～5 之间怎么取，每行和现在最多差 4 句。门槛再低，「爱」「癌」会输给 AI；再高，`lake` 又会变成「拉客」。
/// 九宫格只知道数字，英文词进不了前几位，这两条规则对它没有影响（848 句首选全部不变）。
///
/// # 选定几个字之后，没动过的字
///
/// 用户看着整句只改了一处，别处多半是对的，换掉一个扣 2（[`Candidate::l1_change_cost`]，三元分里另有同样的一份）。
/// 真人写的 1,302 句（真实引擎，Qwen2.5-0.5B），首选错了就像用户一样逐个改对，每次都看有没有把原来对的字改坏：
///
/// | 换掉一个字扣多少 | 全键盘：232 句要改 | 九宫格：387 句要改 |
/// |---|---|---|
/// | 以前：选定的字还是词的边界，也不扣 | 选 310 次，改坏 46 个字 | 选 545 次，改坏 111 个字 |
/// | 0 | 选 292 次，改坏 23 个字 | 选 532 次，改坏 76 个字 |
/// | 1 | 选 285 次，改坏 3 个字 | 选 524 次，改坏 29 个字 |
/// | **2（现在的做法）** | **选 287 次，改坏 2 个字** | **选 523 次，改坏 13 个字** |
/// | 4 | 选 290 次，改坏 0 个字 | 选 537 次，改坏 2 个字 |
///
/// `-inf` 的模型分（打不出分的候选）加上什么都还是 `-inf`，永远不会被选中。
pub fn total_scores(scores: &CandidateScores, signals: &[CandidateSignals], has_context: bool) -> Vec<f64> {
    // 各项只取有限的正数：负数、NaN、无穷大都当作没有（`-inf` 的模型分加上 `+inf` 会变成 NaN）
    let positive = |v: f32| if v.is_finite() && v > 0.0 { f64::from(v) } else { 0.0 };
    let trigram = |s: &CandidateSignals| s.trigram_score.filter(|v| v.is_finite()).map(f64::from);
    let lowest_trigram = signals.iter().filter_map(trigram).reduce(f64::min);
    let trigram_missing = lowest_trigram.map_or(0.0, |lowest| lowest - TRIGRAM_MISSING_GAP);
    let cost_weight = match (has_context, lowest_trigram) {
        (true, _) => 0.0,
        (false, Some(_)) => COST_WEIGHT_WITHOUT_CONTEXT,
        (false, None) => COST_WEIGHT_WITHOUT_TRIGRAM,
    };
    let (grammar_weight, inferred_weight) = if has_context {
        (STRUCTURE_EVIDENCE_WEIGHT_WITH_CONTEXT, STRUCTURE_EVIDENCE_WEIGHT_WITH_CONTEXT)
    } else {
        (GRAMMAR_EVIDENCE_WEIGHT, INFERRED_EVIDENCE_WEIGHT)
    };
    let top = signals.first().copied().unwrap_or_default();
    let top_adjacent = positive(top.adjacent_evidence);
    let top_is_spelled_out = matches!(top.spelling, Spelling::English | Spelling::Chinese);
    let typed_english_lead = if has_context && top_is_spelled_out {
        let is_english = |s: &CandidateSignals| matches!(s.spelling, Spelling::English | Spelling::LongerEnglish);
        let chinese = signals.iter().filter(|s| !is_english(s) && s.l1_cost.is_finite());
        let commonest = chinese.map(|s| f64::from(s.l1_cost)).reduce(f64::min);
        commonest.map_or(0.0, |cost| (cost - COMMON_CHINESE_COST).clamp(0.0, TYPED_ENGLISH_LEAD_MAX))
    } else {
        0.0
    };
    let mut totals: Vec<f64> = scores
        .log_likelihood
        .iter()
        .enumerate()
        .map(|(i, &log_likelihood)| {
            let s = signals.get(i).copied().unwrap_or_default();
            let sentence_end = scores.sentence_end.as_ref().and_then(|e| e.get(i).copied()).filter(|v| v.is_finite());
            let tokens = scores.token_counts.as_ref().and_then(|t| t.get(i).copied()).unwrap_or(0);
            let adjacent = positive(s.adjacent_evidence);
            // 选过这个英文词的，个人记忆已经加过分：两份只算大的，不重复加
            let memory = USER_PRIOR_WEIGHT * positive(s.memory_prior);
            let prior = if s.spelling == Spelling::English { memory.max(typed_english_lead) } else { memory };
            let mut total = log_likelihood
                + SENTENCE_END_WEIGHT * sentence_end.unwrap_or(0.0)
                + TOKEN_BONUS * tokens as f64
                + TRIGRAM_WEIGHT * trigram(&s).unwrap_or(trigram_missing)
                // 模型只看汉字，不知道用户敲的是哪个音（`bianyi` 下的「便宜」），照解码器的罚分原样扣
                - positive(s.reading_penalty)
                // 也不知道用户看过哪一句、只改了哪里
                - positive(s.change_cost)
                + ADJACENT_EVIDENCE_WEIGHT * adjacent.min(top_adjacent).min(ADJACENT_EVIDENCE_CAP)
                + EXTRA_ADJACENT_EVIDENCE_WEIGHT * (adjacent - top_adjacent).clamp(0.0, EXTRA_ADJACENT_EVIDENCE_CAP)
                + grammar_weight * positive(s.grammar_evidence)
                + inferred_weight * positive(s.inferred_evidence)
                + prior;
            if s.is_supplement {
                total -= SUPPLEMENT_PENALTY;
            } else {
                total -= cost_weight * positive(s.l1_cost - top.l1_cost);
            }
            if !has_context {
                total -= UNMARKED_PRONOUN_PRIOR * f64::from(s.marked_pronouns);
            }
            if s.is_correction {
                total -= CORRECTION_PENALTY;
            } else if i == 0 && !has_context {
                total += TOP_PRIOR_WITHOUT_CONTEXT;
            }
            total
        })
        .collect();
    if top_is_spelled_out {
        let longer = totals.iter().zip(signals).filter(|(_, s)| s.spelling == Spelling::LongerEnglish);
        let longer = longer.map(|(total, _)| *total).fold(f64::NEG_INFINITY, f64::max);
        let typed = totals.iter_mut().zip(signals).filter(|(_, s)| s.spelling == Spelling::English);
        for (total, _) in typed.filter(|(total, _)| total.is_finite()) {
            *total = total.max(longer);
        }
    }
    totals
}

/// 第三名的总分最多比首选低多少（nat），再低就不显示。落后这么多的第三名，2,351 次里只对了 4 次
const THIRD_PLACE_MAX_GAP: f64 = 8.5;

/// 按总分选首选：返回最高分的下标，和其余候选的下标（分数从高到低）。
/// 并列时靠前的优先；`-inf` 的候选既不会当选，也不在其余候选里；没有一个有分数、或含 NaN 时保持当前首选。
pub fn choose_by_total(totals: &[f64]) -> (usize, Vec<usize>) {
    if totals.iter().any(|t| t.is_nan()) {
        return (0, Vec::new());
    }
    let mut order: Vec<usize> = (0..totals.len()).filter(|&i| totals[i] > f64::NEG_INFINITY).collect();
    if order.is_empty() {
        return (0, Vec::new());
    }
    order.sort_by(|&a, &b| totals[b].total_cmp(&totals[a]));
    let best = order.remove(0);
    (best, order)
}

/// 挑出候选栏里首选以外的两条整句：第二名和第三名。`order` 是除首选 `best` 外的候选，好的在前。
///
/// - 第二名落后再多也要：第 2 位总是整句，模型的结果到来前后，候选栏的样子才不会变来变去；
/// - 第三名落后太多就不要，位置让给前缀词；
/// - 「他」「她」「它」同音，换着来能占满两个位置。所以两条备选除了人称还得有别的不同；
///   内容和首选不同的，人称跟首选一样（首选「他怎么发货」，备选是「它怎么发货」和「他怎么发火」）；
/// - 英文词和照敲的字母不算，它们的位置另有规定。
pub(crate) fn pick_runner_ups(pool: &[String], totals: &[f64], best: usize, order: &[usize]) -> Vec<String> {
    let order: Vec<usize> = order.iter().copied().filter(|&i| !pool[i].is_ascii()).collect();
    let Some(&first) = order.first() else {
        return Vec::new();
    };
    let contents: Vec<String> = pool.iter().map(|t| ignoring_person(t)).collect();
    let person = |i: usize| pool[i].chars().filter(|c| matches!(c, '他' | '她' | '它'));
    let in_same_person = |i: usize, among: &[usize]| {
        let same = |&k: &usize| contents[k] == contents[i] && person(k).eq(person(best));
        if contents[i] == contents[best] { i } else { among.iter().copied().find(same).unwrap_or(i) }
    };
    let second = in_same_person(first, &order);
    let near: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&i| contents[i] != contents[second] && totals[best] - totals[i] <= THIRD_PLACE_MAX_GAP)
        .collect();
    let third = near.first().map(|&i| in_same_person(i, &near));
    std::iter::once(second).chain(third).map(|i| pool[i].clone()).collect()
}

/// 「他」「她」「它」看成同一个字，剩下的就是内容。三个字同音，指谁要看上文
pub fn ignoring_person(text: &str) -> String {
    text.replace(['她', '它'], "他")
}

/// 去掉全部空白字符（比较候选文本时忽略中英混排的显示用空格）
pub(crate) fn strip_whitespace(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// 把宿主答复的文本对齐到候选池：先精确匹配，再忽略空白匹配；匹配不到返回 `None`
pub(crate) fn match_choice_in_pool<'a>(choice: &str, pool: &'a [String]) -> Option<&'a str> {
    let trimmed = choice.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(hit) = pool.iter().find(|c| c.as_str() == trimmed) {
        return Some(hit.as_str());
    }
    let bare = strip_whitespace(trimmed);
    pool.iter()
        .find(|c| strip_whitespace(c) == bare)
        .map(|c| c.as_str())
}

/// 交给后台线程的一次进程内请求（打分器与宿主选词器共用）
pub(crate) struct InProcessJob {
    /// 任务编号（宿主选词器用它作为请求编号）
    pub(crate) job_id: u64,
    pub(crate) cache_key: String,
    pub(crate) pinyin_input: String,
    pub(crate) surrounding_context: String,
    /// 候选池文本，第 0 项为当前首选
    pub(crate) pool: Vec<String>,
    /// 与 `pool` 等长：各候选参与裁决的其余信号（宿主选词器用不到，可以为空）
    pub(crate) signals: Vec<CandidateSignals>,
    /// 投递时的缓存清理代次（`InProcessState::invalidation_epoch`）。打分结束时代次变了，
    /// 说明这期间用户上屏清过缓存，结果作废
    pub(crate) invalidation_epoch: u64,
}

/// 按长度归一化对数似然重排空闲态下一词候选头段（`protected_prefix` 项保持在前不参与重排）。
/// 若分数不可用（含 NaN、长度不符或全为 `-inf`），原样返回 `head`。
pub fn rerank_next_words_by_scores(
    head: &[String],
    scores: &[f64],
    protected_prefix: usize,
) -> Vec<String> {
    if head.is_empty() || scores.len() != head.len() || !scores_are_usable(scores) {
        return head.to_vec();
    }
    let protected = protected_prefix.min(head.len());
    if head.len() <= protected + 1 {
        return head.to_vec();
    }
    let mut order: Vec<usize> = (protected..head.len()).collect();
    order.sort_by(|&a, &b| {
        let score_of = |i: usize| -> f64 {
            let s = scores[i];
            if !s.is_finite() {
                return f64::NEG_INFINITY;
            }
            let clen = head[i].chars().count().max(1) as f64;
            s / clen.powf(NEXT_WORD_LEN_NORM_ALPHA)
        };
        let sa = score_of(a);
        let sb = score_of(b);
        sb.total_cmp(&sa).then_with(|| a.cmp(&b))
    });
    let mut out = Vec::with_capacity(head.len());
    out.extend_from_slice(&head[..protected]);
    for idx in order {
        out.push(head[idx].clone());
    }
    out
}

fn is_cjk_char(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c)
}

/// 后台线程执行的一次空闲态下一词异步重排任务（复用已常驻的 `CandidateScorer`，零额外模型与内存）
pub(crate) struct NextWordJob {
    pub(crate) job_id: u64,
    pub(crate) cache_key: String,
    pub(crate) surrounding_context: String,
    pub(crate) head: Vec<String>,
    pub(crate) protected_prefix: usize,
}

/// 击键线程对后台线程的指示
pub(crate) enum InProcessDispatch {
    /// 交给打分器
    Score(InProcessJob),
    /// 交给宿主选词器；`None` 表示只需清理已作废的等待项
    Choose(Option<InProcessJob>),
    /// 交给打分器执行空闲态下一词异步重排（仅空闲态有效，任何击键即刻取消）
    ScoreNextWords(NextWordJob),
}

/// 一次击键想要的大模型仲裁（已通过各项前置条件、候选池不少于 2 个）
pub(crate) struct InProcessRequest {
    pub(crate) cache_key: String,
    pub(crate) pinyin_input: String,
    pub(crate) surrounding_context: String,
    pub(crate) pool: Vec<String>,
    pub(crate) signals: Vec<CandidateSignals>,
}

/// 正在等待宿主答复的请求
struct PendingChoice {
    id: u64,
    cache_key: String,
    pool: Vec<String>,
    short_tag: String,
    deadline: Instant,
}

#[derive(Default)]
struct InProcessState {
    scorer: Option<Arc<dyn CandidateScorer>>,
    chooser: Option<HostChooser>,
    /// 最新一次击键正在等待的缓存键（已命中缓存或不需要大模型时为 `None`）。结果入缓存时据此决定是否触发刷新
    wanted_key: Option<String>,
    /// 已投递给后台线程、尚未结束的打分任务：(任务编号, 缓存键, 投递时的缓存清理代次)。同一时刻至多一个
    scoring: Option<(u64, String, u64)>,
    /// 已发给宿主、尚未答复的请求。同一时刻至多一个
    pending_choice: Option<PendingChoice>,
    /// 最近一次投递给后台线程、后台线程还没开始处理的宿主选词任务带的请求：(任务编号, 缓存键)。
    /// 后台线程开始处理这个任务时清除；那次投递只是作废等待中的请求（`Choose(None)`）时为 `None`。
    /// `result_pending` 据此判断最新一次击键等的键有没有请求排着队、等后台线程发出
    queued_choice: Option<(u64, String)>,
    next_id: u64,
    /// 缓存清理代次：每次 `invalidate_cache_for_pinyin`（用户选词 / 上屏）加一。
    /// 在此之前投递的打分任务不得再写缓存
    invalidation_epoch: u64,
    /// 打分器实例代次：每次 `set_scorer` 更换或卸载打分器加一。
    /// 旧打分器迟到返回的结果一律作废，不得写回已清缓存或干扰新打分器的等待状态
    scorer_generation: u64,
    /// 空闲态下一词异步重排正在等待的缓存键（任何击键/取消立即清零）
    wanted_next_words_key: Option<String>,
    /// 已投递给后台线程、尚未结束的下一词重排任务：(任务编号, 缓存键)
    scoring_next_words: Option<(u64, String)>,
}

/// 大模型裁决的缓存项：首选，和紧随其后的第二、三名（[`pick_runner_ups`]）。
/// 宿主选词器和云端模型只答首选，`backups` 为空
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CachedLlmPick {
    pub(crate) best: String,
    pub(crate) backups: Vec<String>,
    pub(crate) short_tag: String,
}

/// 结果缓存：缓存键 → [`CachedLlmPick`]
pub(crate) type LlmCache = Arc<Mutex<HashMap<String, CachedLlmPick>>>;
pub(crate) type NotifySlot = Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>;

/// 结果缓存的容量上限：超过后整体清空（与 HTTP 路径相同）
pub(crate) const LLM_CACHE_MAX_ENTRIES: usize = 512;

/// 打分器 / 宿主选词器的共享状态。击键线程、后台线程与宿主的答复线程都通过它协作。
///
/// 加锁顺序固定为 `state` → `llm_cache`；回调（刷新通知、宿主选词器回调）一律在释放 `state` 之后调用。
pub(crate) struct InProcessShared {
    llm_cache: LlmCache,
    next_word_cache: Mutex<HashMap<String, Vec<String>>>,
    notify_cb: NotifySlot,
    state: Mutex<InProcessState>,
}

impl InProcessShared {
    pub(crate) fn new(llm_cache: LlmCache, notify_cb: NotifySlot) -> Self {
        Self {
            llm_cache,
            next_word_cache: Mutex::new(HashMap::new()),
            notify_cb,
            state: Mutex::new(InProcessState::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, InProcessState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn cache_get(&self, key: &str) -> Option<CachedLlmPick> {
        self.llm_cache.lock().ok().and_then(|g| g.get(key).cloned())
    }

    fn notify(&self) {
        let cb = self.notify_cb.lock().ok().and_then(|g| g.clone());
        if let Some(cb) = cb {
            cb();
        }
    }

    /// 结果写入缓存。返回最新一次击键是否正在等这个结果（是则由调用方在释放锁之后触发刷新回调）。
    fn store(
        &self,
        state: &mut InProcessState,
        cache_key: &str,
        text: String,
        backups: Vec<String>,
        short_tag: String,
    ) -> bool {
        if let Ok(mut guard) = self.llm_cache.lock() {
            if guard.len() > LLM_CACHE_MAX_ENTRIES {
                guard.clear();
            }
            guard.insert(
                cache_key.to_string(),
                CachedLlmPick {
                    best: text,
                    backups,
                    short_tag,
                },
            );
        }
        Self::take_wanted(state, cache_key)
    }

    /// 若最新一次击键等的正是 `cache_key`，清除等待标记并返回 `true`（每个结果至多触发一次刷新）
    fn take_wanted(state: &mut InProcessState, cache_key: &str) -> bool {
        if state.wanted_key.as_deref() == Some(cache_key) {
            state.wanted_key = None;
            true
        } else {
            false
        }
    }

    fn take_wanted_next_words(state: &mut InProcessState, cache_key: &str) -> bool {
        if state.wanted_next_words_key.as_deref() == Some(cache_key) {
            state.wanted_next_words_key = None;
            true
        } else {
            false
        }
    }

    fn next_word_cache_get(&self, key: &str) -> Option<Vec<String>> {
        self.next_word_cache.lock().ok().and_then(|g| g.get(key).cloned())
    }

    fn store_next_words(&self, cache_key: &str, reranked_head: Vec<String>) {
        if let Ok(mut guard) = self.next_word_cache.lock() {
            if guard.len() > NEXT_WORD_CACHE_MAX_ENTRIES {
                guard.clear();
            }
            guard.insert(cache_key.to_string(), reranked_head);
        }
    }

    /// 空闲态下一词异步重排是否仍在等待结果
    pub(crate) fn next_words_pending(&self) -> bool {
        let state = self.lock();
        state.scorer.is_some() && state.wanted_next_words_key.is_some()
    }

    fn next_id(state: &mut InProcessState) -> u64 {
        state.next_id += 1;
        state.next_id
    }

    /// 当前生效的后端的缓存键前缀；两者都未安装时返回 `None`（走 HTTP 路径）
    pub(crate) fn active_cache_prefix(&self) -> Option<String> {
        let state = self.lock();
        if let Some(scorer) = &state.scorer {
            Some(format!("scorer:{}", scorer.model_id()))
        } else {
            state.chooser.as_ref().map(|c| format!("chooser:{}", c.backend_id))
        }
    }

    /// 是否安装了进程内打分器（它给出精确分数，可以和个人记忆一起裁决）
    pub(crate) fn has_scorer(&self) -> bool {
        self.lock().scorer.is_some()
    }

    /// 当前生效的是不是宿主选词器（没有装打分器、装了选词器）
    pub(crate) fn chooser_is_active(&self) -> bool {
        let state = self.lock();
        state.scorer.is_none() && state.chooser.is_some()
    }

    /// 最新一次击键是否还在等打分器 / 宿主选词器的结果。
    ///
    /// 等的是宿主选词器时，只有两种情况还算在等：为这个键发出的请求还在 [`HostChooser::timeout`] 之内，
    /// 或者这个键有新请求排着队、等后台线程发出。其余情况再等也等不到结果，返回 `false`，例如：
    /// - 请求超时还没有答复，同一输入也没有重新投递请求：迟到的答复只会被丢弃（[`ChooserDelivery::TimedOut`]）；
    /// - 请求已经超时，排着队的只是别的键的任务（用户敲了一个字母又删掉、后台线程还没来得及处理，
    ///   或者中间那次击键不需要大模型），或者那个任务已经处理过：它不会替这个键发出请求。在超时之前处理的什么也不做，
    ///   迟到的答复仍是 [`ChooserDelivery::TimedOut`]；超时之后才处理的会顺手把超时的请求作废
    ///   （宿主收到 [`ChooserEvent::Cancel`]，之后的答复是 [`ChooserDelivery::Stale`]）。
    ///
    /// 查询本身不改变状态：这些情况下等待标记（`wanted_key`）还留着，到下一次重排（同一输入会重新发出请求，
    /// 又变回 `true`），或者请求还登记着时那次迟到的答复，才清除
    pub(crate) fn result_pending(&self) -> bool {
        let state = self.lock();
        let Some(wanted) = state.wanted_key.as_deref() else {
            return false;
        };
        if state.scorer.is_some() {
            return true;
        }
        let asked = state
            .pending_choice
            .as_ref()
            .is_some_and(|p| p.cache_key == wanted && Instant::now() < p.deadline);
        let queued = state.queued_choice.as_ref().is_some_and(|(_, key)| key == wanted);
        asked || queued
    }

    /// 用户选词 / 上屏时清除某串拼音的全部缓存结果，并让此前投递、尚未结束的打分任务作废
    /// （它们算完也不写缓存，否则刚清掉的结果会在清理之后被写回去）。
    pub(crate) fn invalidate_for_pinyin(&self, pinyin_input: &str) {
        let suffix = format!("\t{pinyin_input}");
        // 先加代次、再清缓存，两步都在 `state` 锁内：打分任务写缓存前也要拿这把锁，
        // 所以它要么在清理之前写入（随即被清掉），要么在之后看到代次已变而放弃
        let mut state = self.lock();
        state.invalidation_epoch += 1;
        if let Ok(mut guard) = self.llm_cache.lock() {
            guard.retain(|k, _| !k.ends_with(&suffix));
        }
    }

    /// 击键线程：查缓存；未命中时登记「最新击键在等这个键」并按需投递后台请求。
    ///
    /// 每次击键恰好调用一次。`request` 为 `None` 表示本次击键不需要大模型结果——此时同样要调用，
    /// 这样上一次击键留下的在途工作才会被取消。返回缓存命中的 (候选文本, 来源简称)。
    pub(crate) fn lookup_or_request(
        &self,
        request: Option<InProcessRequest>,
        dispatch: &mut dyn FnMut(InProcessDispatch),
    ) -> Option<CachedLlmPick> {
        let mut state = self.lock();
        let cached = request.as_ref().and_then(|r| self.cache_get(&r.cache_key));
        let request = if cached.is_some() { None } else { request };
        state.wanted_key = request.as_ref().map(|r| r.cache_key.clone());

        if let Some(scorer) = state.scorer.clone() {
            // 任何组词击键或显式取消都立刻终止在途的空闲态下一词任务，确保击键选词始终拥有 100% 优先级
            state.wanted_next_words_key = None;
            if state.scoring_next_words.take().is_some() {
                scorer.cancel();
            }
            let epoch = state.invalidation_epoch;
            let unchanged = match (&state.scoring, &state.wanted_key) {
                // 在途任务若是在最近一次缓存清理之前投递的，它的结果已经作废：按「键变了」处理，取消后重新投递
                (Some((_, running, job_epoch)), Some(wanted)) => running == wanted && *job_epoch == epoch,
                (None, None) => true,
                _ => false,
            };
            if !unchanged && state.scoring.take().is_some() {
                // 更新的击键让在途的打分失去意义：让它在推理中途退出，后台线程才能尽快处理最新请求
                scorer.cancel();
            }
            // 按下按键时的暂停到这次击键为止。先取消再继续，作废的打分就不会又算一截
            scorer.hold(false);
            if !unchanged {
                if let Some(r) = request {
                    let job_id = Self::next_id(&mut state);
                    state.scoring = Some((job_id, r.cache_key.clone(), epoch));
                    dispatch(InProcessDispatch::Score(InProcessJob {
                        job_id,
                        cache_key: r.cache_key,
                        pinyin_input: r.pinyin_input,
                        surrounding_context: r.surrounding_context,
                        pool: r.pool,
                        signals: r.signals,
                        invalidation_epoch: epoch,
                    }));
                }
            }
        } else if state.chooser.is_some() {
            let still_waiting = match (&state.pending_choice, &state.wanted_key) {
                (Some(p), Some(wanted)) => &p.cache_key == wanted && Instant::now() < p.deadline,
                (None, None) => true,
                _ => false,
            };
            if !still_waiting {
                // 发新请求、作废旧请求都要调用宿主回调，放到后台线程去做，击键线程不等宿主
                let job = request.map(|r| {
                    let job_id = Self::next_id(&mut state);
                    InProcessJob {
                        job_id,
                        cache_key: r.cache_key,
                        pinyin_input: r.pinyin_input,
                        surrounding_context: r.surrounding_context,
                        pool: r.pool,
                        signals: r.signals,
                        invalidation_epoch: state.invalidation_epoch,
                    }
                });
                state.queued_choice = job.as_ref().map(|j| (j.job_id, j.cache_key.clone()));
                dispatch(InProcessDispatch::Choose(job));
            }
        }
        cached
    }

    /// 击键线程：暂停 / 继续在途的打分（没有打分器时什么也不做）。下一次 [`Self::lookup_or_request`] 自动继续
    pub(crate) fn hold(&self, held: bool) {
        if let Some(scorer) = &self.lock().scorer {
            scorer.hold(held);
        }
    }

    /// 后台线程：执行一次打分任务。打分器 panic 时只清理这一个任务，后台线程继续工作
    pub(crate) fn run_score_job(&self, job: InProcessJob) {
        let (job_id, cache_key) = (job.job_id, job.cache_key.clone());
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.score_job(job)));
        if outcome.is_err() {
            // 打分器（或刷新回调）panic：这个任务不会再有结果。只动它自己的登记项——
            // 更新的击键登记的任务与等待标记不受影响，同一输入下次重排时会重新投递
            let mut state = self.lock();
            if state.scoring.as_ref().map(|(id, _, _)| *id) == Some(job_id) {
                state.scoring = None;
                Self::take_wanted(&mut state, &cache_key);
            }
        }
    }

    fn score_job(&self, job: InProcessJob) {
        let (scorer, scorer_gen) = {
            let mut state = self.lock();
            if state.scoring.as_ref().map(|(id, _, _)| *id) != Some(job.job_id) {
                return; // 已被更新的击键取代
            }
            if job.invalidation_epoch != state.invalidation_epoch {
                // 排队期间用户上屏清过缓存，之后也没有新的击键再要这个结果：不必算了
                state.scoring = None;
                Self::take_wanted(&mut state, &job.cache_key);
                return;
            }
            if self.cache_get(&job.cache_key).is_some() {
                // 排队期间已经有了结果
                state.scoring = None;
                let notify = Self::take_wanted(&mut state, &job.cache_key);
                drop(state);
                if notify {
                    self.notify();
                }
                return;
            }
            match state.scorer.clone() {
                Some(scorer) => (scorer, state.scorer_generation),
                None => {
                    state.scoring = None;
                    return;
                }
            }
        };

        // 不持锁推理：这期间击键线程可以随时调用 scorer.cancel()
        // 通用方式疑问句完句闭合（零词表硬编码）：当前分句含「咋/怎么/如何/怎样」且尚未带句末标点或语气词时，
        // 统一为候选池各项补「？」比较完整问句概率，自然区分完整谓词（「这是咋取件？」「他怎么发火？」「你怎么颓废？」）
        // 与缺宾语的未完前缀（「这是咋去见？」），同时始终保留真实的上下文判定与换首选门槛。
        let eff_ctx = crate::lm_text::effective_lm_context(&job.surrounding_context);
        let clause_ctx = eff_ctx
            .rsplit(|c: char| "，。！？；,.!?;:：\n\r".contains(c))
            .next()
            .unwrap_or("")
            .trim();
        let question = !job.signals.first().is_some_and(|s| s.is_correction)
            && job.pool.first().is_some_and(|top| {
                let has_how = ime_core::decoder::contains_manner_question(clause_ctx)
                    || ime_core::decoder::contains_manner_question(top);
                let already_closed = top.chars().next_back().is_some_and(|c| {
                    matches!(
                        c,
                        '吗' | '呢' | '吧' | '啊' | '呀' | '啦' | '么' | '？' | '?' | '。' | '！' | '!'
                    )
                });
                let embedded = clause_ctx.contains("不知") || top.contains("不知");
                has_how && !already_closed && !embedded
            });
        // 问句已经补了「？」。没有三元分的场合（中英混输、简拼）也不要句末分
        let wants_sentence_end =
            !question && job.signals.iter().any(|s| s.trigram_score.is_some_and(f32::is_finite));
        let result = if question {
            let closed: Vec<_> = job.pool.iter().map(|s| format!("{s}？")).collect();
            scorer.score_for_choice(&job.surrounding_context, &closed, false)
        } else {
            scorer.score_for_choice(&job.surrounding_context, &job.pool, wants_sentence_end)
        };

        let mut state = self.lock();
        if state.scorer_generation != scorer_gen {
            return; // 打分期间打分器已被更换或卸载，旧结果一律作废
        }
        let still_current = state.scoring.as_ref().map(|(id, _, _)| *id) == Some(job.job_id);
        // 打分期间用户上屏清过缓存：这个结果正是那次清理要去掉的，不能再写回去
        let voided = job.invalidation_epoch != state.invalidation_epoch;
        let mut notify = false;
        match result {
            Ok(scores)
                if !voided
                    && scores.log_likelihood.len() == job.pool.len()
                    && scores_are_usable(&scores.log_likelihood) =>
            {
                let has_context = !eff_ctx.trim().is_empty();
                let totals = total_scores(&scores, &job.signals, has_context);
                let (pick, backups) = choose_by_total(&totals);
                let backups = pick_runner_ups(&job.pool, &totals, pick, &backups);
                // 即使这次任务已经被更新的击键取代（取消来得太晚），结果对它自己的缓存键仍然正确：
                // 照常入缓存，只是不触发刷新
                notify = self.store(
                    &mut state,
                    &job.cache_key,
                    job.pool[pick].clone(),
                    backups,
                    scorer.short_tag(),
                );
            }
            _ => {
                // 被取消、打分失败、分数不可用（含 NaN 或全是 -inf），或结果已被上屏作废：
                // 不写缓存，候选保持规则重排的结果。若它仍是最新的任务，说明不会再有结果到来，清除等待标记
                if still_current {
                    Self::take_wanted(&mut state, &job.cache_key);
                }
            }
        }
        if still_current {
            state.scoring = None;
        }
        drop(state);
        if notify {
            self.notify();
        }
    }

    /// 空闲态请求对下一词候选池前 [`SCORING_POOL_MAX`] 项进行异步模型重排：
    /// - 命中缓存时立即返回重排后的完整列表；
    /// - 未命中且当前没有组词打分任务时投递后台任务并返回 `None`（调用方立即渲染 0.2 ms Bigram 首帧，完成后触发刷新回调）；
    /// - 无进程内打分器、上文不以中文结尾或正在组词时不做任何操作并返回 `None`。
    pub(crate) fn lookup_or_request_next_words(
        &self,
        surrounding_context: &str,
        candidates: &[String],
        protected_prefix: usize,
        dispatch: &mut dyn FnMut(InProcessDispatch),
    ) -> Option<Vec<String>> {
        if candidates.len() < 2 {
            return None;
        }
        let eff_ctx = crate::lm_text::effective_lm_context(surrounding_context);
        if !eff_ctx.chars().next_back().is_some_and(is_cjk_char) {
            return None;
        }
        let head_len = candidates.len().min(NEXT_WORD_SCORING_MAX);
        let protected = protected_prefix.min(head_len);
        if head_len <= protected + 1 {
            return None;
        }
        let head = &candidates[..head_len];
        let mut state = self.lock();
        let Some(scorer) = state.scorer.clone() else {
            return None;
        };
        // 正在进行组词选词或等待组词结果时绝不抢占后台打分线程
        if state.scoring.is_some() || state.wanted_key.is_some() {
            return None;
        }
        let pool_hash = pool_fingerprint(head);
        let cache_key = format!("nw:{}:{protected}:{pool_hash:016x}:{eff_ctx}", scorer.model_id());
        if let Some(cached_head) = self.next_word_cache_get(&cache_key) {
            state.wanted_next_words_key = None;
            let mut out = cached_head;
            out.extend_from_slice(&candidates[head_len..]);
            return Some(out);
        }
        state.wanted_next_words_key = Some(cache_key.clone());
        if state
            .scoring_next_words
            .as_ref()
            .is_some_and(|(_, running)| running == &cache_key)
        {
            return None;
        }
        if state.scoring_next_words.take().is_some() {
            scorer.cancel();
        }
        let job_id = Self::next_id(&mut state);
        state.scoring_next_words = Some((job_id, cache_key.clone()));
        dispatch(InProcessDispatch::ScoreNextWords(NextWordJob {
            job_id,
            cache_key,
            surrounding_context: eff_ctx.to_string(),
            head: head.to_vec(),
            protected_prefix: protected,
        }));
        None
    }

    /// 后台线程：执行一次空闲态下一词异步重排任务（panic 隔离，不中断后台线程）
    pub(crate) fn run_next_words_job(&self, job: NextWordJob) {
        let (job_id, cache_key) = (job.job_id, job.cache_key.clone());
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.next_words_job(job)));
        if outcome.is_err() {
            let mut state = self.lock();
            if state.scoring_next_words.as_ref().map(|(id, _)| *id) == Some(job_id) {
                state.scoring_next_words = None;
                Self::take_wanted_next_words(&mut state, &cache_key);
            }
        }
    }

    fn next_words_job(&self, job: NextWordJob) {
        let (scorer, scorer_gen) = {
            let mut state = self.lock();
            if state.scoring_next_words.as_ref().map(|(id, _)| *id) != Some(job.job_id) {
                return;
            }
            if state.scoring.is_some() || state.wanted_key.is_some() {
                state.scoring_next_words = None;
                Self::take_wanted_next_words(&mut state, &job.cache_key);
                return;
            }
            if self.next_word_cache_get(&job.cache_key).is_some() {
                state.scoring_next_words = None;
                let notify = Self::take_wanted_next_words(&mut state, &job.cache_key);
                drop(state);
                if notify {
                    self.notify();
                }
                return;
            }
            match state.scorer.clone() {
                Some(scorer) => (scorer, state.scorer_generation),
                None => {
                    state.scoring_next_words = None;
                    Self::take_wanted_next_words(&mut state, &job.cache_key);
                    return;
                }
            }
        };

        let result = scorer.score(&job.surrounding_context, &job.head);

        let mut state = self.lock();
        if state.scorer_generation != scorer_gen {
            return; // 打分期间打分器已被更换或卸载，旧结果不得写回缓存或清掉新任务的等待状态
        }
        let still_current = state.scoring_next_words.as_ref().map(|(id, _)| *id) == Some(job.job_id);
        let composing_active = state.scoring.is_some() || state.wanted_key.is_some();
        let mut notify = false;
        match result {
            Ok(scores) if still_current && scores.len() == job.head.len() && scores_are_usable(&scores) => {
                let reranked = rerank_next_words_by_scores(&job.head, &scores, job.protected_prefix);
                self.store_next_words(&job.cache_key, reranked);
                if !composing_active {
                    notify = Self::take_wanted_next_words(&mut state, &job.cache_key);
                }
            }
            _ => {
                if still_current {
                    Self::take_wanted_next_words(&mut state, &job.cache_key);
                }
            }
        }
        if still_current {
            state.scoring_next_words = None;
        }
        drop(state);
        if notify {
            self.notify();
        }
    }

    /// 后台线程：作废不再需要的宿主请求，并在需要时发出新的请求。
    /// 宿主回调 panic 时只作废刚登记的这一个请求，后台线程继续工作
    pub(crate) fn run_choose_job(&self, job: Option<InProcessJob>) {
        let registered = job.as_ref().map(|j| (j.job_id, j.cache_key.clone()));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.choose_job(job)));
        if outcome.is_err() {
            // 回调（或刷新回调）panic：宿主多半没有收到这次请求，不能让它一直占着等待位直到超时。
            // 只清理本任务登记的那一项；同一输入下次重排时重新发出
            if let Some((job_id, cache_key)) = registered {
                let mut state = self.lock();
                if state.pending_choice.as_ref().map(|p| p.id) == Some(job_id) {
                    state.pending_choice = None;
                    Self::take_wanted(&mut state, &cache_key);
                }
            }
        }
    }

    fn choose_job(&self, job: Option<InProcessJob>) {
        let mut events: Vec<ChooserEvent> = Vec::new();
        let mut notify = false;
        let callback = {
            let mut state = self.lock();
            // 这个任务不再排着队：下面要么发出它，要么丢弃它
            if let Some(job) = &job {
                if state.queued_choice.as_ref().is_some_and(|(id, _)| *id == job.job_id) {
                    state.queued_choice = None;
                }
            }
            let Some(chooser) = state.chooser.clone() else {
                return;
            };
            let now = Instant::now();
            if let Some(p) = &state.pending_choice {
                if state.wanted_key.as_deref() == Some(p.cache_key.as_str()) && now < p.deadline {
                    return; // 同一输入仍在等宿主答复：不重复发出
                }
                events.push(ChooserEvent::Cancel { id: p.id });
                state.pending_choice = None;
            }
            // 打分器优先：请求排队期间若安装了打分器，就不再发给宿主
            let job = if state.scorer.is_some() { None } else { job };
            if let Some(job) = job {
                if state.wanted_key.as_deref() == Some(job.cache_key.as_str()) {
                    if self.cache_get(&job.cache_key).is_some() {
                        notify = Self::take_wanted(&mut state, &job.cache_key);
                    } else {
                        state.pending_choice = Some(PendingChoice {
                            id: job.job_id,
                            cache_key: job.cache_key.clone(),
                            pool: job.pool.clone(),
                            short_tag: chooser.short_tag.clone(),
                            deadline: now + chooser.timeout,
                        });
                        events.push(ChooserEvent::Request(ChooserRequest {
                            id: job.job_id,
                            cache_key: job.cache_key,
                            context: job.surrounding_context,
                            pinyin: job.pinyin_input,
                            candidates: job.pool,
                        }));
                    }
                }
            }
            chooser.callback
        };
        for event in events {
            callback(event);
        }
        if notify {
            self.notify();
        }
    }

    /// 宿主送回编号为 `id` 的请求的答复（任意线程）
    pub(crate) fn deliver(&self, id: u64, choice: Option<&str>) -> ChooserDelivery {
        let mut state = self.lock();
        if state.pending_choice.as_ref().map(|p| p.id) != Some(id) {
            return ChooserDelivery::Stale;
        }
        let Some(pending) = state.pending_choice.take() else {
            return ChooserDelivery::Stale;
        };
        let rejected = if Instant::now() >= pending.deadline {
            Some(ChooserDelivery::TimedOut)
        } else {
            match choice.map(str::trim).filter(|c| !c.is_empty()) {
                None => Some(ChooserDelivery::NoAnswer),
                Some(choice) if match_choice_in_pool(choice, &pending.pool).is_none() => {
                    Some(ChooserDelivery::Implausible)
                }
                Some(_) => None,
            }
        };
        if let Some(outcome) = rejected {
            // 请求到此结束且没有结果：不写缓存，清除等待标记
            Self::take_wanted(&mut state, &pending.cache_key);
            return outcome;
        }
        let text = choice
            .and_then(|c| match_choice_in_pool(c, &pending.pool))
            .unwrap_or_default()
            .to_string();
        let notify = self.store(&mut state, &pending.cache_key, text, Vec::new(), pending.short_tag);
        drop(state);
        if notify {
            self.notify();
        }
        ChooserDelivery::Accepted
    }

    /// 安装或卸载打分器。在途的打分被取消；安装打分器时，等待中的宿主请求同时作废。
    pub(crate) fn set_scorer(&self, scorer: Option<Arc<dyn CandidateScorer>>) {
        let mut state = self.lock();
        if let Some(old) = state.scorer.take() {
            if state.scoring.is_some() || state.scoring_next_words.is_some() {
                old.cancel();
            }
        }
        state.scorer_generation += 1;
        state.scoring = None;
        state.wanted_key = None;
        state.scoring_next_words = None;
        state.wanted_next_words_key = None;
        if let Ok(mut guard) = self.next_word_cache.lock() {
            guard.clear();
        }
        let cancelled = if scorer.is_some() { Self::void_pending_choice(&mut state) } else { None };
        state.scorer = scorer;
        drop(state);
        if let Some((callback, id)) = cancelled {
            callback(ChooserEvent::Cancel { id });
        }
    }

    /// 安装或卸载宿主选词器。等待中的请求作废（通知旧的选词器）。
    pub(crate) fn set_chooser(&self, chooser: Option<HostChooser>) {
        let mut state = self.lock();
        let cancelled = Self::void_pending_choice(&mut state);
        if state.scorer.is_none() {
            state.wanted_key = None;
        }
        state.chooser = chooser;
        drop(state);
        if let Some((callback, id)) = cancelled {
            callback(ChooserEvent::Cancel { id });
        }
    }

    fn void_pending_choice(state: &mut InProcessState) -> Option<(ChooserCallback, u64)> {
        let pending = state.pending_choice.take()?;
        state.chooser.as_ref().map(|c| (Arc::clone(&c.callback), pending.id))
    }
}

/// 宿主送回选词结果用的句柄。可克隆、可跨线程，不需要持有调度器本身（宿主的异步任务里直接使用）。
#[derive(Clone)]
pub struct ChooserHandle {
    pub(crate) shared: Arc<InProcessShared>,
}

impl ChooserHandle {
    /// 送回编号为 `id` 的请求的答复：`choice` 为选中的候选文本，`None`（或空串）表示宿主没有结果。
    ///
    /// 只有「当前等待中的请求、未超时、文本属于该请求的候选池」的答复才会被采纳（写入结果缓存，
    /// 并在最新一次击键仍在等它时触发刷新回调——回调在调用本方法的线程上执行）。其余情况见 [`ChooserDelivery`]。
    pub fn deliver(&self, id: u64, choice: Option<&str>) -> ChooserDelivery {
        self.shared.deliver(id, choice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_core::decoder::SegmentSpan;

    /// 只给模型分和各候选的信号，返回首选的下标
    fn likelihoods(log_likelihood: &[f64]) -> CandidateScores {
        CandidateScores { log_likelihood: log_likelihood.to_vec(), ..CandidateScores::default() }
    }

    fn pick(model: &[f64], signals: &[CandidateSignals], has_context: bool) -> usize {
        choose_by_total(&total_scores(&likelihoods(model), signals, has_context)).0
    }

    fn with_memory(memory: &[f32]) -> Vec<CandidateSignals> {
        memory.iter().map(|&memory_prior| CandidateSignals { memory_prior, ..Default::default() }).collect()
    }

    #[test]
    fn personal_memory_is_one_term_of_the_total() {
        let scores = [-5.0, -4.0, -9.0];
        assert_eq!(pick(&scores, &with_memory(&[0.0, 0.0, 0.0]), true), 1);
        // 模型只领先 1 nat：首选有很强的个人记忆（8 × 0.25 = 2 nat）时保持首选
        assert_eq!(pick(&scores, &with_memory(&[8.0, 0.0, 0.0]), true), 0);
        // 记忆较弱（2 × 0.25 = 0.5 nat）时模型说了算
        assert_eq!(pick(&scores, &with_memory(&[2.0, 0.0, 0.0]), true), 1);
        // 模型领先很多：再强的记忆（上限 12 → 3 nat）也挡不住
        assert_eq!(pick(&[-12.0, -4.0], &with_memory(&[12.0, 0.0]), true), 1);
        // 记忆也可以帮非首选的候选；两边一样强时相互抵消
        assert_eq!(pick(&[-4.0, -5.0], &with_memory(&[0.0, 8.0]), true), 1);
        assert_eq!(pick(&scores, &with_memory(&[6.0, 6.0, 6.0]), true), 1);
        // 负数、NaN、无穷大的记忆强度当作没有
        assert_eq!(pick(&scores, &with_memory(&[-3.0, f32::NAN, f32::INFINITY]), true), 1);
        // 没有给信号：只看模型分
        assert_eq!(pick(&scores, &[], true), 1);
    }

    fn cand(text: &str, consumed_len: usize, l1_cost: f32) -> Candidate {
        Candidate {
            text: text.to_string(),
            preedit: String::new(),
            consumed_len,
            l1_cost,
            final_score: 100.0 - l1_cost,
            ai_boosted: false,
            tag: String::new(),
            pronunciation_hint: None,
            segments: vec![text.to_string()],
            segment_spans: Vec::new(),
            syllable_spans: Vec::new(),
            l1_colloc_bonus: 0.0,
            l1_inferred_colloc_bonus: 0.0,
            l1_grammar_evidence: 0.0,
            l1_reading_penalty: 0.0,
            l1_change_cost: 0.0,
            trigram_score: None,
        }
    }

    #[test]
    fn pool_keeps_full_input_candidates_in_order_up_to_the_limit() {
        let mut list = vec![cand("实验", 6, 1.0), cand("是", 3, 0.5), cand("试验", 6, 2.0)];
        for i in 0..10 {
            list.push(cand(&format!("同音{i}"), 6, 30.0 + i as f32));
        }
        let pool = select_scoring_pool(&list, 0.0);
        assert_eq!(pool.len(), SCORING_POOL_MAX);
        assert_eq!(pool[0].text, "实验");
        assert_eq!(pool[1].text, "试验");
        // 代价差距再大也保留（由精确似然来判断），但只覆盖部分输入的前缀候选不进池
        assert_eq!(pool[2].text, "同音0");
        assert!(pool.iter().all(|c| c.consumed_len == 6));
    }

    /// 带三元分的候选
    fn scored(text: &str, l1_cost: f32, trigram_score: f32, tag: &str) -> Candidate {
        Candidate { trigram_score: Some(trigram_score), tag: tag.to_string(), ..cand(text, 6, l1_cost) }
    }

    #[test]
    fn pool_skips_candidates_neither_the_rules_nor_the_trigram_believe_in() {
        let list = [
            scored("首选", 10.0, -14.0, "[整句]"),
            // 三元分差得远，但代价和首选差不多：留着
            scored("代价近", 10.9, -14.0, "[整句]"),
            // 代价高，但三元分不差：留着
            scored("三元近", 15.0, -13.9, "[整句]"),
            // 两边都不看好：不让模型算
            scored("没希望", 11.0, -14.0, "[整句]"),
            // 个人记忆词、三元模型给不出分的词，不凭三元分跳过
            scored("记忆词", 15.0, -14.0, "[记忆·2次]"),
            cand("补充词", 6, 15.0),
            scored("三元首选", 14.0, -10.0, TRIGRAM_SUPPLEMENT_TAG),
        ];
        assert_eq!(pool_texts(&list), ["首选", "代价近", "三元近", "记忆词", "补充词", "三元首选"]);
    }

    #[test]
    fn pool_leaves_room_for_sentences_the_trigram_prefers() {
        // 规则给出 10 条，前 8 条直接进池；后面的按三元分和补充的整句一起排队，离第一名不远的才进
        let too_far = -10.0 - CROWDED_POOL_TRIGRAM_GAP;
        let mut list: Vec<Candidate> = (0..10).map(|i| scored(&format!("规则{i}"), 10.0, -11.0, "[整句]")).collect();
        list[8].trigram_score = Some(-10.6);
        list[9].trigram_score = Some(too_far);
        list.push(scored("补充一", 13.0, -10.0, TRIGRAM_SUPPLEMENT_TAG));
        list.push(scored("补充二", 14.0, too_far + 0.1, TRIGRAM_SUPPLEMENT_TAG));
        let mut expect: Vec<String> = (0..8).map(|i| format!("规则{i}")).collect();
        expect.extend(["补充一", "规则8", "补充二"].map(String::from));
        assert_eq!(pool_texts(&list), expect);
        // 总数封顶
        list.extend((3..9).map(|i| scored(&format!("补充{i}"), 14.0, -10.5, TRIGRAM_SUPPLEMENT_TAG)));
        assert_eq!(pool_texts(&list).len(), SCORING_POOL_MAX);
    }

    #[test]
    fn a_short_pool_also_takes_sentences_further_behind() {
        let behind = |text: &str, gap: f32| scored(text, 14.0, -10.0 - gap, TRIGRAM_SUPPLEMENT_TAG);
        let mut list = vec![scored("首选", 10.0, -10.0, "[词库]"), behind("落后1.6", 1.6)];
        assert_eq!(pool_texts(&list), ["首选", "落后1.6"]);
        // 凑够 4 个就不再放宽；离得近的不受影响，离第一名 2 以上的始终不要
        list.extend([behind("落后1.7", 1.7), behind("落后1.8", 1.8), behind("落后1.9", 1.9), behind("落后2.1", 2.1)]);
        assert_eq!(pool_texts(&list), ["首选", "落后1.6", "落后1.7", "落后1.8"]);
        list.extend([behind("落后0.3", 0.3), behind("落后0.4", 0.4), behind("落后0.5", 0.5), behind("落后0.6", 0.6)]);
        assert_eq!(pool_texts(&list), ["首选", "落后0.3", "落后0.4", "落后0.5", "落后0.6"]);
    }

    #[test]
    fn pool_deduplicates_ignoring_display_spaces() {
        let list = vec![cand("AI 选词", 8, 1.0), cand("AI选词", 8, 1.5), cand("爱选词", 8, 2.0)];
        let texts: Vec<String> = select_scoring_pool(&list, 0.0).into_iter().map(|c| c.text).collect();
        assert_eq!(texts, ["AI 选词", "爱选词"]);
        assert!(select_scoring_pool(&[], 0.0).is_empty());
    }

    /// 带编码的候选：`preedit` 是解码器给出的编码展示串（音节之间 `'`，词之间空格）
    fn coded(text: &str, preedit: &str, consumed_len: usize) -> Candidate {
        let mut c = cand(text, consumed_len, 1.0);
        c.preedit = preedit.to_string();
        c
    }

    fn pool_texts(list: &[Candidate]) -> Vec<String> {
        select_scoring_pool(list, 0.0).into_iter().map(|c| c.text).collect()
    }

    #[test]
    fn pool_drops_expansions_and_completions_when_the_top_is_typed_english() {
        // `cpu`：首选 CPU 的编码就是敲的三个字母，简拼展开不进池（池里只剩一个，调度器不会请求大模型）
        let cpu = [coded("CPU", "cpu", 3), coded("菜谱", "cai'pu", 3), coded("纯朴", "chun'pu", 3)];
        assert_eq!(pool_texts(&cpu), ["CPU"]);
        let sql = [coded("SQL", "sql", 3), coded("失去了", "shi'qu'le", 3), coded("说起来", "shuo'qi'lai", 3)];
        assert_eq!(pool_texts(&sql), ["SQL"]);
        // `intel`：英文补全不进池
        let intel = [coded("Intel", "intel", 5), coded("intellectual", "intellectual", 5), coded("intelligent", "intelligent", 5)];
        assert_eq!(pool_texts(&intel), ["Intel"]);
        // 英文首选之后，编码与输入等长的中文候选仍然保留（真正的歧义），更长的剔除
        let api = [coded("API", "api", 3), coded("阿批", "a'pi", 3), coded("挨批评", "ai'pi'ping", 3)];
        assert_eq!(pool_texts(&api), ["API", "阿批"]);
        let bug = [coded("bug", "bug", 3), coded("不过", "bu'guo", 3), coded("不够", "bu'gou", 3)];
        assert_eq!(pool_texts(&bug), ["bug"]);
    }

    /// 带分段的候选：每段是（文字，编码，敲了几个字母）
    fn segmented(preedit: &str, tag: &str, segments: &[(&str, &str, usize)]) -> Candidate {
        let mut spans: Vec<SegmentSpan> = Vec::new();
        for &(text, code_key, letters) in segments {
            let start = spans.last().map_or(0, |s| s.end);
            spans.push(SegmentSpan { start, end: start + letters, text: text.into(), code_key: code_key.into() });
        }
        let text: String = segments.iter().map(|s| s.0).collect();
        Candidate {
            tag: tag.to_string(),
            segments: segments.iter().map(|s| s.0.to_string()).collect(),
            segment_spans: spans,
            ..coded(&text, preedit, segments.iter().map(|s| s.2).sum())
        }
    }

    #[test]
    fn pool_drops_chinese_with_half_typed_syllables_when_the_english_is_spelled_out() {
        // `cached`：「的」只敲了声母，编码展示串和输入一样长，要看音节全不全；`here` 的「喝热」每个字母都敲了，留下。
        // 普通英文词没有词频，代价一律是 15.65，不算整词，所以拼出来的中文也能参与
        let word = |text: &str| Candidate { l1_cost: 15.65, ..segmented(text, "[英文]", &[(text, text, text.len())]) };
        let cache_de = segmented("cache d", "[整句]", &[("cache", "cache", 5), ("的", "d", 1)]);
        assert_eq!(pool_texts(&[word("cached"), cache_de]), ["cached"]);
        let he_re = segmented("he re", "[整句]", &[("喝", "he", 2), ("热", "re", 2)]);
        assert_eq!(pool_texts(&[word("here"), he_re]), ["here", "喝热"]);
        // 自造词的编码可能没有分隔符，每个字也都敲全了
        let tan_ning = segmented("tanning", "[记忆·1次]", &[("谭宁", "tanning", 7)]);
        assert_eq!(pool_texts(&[word("tanning"), tan_ning]), ["tanning", "谭宁"]);
        // 带英文的整句也一样，猜的字母在编码里写全了（`dou'you`）也算
        let sentence = segmented(
            "zhe'ge cached you'wen'ti",
            "[中英混输]",
            &[("这个", "zhe'ge", 5), ("cached", "cached", 6), ("有问题", "you'wen'ti", 8)],
        );
        let guessed = segmented(
            "zhe'ge cache dou'you'wen'ti",
            "[整句]",
            &[("这个", "zhe'ge", 5), ("cache", "cache", 5), ("都有问题", "dou'you'wen'ti", 9)],
        );
        let same_letters = segmented(
            "zhe'ge cached you wen'ti",
            "[整句]",
            &[("这个", "zhe'ge", 5), ("cached", "cached", 6), ("由", "you", 3), ("问题", "wen'ti", 5)],
        );
        assert_eq!(pool_texts(&[sentence, guessed, same_letters]), ["这个cached有问题", "这个cached由问题"]);
        // 首选自己也有只敲了声母的字（句子还没敲完）：池里都是同一类，不剔除
        let you = segmented("cache y", "[中英混输]", &[("cache", "cache", 5), ("有", "y", 1)]);
        let yao = segmented("cache y", "[整句]", &[("cache", "cache", 5), ("要", "y", 1)]);
        assert_eq!(pool_texts(&[you, yao]), ["cache有", "cache要"]);
        // 中文首选不受影响
        let like = segmented("li'ke d", "[整句]", &[("立刻", "li'ke", 4), ("的", "d", 1)]);
        let liked = segmented("li'ke d", "[整句]", &[("理科", "li'ke", 4), ("的", "d", 1)]);
        assert_eq!(pool_texts(&[like, liked]), ["立刻的", "理科的"]);
    }

    #[test]
    fn pool_keeps_likelier_chinese_when_the_english_top_owes_its_place_to_memory() {
        let pool = |list: &[(&str, &str, f32)], memory: f32| {
            let coded = |&(text, code, cost): &(&str, &str, f32)| Candidate { l1_cost: cost, ..coded(text, code, 4) };
            let list: Vec<Candidate> = list.iter().map(coded).collect();
            select_scoring_pool(&list, memory).into_iter().map(|c| c.text).collect::<Vec<_>>()
        };
        // `went` 本来先出「问题」；选过一次 went，代价从 13.95 减到 7.95，排到首位。「稳妥」本来就排在 went 后面
        let went = [("went", "went", 7.95), ("问题", "wen'ti", 10.25), ("稳妥", "wen'tuo", 14.44)];
        assert_eq!(pool(&went, 6.5), ["went", "问题"]);
        assert_eq!(pool(&went, 0.0), ["went"]);
        // java 本来就排第一（11.29），用得再多也不拿它和补全、简拼比
        let java = [("java", "java", 5.29), ("JavaScript", "javascript", 11.79), ("加完", "jia'wan", 12.5)];
        assert_eq!(pool(&java, 12.0), ["java"]);
    }

    #[test]
    fn pool_keeps_candidates_whose_code_is_as_long_as_the_input() {
        // 全拼同音词：编码都与输入等长，候选池与原来完全相同
        let shiyan = [coded("实验", "shi'yan", 6), coded("誓言", "shi'yan", 6), coded("食盐", "shi'yan", 6)];
        assert_eq!(pool_texts(&shiyan), ["实验", "誓言", "食盐"]);
        // `ai` 既是英文也是完整的拼音：真正的歧义，交给模型
        let ai = [coded("AI", "ai", 2), coded("爱", "ai", 2), coded("艾", "ai", 2)];
        assert_eq!(pool_texts(&ai), ["AI", "爱", "艾"]);
        // 中英混输整句：编码里的空格与 `'` 都不算字母
        let sentence = [coded("用 Rust 写", "yong rust xie", 11), coded("用 Rust 些", "yong rust xie", 11)];
        assert_eq!(pool_texts(&sentence), ["用 Rust 写", "用 Rust 些"]);
    }

    #[test]
    fn pool_allows_cross_reading_t9_multi_segment_while_blocking_same_reading_splits() {
        let mut top_t9 = coded("萧条期", "xiao'tiao'qi", 10);
        top_t9.l1_cost = 10.2;
        let mut xian_tq = coded("西安天气", "xi'an'tian'qi", 10);
        xian_tq.segments = vec!["西安".into(), "天气".into()];
        xian_tq.l1_cost = 11.4;
        let mut same_reading_split = coded("萧条起", "xiao'tiao'qi", 10);
        same_reading_split.segments = vec!["萧条".into(), "起".into()];
        same_reading_split.l1_cost = 11.8;
        assert_eq!(
            pool_texts(&[top_t9, xian_tq, same_reading_split]),
            ["萧条期", "西安天气"],
            "T9 异读音等长多段短语应入池，同读音多段拆词仍被高频整词屏蔽"
        );
    }

    #[test]
    fn pool_is_not_narrowed_when_the_top_itself_is_a_guess() {
        // `mac`：首选「马车」本身就是补全（ma + c…），池里都是同一类猜测，敲全了的 Mac 也照常参与
        let mac = [coded("马车", "ma'che", 3), coded("Mac", "mac", 3), coded("马刺", "ma'ci", 3)];
        assert_eq!(pool_texts(&mac), ["马车", "Mac", "马刺"]);
        // `pc`：全是简拼展开
        let pc = [coded("赔偿", "pei'chang", 2), coded("排除", "pai'chu", 2), coded("平常", "ping'chang", 2)];
        assert_eq!(pool_texts(&pc), ["赔偿", "排除", "平常"]);
        // `java`：首选 JavaScript 是补全，敲全了的 java 留在池里
        let java = [coded("JavaScript", "javascript", 4), coded("java", "java", 4)];
        assert_eq!(pool_texts(&java), ["JavaScript", "java"]);
        // 中文首选：即使编码与输入等长，也不剔除更长的候选（解码器对「还没敲完」的预测、英文补全）
        let qigu = [coded("其故", "qi'gu", 4), coded("齐国", "qi'guo", 4), coded("旗鼓", "qi'gu", 4)];
        assert_eq!(pool_texts(&qigu), ["其故", "齐国", "旗鼓"]);
        let leba = [coded("了吧", "le'ba", 4), coded("乐吧", "le'ba", 4), coded("Lebanon", "lebanon", 4)];
        assert_eq!(pool_texts(&leba), ["了吧", "乐吧", "Lebanon"]);
        // 中文整句末尾的简拼只显示敲出来的字母，字母数与输入相等，但它和展开后的候选是同一类
        let sentence = [coded("卫星城镇有", "wei'xing'cheng'zhen y", 17), coded("卫星城真有", "wei'xing'cheng zhen'you", 17)];
        assert_eq!(pool_texts(&sentence), ["卫星城镇有", "卫星城真有"]);
        // 没有编码信息的英文首选：不知道它是不是敲全了，不剔除
        let unknown = [cand("CPU", 3, 1.0), coded("菜谱", "cai'pu", 3)];
        assert_eq!(pool_texts(&unknown), ["CPU", "菜谱"]);
        // 输入里有用户自己敲的分隔符（consumed_len 比字母数多）：不剔除
        let apostrophe = [coded("it's", "its", 4), coded("items", "items", 4)];
        assert_eq!(pool_texts(&apostrophe), ["it's", "items"]);
    }

    #[test]
    fn pool_deduplicates_ascii_candidates_ignoring_case() {
        // 同一个英文词的两种大小写只留排在前面的
        let docker = [coded("Docker", "docker", 6), coded("docker", "docker", 6)];
        assert_eq!(pool_texts(&docker), ["Docker"]);
        let app = [coded("app", "app", 3), coded("App", "app", 3), coded("APP", "app", 3)];
        assert_eq!(pool_texts(&app), ["app"]);
        // 不是同一个词的不受影响；含汉字的候选仍按原文（忽略空格）去重
        let other = [coded("AI", "ai", 2), coded("ai", "ai", 2), coded("爱", "ai", 2), coded("哎", "ai", 2)];
        assert_eq!(pool_texts(&other), ["AI", "爱", "哎"]);
        let cjk = [coded("AI 选词", "ai xuan'ci", 8), coded("ai 选词", "ai xuan'ci", 8), coded("AI选词", "ai xuan'ci", 8)];
        assert_eq!(pool_texts(&cjk), ["AI 选词", "ai 选词"]);
    }

    #[test]
    fn pool_fingerprint_distinguishes_pools() {
        let pool = |texts: &[&str]| texts.iter().map(|t| t.to_string()).collect::<Vec<_>>();
        let a = pool_fingerprint(&pool(&["怎么回事", "怎么会是"]));
        assert_eq!(a, pool_fingerprint(&pool(&["怎么回事", "怎么会是"])), "同一个池的指纹不变");
        assert_ne!(a, pool_fingerprint(&pool(&["怎么会是", "怎么会时", "怎么会事"])));
        assert_ne!(a, pool_fingerprint(&pool(&["怎么会是", "怎么回事"])), "顺序不同（首选不同）也算不同的池");
        assert_ne!(a, pool_fingerprint(&pool(&["怎么回事怎么会是"])), "不能靠拼接撞在一起");
    }

    #[test]
    fn negative_infinity_marks_a_candidate_that_can_never_win() {
        let ninf = f64::NEG_INFINITY;
        // 非首选是 -inf：永远不选它，也不拿它做备选
        assert_eq!(choose_by_total(&[-3.0, ninf]), (0, vec![]));
        assert_eq!(choose_by_total(&[-30.0, ninf, -31.0]), (0, vec![2]));
        // 当前首选是 -inf、别的候选有分数：换成其中最高的
        assert_eq!(choose_by_total(&[ninf, -5.0, -3.0, ninf]), (2, vec![1]));
        // 全部是 -inf：保持首选
        assert_eq!(choose_by_total(&[ninf, ninf, ninf]), (0, vec![]));
        for has_context in [true, false] {
            // 别的信号再强也救不回 -inf 的候选，也不会让别人输给它
            assert_eq!(pick(&[ninf, -3.0], &with_memory(&[12.0, 0.0]), has_context), 1);
            assert_eq!(pick(&[-3.0, ninf], &with_memory(&[0.0, 12.0]), has_context), 0);
            // 无穷大的记忆强度当作没有（否则 -inf + inf = NaN）
            assert_eq!(pick(&[ninf, -3.0], &with_memory(&[f32::INFINITY, 0.0]), has_context), 1);
        }
    }

    #[test]
    fn unusable_score_vectors_are_recognised() {
        let ninf = f64::NEG_INFINITY;
        assert!(scores_are_usable(&[-3.0, -4.0]));
        assert!(scores_are_usable(&[ninf, -4.0]), "个别候选为 -inf 是合法的");
        assert!(scores_are_usable(&[-4.0, ninf, ninf]));
        assert!(!scores_are_usable(&[-3.0, f64::NAN]));
        assert!(!scores_are_usable(&[f64::NAN, f64::NAN]));
        assert!(!scores_are_usable(&[ninf, ninf]), "没有一个候选打得出分");
        assert!(!scores_are_usable(&[ninf, f64::NAN]));
        assert!(!scores_are_usable(&[]));
    }

    #[test]
    fn the_highest_total_wins_and_the_rest_follow_in_order() {
        // 直接取最高分，哪怕只高一点；并列时靠前的优先
        assert_eq!(choose_by_total(&[-5.0, -4.9, -9.0]), (1, vec![0, 2]));
        assert_eq!(choose_by_total(&[-3.0, -3.0]), (0, vec![1]));
        // 其余的按分数从高到低，落后再多也排在里面
        assert_eq!(choose_by_total(&[-9.0, -2.0, -4.0, -3.0, -50.0]), (1, vec![3, 2, 0, 4]));
        // 异常输入保持首选
        assert_eq!(choose_by_total(&[]), (0, vec![]));
        assert_eq!(choose_by_total(&[-1.0, f64::NAN, 5.0]), (0, vec![]));
    }

    #[test]
    fn second_place_is_always_filled_and_third_place_must_be_worth_it() {
        let picked = |pool: &[&str], totals: &[f64]| {
            let pool: Vec<String> = pool.iter().map(|t| t.to_string()).collect();
            let (best, order) = choose_by_total(totals);
            pick_runner_ups(&pool, totals, best, &order)
        };
        // 第二名落后再多也留着，第三名落后太多就不要
        let pool = ["去冲绳玩", "去重生玩", "去充盛玩"];
        assert_eq!(picked(&pool, &[-10.0, -14.0, -12.0]), ["去充盛玩", "去重生玩"]);
        assert_eq!(picked(&pool, &[-10.0, -10.0 - THIRD_PLACE_MAX_GAP - 0.1, -12.0]), ["去充盛玩"]);
        assert_eq!(picked(&pool, &[-10.0, -50.0, -40.0]), ["去充盛玩"]);
        assert!(picked(&pool[..1], &[-10.0]).is_empty());
        assert_eq!(picked(&["擦呢", "cane", "蚕蛾"], &[-10.0, -11.0, -12.0]), ["蚕蛾"]);

        // 只差「他」「她」「它」的至多占一个位置，不论排在第几；内容不同的，人称跟首选一样
        let pool = ["他怎么发货", "它怎么发货", "她怎么发货", "它怎么发火", "他怎么发火"];
        assert_eq!(picked(&pool, &[-10.0, -11.0, -12.0, -13.0, -14.0]), ["它怎么发货", "他怎么发火"]);
        assert_eq!(picked(&pool, &[-10.0, -13.0, -12.0, -11.0, -14.0]), ["他怎么发火", "她怎么发货"]);
        assert_eq!(picked(&pool, &[-14.0, -13.0, -12.0, -10.0, -11.0]), ["他怎么发火", "它怎么发货"]);
        // 候选池里没有人称一样的，就按总分
        assert_eq!(picked(&pool[..4], &[-10.0, -11.0, -12.0, -13.0]), ["它怎么发货", "它怎么发火"]);
    }

    /// 两个候选的模型分一样，前一个的总分比后一个高多少（保留四位小数）
    fn gap(a: CandidateSignals, b: CandidateSignals, has_context: bool) -> f64 {
        rounded_gap(&likelihoods(&[-20.0, -20.0]), a, b, has_context)
    }

    fn rounded_gap(scores: &CandidateScores, a: CandidateSignals, b: CandidateSignals, has_context: bool) -> f64 {
        let t = total_scores(scores, &[a, b], has_context);
        ((t[0] - t[1]) * 1e4).round() / 1e4
    }

    const PLAIN: CandidateSignals = CandidateSignals {
        trigram_score: None,
        reading_penalty: 0.0,
        change_cost: 0.0,
        adjacent_evidence: 0.0,
        grammar_evidence: 0.0,
        inferred_evidence: 0.0,
        memory_prior: 0.0,
        l1_cost: 0.0,
        is_supplement: false,
        is_correction: false,
        marked_pronouns: 0,
        spelling: Spelling::Other,
    };

    /// 总分的每一项各测一次：两个候选除了这一项都一样
    #[test]
    fn every_signal_moves_the_total_by_its_weight() {
        assert_eq!(gap(PLAIN, PLAIN, true), 0.0);
        // 句末闭合分；不是有限值时不计
        let ends = |a: f64, b: f64| CandidateScores { sentence_end: Some(vec![a, b]), ..likelihoods(&[-20.0, -20.0]) };
        assert_eq!(rounded_gap(&ends(-1.0, -3.0), PLAIN, PLAIN, true), 2.0 * SENTENCE_END_WEIGHT);
        assert_eq!(rounded_gap(&ends(f64::NEG_INFINITY, 0.0), PLAIN, PLAIN, true), 0.0);
        // 词元数
        let tokens = CandidateScores { token_counts: Some(vec![3, 2]), ..likelihoods(&[-20.0, -20.0]) };
        assert_eq!(rounded_gap(&tokens, PLAIN, PLAIN, true), TOKEN_BONUS);
        // 三元分；没有三元分的按池里最低的再低一点算，整池都没有时不计
        let trigram = |score: f32| CandidateSignals { trigram_score: Some(score), ..PLAIN };
        assert_eq!(gap(trigram(-7.0), trigram(-9.0), true), 2.0 * TRIGRAM_WEIGHT);
        assert_eq!(gap(trigram(-7.0), PLAIN, true), TRIGRAM_MISSING_GAP * TRIGRAM_WEIGHT);
        // 次要读音罚分
        let minor = CandidateSignals { reading_penalty: 5.0, ..PLAIN };
        assert_eq!(gap(PLAIN, minor, true), 5.0);
        // 换掉了用户没动过的字
        let changed = CandidateSignals { change_cost: 2.0, ..PLAIN };
        assert_eq!(gap(PLAIN, changed, true), 2.0);
        // 三元模型补进来的整句：扣固定的分，不看它的合成代价
        let supplement = CandidateSignals { is_supplement: true, l1_cost: 4.0, ..PLAIN };
        assert_eq!(gap(PLAIN, supplement, true), SUPPLEMENT_PENALTY);
        assert_eq!(gap(PLAIN, supplement, false), SUPPLEMENT_PENALTY + TOP_PRIOR_WITHOUT_CONTEXT);
        // 纠错得到的首选，也没有首选的加分
        let correction = CandidateSignals { is_correction: true, ..PLAIN };
        for has_context in [true, false] {
            assert_eq!(gap(correction, PLAIN, has_context), -CORRECTION_PENALTY);
        }
    }

    #[test]
    fn evidence_counts_by_how_far_it_can_be_trusted() {
        // 相邻搭配：当前首选也有的那部分算得重，别的候选多出来的算得轻，各有封顶
        let adjacent = |v: f32| CandidateSignals { adjacent_evidence: v, ..PLAIN };
        assert_eq!(gap(adjacent(1.0), PLAIN, true), ADJACENT_EVIDENCE_WEIGHT);
        assert_eq!(gap(PLAIN, adjacent(1.0), true), -EXTRA_ADJACENT_EVIDENCE_WEIGHT);
        assert_eq!(gap(adjacent(1.0), adjacent(2.0), true), -EXTRA_ADJACENT_EVIDENCE_WEIGHT);
        assert_eq!(gap(adjacent(9.0), adjacent(ADJACENT_EVIDENCE_CAP as f32), true), 0.0);
        let capped = EXTRA_ADJACENT_EVIDENCE_WEIGHT * EXTRA_ADJACENT_EVIDENCE_CAP;
        assert_eq!(gap(PLAIN, adjacent(9.0), true), -(capped * 1e4).round() / 1e4);
        // 句式证据、间接搭配不分谁有
        let grammar = |v: f32| CandidateSignals { grammar_evidence: v, ..PLAIN };
        let inferred = |v: f32| CandidateSignals { inferred_evidence: v, ..PLAIN };
        for (evidence, weight) in [(grammar(2.0), GRAMMAR_EVIDENCE_WEIGHT), (inferred(2.0), INFERRED_EVIDENCE_WEIGHT)] {
            assert_eq!(gap(evidence, PLAIN, true), 2.0 * STRUCTURE_EVIDENCE_WEIGHT_WITH_CONTEXT);
            assert_eq!(gap(PLAIN, evidence, true), -2.0 * STRUCTURE_EVIDENCE_WEIGHT_WITH_CONTEXT);
            assert_eq!(gap(evidence, PLAIN, false), 2.0 * weight + TOP_PRIOR_WITHOUT_CONTEXT);
        }
        // 负数、NaN 当作没有
        assert_eq!(gap(inferred(-2.0), adjacent(f32::NAN), true), 0.0);
        // 解码器的直接搭配总分里去掉句式证据，剩下的才是相邻搭配
        let mut both = cand("游了半小时泳", 6, 10.0);
        (both.l1_colloc_bonus, both.l1_grammar_evidence) = (5.0, 2.0);
        let signals = CandidateSignals::new(&both, UserMemory::default());
        assert_eq!((signals.adjacent_evidence, signals.grammar_evidence), (3.0, 2.0));
    }

    #[test]
    fn without_context_the_rules_get_more_say() {
        let cost = |v: f32| CandidateSignals { l1_cost: v, ..PLAIN };
        let with_trigram = |s: CandidateSignals| CandidateSignals { trigram_score: Some(-9.0), ..s };
        let top = TOP_PRIOR_WITHOUT_CONTEXT;
        // 当前首选加固定的分；解码器代价只扣比首选高出的部分，没有三元分时扣得重一些
        assert_eq!(gap(PLAIN, PLAIN, false), top);
        let known = gap(with_trigram(cost(10.0)), with_trigram(cost(12.0)), false);
        assert_eq!(known, 2.0 * COST_WEIGHT_WITHOUT_CONTEXT + top);
        assert_eq!(gap(cost(10.0), cost(12.0), false), 2.0 * COST_WEIGHT_WITHOUT_TRIGRAM + top);
        assert_eq!(gap(cost(10.0), cost(8.0), false), top);
        assert_eq!(gap(cost(10.0), cost(f32::NAN), false), top);
        // 「她」「它」每个字扣一次
        let she = CandidateSignals { marked_pronouns: 2, ..PLAIN };
        assert_eq!(gap(PLAIN, she, false), 2.0 * UNMARKED_PRONOUN_PRIOR + top);
        assert_eq!(CandidateSignals::new(&cand("她说它在这", 5, 10.0), UserMemory::default()).marked_pronouns, 2);
        // 有上文时都不算
        assert_eq!(gap(cost(10.0), CandidateSignals { l1_cost: 12.0, ..she }, true), 0.0);
    }

    #[test]
    fn rarer_chinese_must_lead_by_more_to_replace_typed_english() {
        let english = CandidateSignals { spelling: Spelling::English, l1_cost: 15.0, ..PLAIN };
        // 参数是代价比「常见的中文」高多少
        let chinese = |above: f32| {
            CandidateSignals { spelling: Spelling::Chinese, l1_cost: COMMON_CHINESE_COST as f32 + above, ..PLAIN }
        };
        // 常见的中文（「我们」和 women）和英文平等竞争，越少见要领先得越多，到顶为止
        for (above, lead) in [(-1.0, 0.0), (0.0, 0.0), (1.5, 1.5), (4.0, 4.0), (11.5, TYPED_ENGLISH_LEAD_MAX)] {
            assert_eq!(gap(english, chinese(above), true), lead, "{above}");
        }
        assert_eq!(gap(english, chinese(f32::NAN), true), 0.0);
        // 门槛只看最常见的那个中文，对所有中文一样
        let totals = total_scores(&likelihoods(&[-20.0; 3]), &[english, chinese(8.0), chinese(2.0)], true);
        assert_eq!(totals, [-18.0, -20.0, -20.0]);
        // 选过这个英文词：和个人记忆的先验只算大的那份
        let taught = |boost: f32| CandidateSignals { memory_prior: boost, ..english };
        assert_eq!(gap(taught(8.0), chinese(3.0), true), 3.0);
        assert_eq!(gap(taught(20.0), chinese(3.0), true), 20.0 * USER_PRIOR_WEIGHT);
        // 首选本来就是中文的（`page` → 怕个）一样加；首选里有字母是猜的（`went` → 问题）不加
        assert_eq!(gap(chinese(3.0), english, true), -3.0);
        assert_eq!(gap(CandidateSignals { spelling: Spelling::Other, ..chinese(3.0) }, english, true), 0.0);
        // 没有上文时代价已经算进去了，不加
        let rarer = CandidateSignals { l1_cost: english.l1_cost + 3.0, ..chinese(0.0) };
        assert_eq!(gap(english, rarer, false), 3.0 * COST_WEIGHT_WITHOUT_TRIGRAM + TOP_PRIOR_WITHOUT_CONTEXT);
    }

    #[test]
    fn typed_english_never_loses_to_a_longer_guess() {
        let signals = |top: Spelling| {
            [top, Spelling::English, Spelling::LongerEnglish].map(|spelling| CandidateSignals { spelling, l1_cost: 9.0, ..PLAIN })
        };
        let totals = |top, scores: &[f64]| total_scores(&likelihoods(scores), &signals(top), true);
        // `face`：模型看好 Facebook，由敲全的 face 接替；中文更好时还是中文，长词分低时谁也不变
        assert_eq!(choose_by_total(&totals(Spelling::Chinese, &[-20.0, -25.0, -12.0])).0, 1);
        assert_eq!(choose_by_total(&totals(Spelling::Chinese, &[-10.0, -25.0, -12.0])).0, 0);
        assert_eq!(totals(Spelling::Chinese, &[-20.0, -25.0, -30.0]), [-20.0, -25.0, -30.0]);
        // 打不出分的候选还是不能选；没打完的词（首选是猜的 accepting，照敲的字母是 `accepti`）不接替
        assert_eq!(totals(Spelling::Chinese, &[-20.0, f64::NEG_INFINITY, -12.0])[1], f64::NEG_INFINITY);
        assert_eq!(totals(Spelling::LongerEnglish, &[-12.0, -25.0, -30.0]), [-12.0, -25.0, -30.0]);
    }

    #[test]
    fn spelling_tells_typed_letters_from_guessed_ones() {
        let spelling = |c: &Candidate| CandidateSignals::new(c, UserMemory::default()).spelling;
        assert_eq!(spelling(&coded("page", "page", 4)), Spelling::English);
        assert_eq!(spelling(&coded("in the", "in the", 5)), Spelling::English);
        assert_eq!(spelling(&coded("pages", "pages", 4)), Spelling::LongerEnglish);
        let zh = |preedit: &str, tag: &str, segments: &[(&str, &str, usize)]| spelling(&segmented(preedit, tag, segments));
        assert_eq!(zh("pa'ge", "[词库]", &[("怕个", "pa'ge", 4)]), Spelling::Chinese);
        assert_eq!(zh("tanning", "[记忆·1次]", &[("谭宁", "tanning", 7)]), Spelling::Chinese);
        // 猜的字母、只敲了声母的字、改过的音、中英混写
        assert_eq!(zh("wen'ti", "[简拼]", &[("问题", "wen'ti", 4)]), Spelling::Other);
        assert_eq!(zh("li'ke d", "[整句]", &[("立刻", "li'ke", 4), ("的", "d", 1)]), Spelling::Other);
        assert_eq!(zh("ni'hao", "[纠错 ni'hao]", &[("你好", "ni'hao", 5)]), Spelling::Other);
        assert_eq!(zh("bug le", "[中英混输]", &[("bug", "bug", 3), ("了", "le", 2)]), Spelling::Other);
    }

    #[test]
    fn user_memory_prior_scales_explicit_choices_only() {
        let plain = UserMemory { boost: 2.0, explicit: false };
        let taught = UserMemory { boost: 2.0, explicit: true };
        assert_eq!(plain.prior(), 2.0);
        assert_eq!(taught.prior(), 2.0 * EXPLICIT_CHOICE_PRIOR_FACTOR);
        // 记忆强度本身不变（`Contested` 的门槛比较的是它）
        assert_eq!(taught.boost, 2.0);
        assert_eq!(UserMemory::default().prior(), 0.0);
        assert_eq!(UserMemory { boost: 0.0, explicit: true }.prior(), 0.0);
        // 负数、NaN、无穷大都按 0 算
        for odd in [-1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for explicit in [false, true] {
                assert_eq!(UserMemory { boost: odd, explicit }.prior(), 0.0, "{odd} {explicit}");
            }
        }
    }

    #[test]
    fn a_host_request_past_its_deadline_is_no_longer_pending() {
        let shared = InProcessShared::new(LlmCache::default(), NotifySlot::default());
        let chooser = HostChooser::new("test", "测试", Arc::new(|_| {})).with_timeout(Duration::from_secs(3600));
        shared.set_chooser(Some(chooser));
        let request = || InProcessRequest {
            cache_key: "chooser:test:0:上文\tshiyan".to_string(),
            pinyin_input: "shiyan".to_string(),
            surrounding_context: "上文".to_string(),
            pool: vec!["实验".to_string(), "誓言".to_string()],
            signals: vec![],
        };
        // 测试自己扮演后台线程：投递的任务先攒着，什么时候执行由测试决定；超时也由测试直接改时限来模拟
        let mut queued: Vec<InProcessDispatch> = Vec::new();
        let run_queued = |queued: &mut Vec<InProcessDispatch>| {
            for dispatch in queued.drain(..) {
                match dispatch {
                    InProcessDispatch::Choose(job) => shared.run_choose_job(job),
                    InProcessDispatch::Score(_) | InProcessDispatch::ScoreNextWords(_) => {
                        panic!("没有装打分器")
                    }
                }
            }
        };
        let expire = || {
            let mut state = shared.lock();
            let pending = state.pending_choice.as_mut().expect("有一个等待中的请求");
            pending.deadline = Instant::now() - Duration::from_millis(1);
        };

        assert!(!shared.result_pending());
        shared.lookup_or_request(Some(request()), &mut |d| queued.push(d));
        assert!(shared.result_pending(), "请求已登记、后台线程还没发出");
        run_queued(&mut queued);
        assert!(shared.result_pending(), "已发给宿主，还在等待时限之内");
        expire();
        assert!(!shared.result_pending(), "超过等待时限：迟到的答复只会被丢弃，再等也没有结果");

        // 同一输入再次重排：重新投递请求。后台线程发出它之前，超时的旧请求还登记着，但已经有新请求排队，仍算在等
        shared.lookup_or_request(Some(request()), &mut |d| queued.push(d));
        assert_eq!(queued.len(), 1);
        assert!(shared.result_pending(), "新请求排着队");
        run_queued(&mut queued);
        assert!(shared.result_pending(), "新请求还在时限之内");
        expire();
        assert!(!shared.result_pending());

        // 迟到的答复按超时丢弃，等待标记随之清除
        let id = shared.lock().pending_choice.as_ref().unwrap().id;
        assert_eq!(shared.deliver(id, Some("誓言")), ChooserDelivery::TimedOut);
        assert!(!shared.result_pending());
        assert!(shared.lock().wanted_key.is_none());
    }

    /// 宿主选词器的测试台：测试自己扮演后台线程（投递的任务先攒着，什么时候处理由测试决定，处理时按投递顺序
    /// 一个不落），超时由测试直接改时限来模拟；宿主收到的事件按顺序记下
    struct ChooserBench {
        shared: InProcessShared,
        queued: Vec<InProcessDispatch>,
        events: Arc<Mutex<Vec<ChooserEvent>>>,
    }

    impl ChooserBench {
        fn new() -> Self {
            let events: Arc<Mutex<Vec<ChooserEvent>>> = Arc::default();
            let sink = Arc::clone(&events);
            let callback: ChooserCallback = Arc::new(move |event| sink.lock().unwrap().push(event));
            let shared = InProcessShared::new(LlmCache::default(), NotifySlot::default());
            shared.set_chooser(Some(HostChooser::new("test", "测试", callback).with_timeout(Duration::from_secs(3600))));
            Self { shared, queued: Vec::new(), events }
        }

        /// 一次击键，等的是缓存键 `key` 的结果；`None` 表示这次击键不需要大模型
        fn keystroke(&mut self, key: Option<&str>) {
            let request = key.map(|key| InProcessRequest {
                cache_key: key.to_string(),
                pinyin_input: "shiyan".to_string(),
                surrounding_context: "上文".to_string(),
                pool: vec!["实验".to_string(), "誓言".to_string()],
                signals: vec![],
            });
            let queued = &mut self.queued;
            self.shared.lookup_or_request(request, &mut |d| queued.push(d));
        }

        fn run_queued(&mut self) {
            for dispatch in self.queued.drain(..) {
                match dispatch {
                    InProcessDispatch::Choose(job) => self.shared.run_choose_job(job),
                    InProcessDispatch::Score(_) | InProcessDispatch::ScoreNextWords(_) => {
                        panic!("没有装打分器")
                    }
                }
            }
        }

        fn expire(&self) {
            let mut state = self.shared.lock();
            let pending = state.pending_choice.as_mut().expect("有一个等待中的请求");
            pending.deadline = Instant::now() - Duration::from_millis(1);
        }

        fn pending_id(&self) -> Option<u64> {
            self.shared.lock().pending_choice.as_ref().map(|p| p.id)
        }

        /// 宿主收到的事件，`Request(编号)` 记作 `(true, 编号)`，`Cancel { 编号 }` 记作 `(false, 编号)`
        fn events(&self) -> Vec<(bool, u64)> {
            let events = self.events.lock().unwrap();
            events
                .iter()
                .map(|e| match e {
                    ChooserEvent::Request(r) => (true, r.id),
                    ChooserEvent::Cancel { id } => (false, *id),
                })
                .collect()
        }
    }

    #[test]
    fn a_queued_request_for_another_key_does_not_keep_an_expired_wait_pending() {
        let mut bench = ChooserBench::new();
        // 键 B：请求已发给宿主
        bench.keystroke(Some("B"));
        bench.run_queued();
        let first = bench.pending_id().unwrap();
        // 敲一个字母（键 A）：新请求排着队；后台线程处理它之前又删掉（回到键 B）：B 的请求还在等，不再投递
        bench.keystroke(Some("A"));
        bench.keystroke(Some("B"));
        assert_eq!(bench.queued.len(), 1);
        assert!(bench.shared.result_pending());
        // 后台线程这才处理 A 的任务：最新击键等的是 B、B 的请求还在时限之内，A 的任务被丢弃
        bench.run_queued();
        assert_eq!(bench.pending_id(), Some(first));
        assert!(bench.shared.result_pending(), "B 的请求还在时限之内");
        // B 的请求超时：什么也没有排着队，再等也等不到结果
        bench.expire();
        assert!(!bench.shared.result_pending());
        assert_eq!(bench.shared.deliver(first, Some("誓言")), ChooserDelivery::TimedOut);
        assert_eq!(bench.events(), [(true, first)], "宿主只收到 B 的那一次请求");
    }

    #[test]
    fn an_expired_request_voided_without_a_new_one_is_no_longer_pending() {
        // 同上，但后台线程处理 A 的任务时 B 的请求已经超时：B 的请求随之作废，也没有为 B 发出新请求
        let mut bench = ChooserBench::new();
        bench.keystroke(Some("B"));
        bench.run_queued();
        let first = bench.pending_id().unwrap();
        bench.keystroke(Some("A"));
        bench.keystroke(Some("B"));
        bench.expire();
        assert!(!bench.shared.result_pending(), "排着队的是 A 的请求，不会替 B 发出");
        bench.run_queued();
        assert_eq!(bench.pending_id(), None, "超时的请求被作废");
        assert!(!bench.shared.result_pending(), "没有为 B 发出新请求");
        assert_eq!(bench.shared.deliver(first, Some("誓言")), ChooserDelivery::Stale);
        // 同一输入再次重排：重新发出请求，又开始等
        bench.keystroke(Some("B"));
        assert!(bench.shared.result_pending());
        bench.run_queued();
        let second = bench.pending_id().unwrap();
        assert!(second > first);
        assert!(bench.shared.result_pending());
        assert_eq!(bench.events(), [(true, first), (false, first), (true, second)]);

        // 中间那次击键不需要大模型时也一样：作废任务排着队，回到 B 时 B 的请求还没超时、不再投递，
        // 超时之后后台线程才处理作废任务
        let mut bench = ChooserBench::new();
        bench.keystroke(Some("B"));
        bench.run_queued();
        let first = bench.pending_id().unwrap();
        bench.keystroke(None);
        bench.keystroke(Some("B"));
        assert_eq!(bench.queued.len(), 1);
        assert!(bench.shared.result_pending(), "B 的请求还在时限之内");
        bench.expire();
        bench.run_queued();
        assert_eq!(bench.pending_id(), None);
        assert!(!bench.shared.result_pending());
        assert_eq!(bench.shared.deliver(first, Some("誓言")), ChooserDelivery::Stale);
        assert_eq!(bench.events(), [(true, first), (false, first)]);
    }

    #[test]
    fn host_choice_is_aligned_to_pool() {
        let pool = vec!["AI 选词".to_string(), "爱选词".to_string()];
        assert_eq!(match_choice_in_pool(" 爱选词\n", &pool), Some("爱选词"));
        assert_eq!(match_choice_in_pool("AI选词", &pool), Some("AI 选词"));
        assert_eq!(match_choice_in_pool("爱炫词", &pool), None);
        assert_eq!(match_choice_in_pool("   ", &pool), None);
    }

    #[test]
    fn a_correction_on_top_yields_to_a_nearly_as_fluent_exact_candidate() {
        struct FixedScorer(Vec<f64>);
        impl CandidateScorer for FixedScorer {
            fn model_id(&self) -> String {
                "fixed".to_string()
            }
            fn score(&self, _context: &str, _candidates: &[String]) -> Result<Vec<f64>, ScoreError> {
                Ok(self.0.clone())
            }
            fn cancel(&self) {}
        }

        // 模型觉得纠错得到的首选通顺一点（1.5 nat）：用户多半没有打错，还是用原样敲出来的那句；
        // 两个都是原样敲出来的，就听模型的
        for (is_correction, expect) in [(true, "麻烦死了"), (false, "麻烦事了")] {
            let shared = InProcessShared::new(LlmCache::default(), NotifySlot::default());
            shared.set_scorer(Some(Arc::new(FixedScorer(vec![-23.0, -24.5]))));
            let key = format!("scorer:fixed:0:\tmafansile_{is_correction}");
            let mut dispatched = Vec::new();
            shared.lookup_or_request(
                Some(InProcessRequest {
                    cache_key: key.clone(),
                    pinyin_input: "mafansile".to_string(),
                    surrounding_context: String::new(),
                    pool: vec!["麻烦事了".to_string(), "麻烦死了".to_string()],
                    signals: vec![
                        CandidateSignals { is_correction, ..Default::default() },
                        CandidateSignals::default(),
                    ],
                }),
                &mut |d| dispatched.push(d),
            );
            assert_eq!(dispatched.len(), 1);
            match dispatched.pop().unwrap() {
                InProcessDispatch::Score(job) => shared.run_score_job(job),
                InProcessDispatch::Choose(_) | InProcessDispatch::ScoreNextWords(_) => {
                    panic!("expected score job")
                }
            }
            let picked = shared.cache_get(&key).map(|c| c.best);
            assert_eq!(picked.as_deref(), Some(expect), "is_correction={is_correction}");
        }
    }
}
