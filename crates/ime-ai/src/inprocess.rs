//! 不经过 HTTP 的大模型选词后端接口：进程内打分器与宿主选词器。
//!
//! Windows 版的大模型选词通过 HTTP 访问本机 `llama-server` 或云端接口（见 `openai_client`）。
//! iOS 键盘扩展里没有子进程，也不适合在 Rust 一侧发起网络请求，因此 [`crate::DualModeAiOrchestrator`]
//! 另外提供两个挂载点，二者都沿用原有的「后台计算 → 写入 `llm_cache` → 触发刷新回调」流程：
//!
//! 1. [`CandidateScorer`]：进程内打分器（`ime-llm` 用 llama.cpp 实现）。后台线程把上文与候选池交给它，
//!    得到每个候选的精确对数似然，再由 [`choose_by_exact_scores`] 决定首选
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

use ime_core::Candidate;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// 交给进程内打分器 / 宿主选词器的候选池上限（容纳原有 5–8 候选 + 最多 4 条三元补充整句）
pub const SCORING_POOL_MAX: usize = 12;

/// 空闲态下一词异步重排候选头段上限（保持单批 <= 8 路并行）
pub const NEXT_WORD_SCORING_MAX: usize = 8;

/// 联合打分中句末闭合（`log P("。" | ctx + cand)`）的权重。1.0 即不打折：
/// 它与候选自身的似然相加，正好是模型给「这句话到此说完」的对数概率
pub const JOINT_EOS_WEIGHT: f64 = 1.0;
/// 联合打分中三元模型（`log10`）的权重
pub const JOINT_TRIGRAM_WEIGHT: f64 = 0.6;
/// 联合打分推翻第一步裁决所需的最小领先分差。这几个常量的取值依据见 [`apply_joint_trigram_eos_decision`]
pub const JOINT_OVERRIDE_MARGIN: f64 = 2.0;
/// 第一步选中的候选比联合冠军多出的搭配证据（直接 + 间接），每多 1 分，改判门槛再加这么多
pub const JOINT_EVIDENCE_MARGIN_WEIGHT: f64 = 2.7;
/// 算上一项时，每个候选的搭配证据以此封顶
pub const JOINT_EVIDENCE_CAP: f32 = 6.0;
/// 联合打分下保留近分备选整句的最大分差（联合分多加了几项，刻度比 [`LLM_RUNNER_UP_MAX_GAP`] 宽）
pub const LLM_JOINT_BACKUP_MAX_GAP: f64 = 8.5;

/// 空闲态下一词异步重排时的词长归一化指数（`log P(w | ctx) / len(w)^alpha`）：
/// 避免端侧语言模型系统性偏袒单字高频词，同时保留多字固定搭配（如「配置很高」「安排一下」）的语义优势。
pub const NEXT_WORD_LEN_NORM_ALPHA: f64 = 0.75;

/// 空闲态下一词重排缓存容量上限
pub(crate) const NEXT_WORD_CACHE_MAX_ENTRIES: usize = 128;

/// 有上文时，替换当前首选所需的最小对数似然优势（nat）。0 即直接取最高分。
/// 取值依据见 [`choose_by_exact_scores`]。
pub const EXACT_SCORE_MARGIN_WITH_CONTEXT: f64 = 0.0;

/// 无上文时，替换当前首选所需的最小对数似然优势（nat）。
/// 没有语境时词库词频与规则重排更可靠，沿用 HTTP 路径的 e^2.3 ≈ 10 倍门槛。
/// 取值依据见 [`choose_by_exact_scores`]。
pub const EXACT_SCORE_MARGIN_NO_CONTEXT: f64 = 2.3;

/// 打分器的错误类型
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScoreError {
    /// 请求被 [`CandidateScorer::cancel`] 取消
    #[error("打分请求已取消")]
    Cancelled,
    #[error("打分失败: {0}")]
    Failed(String),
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

    /// 单遍返回 `(scores, Some(eos_deltas))`，其中 `eos_deltas[i] = log P("。" | ctx + candidates[i])`。
    /// 默认回退调用 [`Self::score`] 并返回 `None`，保持所有既有自定义打分器完全兼容。
    fn score_with_eos(
        &self,
        context: &str,
        candidates: &[String],
    ) -> Result<(Vec<f64>, Option<Vec<f64>>), ScoreError> {
        self.score(context, candidates).map(|scores| (scores, None))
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

/// 挑选交给进程内打分器 / 宿主选词器的候选池：按当前排序取前 [`SCORING_POOL_MAX`] 个「合理」候选，
/// 第 0 项是当前首选。合理性约束：
///
/// 1. 必须覆盖整段输入——只覆盖部分输入的前缀候选与整句候选长度不同，似然不可比；
/// 2. 文本（忽略显示用空格）去重；纯 ASCII 候选另外忽略大小写，只留排在前面的那个
///    （`Docker` / `docker` 是同一个词的两种写法，哪种写法更「通顺」不该由语言模型决定）；
/// 3. 剔除模糊音纠错候选（`[纠错…]`，当前首选除外）——语言模型只知道哪个词更常见，
///    不知道用户实际敲的是哪个音，放进池里只会让更常见的近音词顶掉用户敲对的词（「自拍」→「指派」）；
/// 4. 当前首选是词库整词（单段、非纠错）时，只允许其它整词参与——与 HTTP 路径相同的保护，
///    防止「可以 + 乐」这类多段拼凑推翻词库整词；
/// 5. 当前首选是用户原样敲出来的英文（文本是纯 ASCII，且编码 [`Candidate::preedit`] 去掉分隔符后的字母数等于
///    [`Candidate::consumed_len`]，如 `CPU<cpu>`、`Intel<intel>`、`bug<bug>`）时，剔除编码比输入长的候选：
///    简拼展开（`菜谱<cai'pu>`、`失去了<shi'qu'le>`）与英文补全（`intelligent<intelligent>`）是在猜用户没敲出来的字母。
///    理由与第 3 条相同：模型只看得到上文之后哪个词更通顺，看不到用户敲的就是 c-p-u。
///    编码与输入等长的候选不受影响（`AI<ai>` 与 `爱<ai>`、`API<api>` 与 `阿批<a'pi>` 是真正的歧义，仍交给模型）。
///
/// 第 5 条只管「英文首选敲全了」这一种情况，其余的候选池与原来完全相同：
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
/// 相比，这里不按代价差剔除、上限放宽到 8 个：那条过滤是为了防止 Top-256 近似打分与生成式选择题被凑数候选带偏；
/// 在中文同音词之间，精确的整词表对数似然能把不通顺的候选压到很低，按代价过滤、只取前 4 个反而会把语境需要的
/// 低频同音词（如「誓言」「边城」）挡在候选池外。各种候选池策略的实测对照见 `tools/eval --explore`。
///
/// 但似然**不能**拿来让中文词与用户原样敲出的英文竞争，这正是第 5 条的来历：英文缩写接在中文上文之后，
/// 似然天然低于常见的中文词。没有第 5 条时，任意不相关的上文之后敲 `cpu`，Qwen2.5-0.5B 会把首选从 CPU 换成
/// 「菜谱」，`sql` → 失去了，`intel` → intelligent，`docker` → docker。`data/eval/english_cases.tsv`（68 个规则重排
/// 本来就对的英文 / 中英混输用例）上，没有第 5 条与大小写去重时 Qwen2.5-0.5B 改错 13 个、Qwen3-0.6B 改错 6 个，
/// 有了之后都是 0 个；其余用例集的候选池一个都没有变。
pub fn select_scoring_pool(candidates: &[Candidate]) -> Vec<Candidate> {
    let max_len = candidates.iter().map(|c| c.consumed_len).max().unwrap_or(0);
    let is_fuzzy = |c: &Candidate| c.tag.starts_with("[纠错") || c.tag.starts_with("[错音·近义");
    let mut top_is_exact_word = false;
    let mut top_code_letters = String::new();
    let mut top_trigram_score: Option<f32> = None;
    // 首选是否是用户原样敲出来的英文（第 5 条），或带精确英文词的中英混输整句（如「趁现在 AI」，不能让纯中文「趁现在艾」顶掉）
    let mut top_is_typed_english = false;
    let mut top_is_exact_bilingual = false;
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<Candidate> = Vec::with_capacity(SCORING_POOL_MAX);
    // 两段式选池（对齐整体优化方案 5.1）：
    // 1) 常规 L1/规则候选沿用旧上限 8（无三元打分时放宽至 SCORING_POOL_MAX）；
    // 2) 开启三元模型时，再从全部剩余合法全长候选中按 `trigram_score` 降序补足至多 4 条（总上限 12），
    //    确保三元前 4 整句无论以 `[三元备选]` 新补入还是早已埋在 L1 长列表后排（如九宫格第 53 位）都能稳定进入大模型打分池。
    let has_trigram_scores = candidates
        .iter()
        .any(|c| c.consumed_len == max_len && c.trigram_score.is_some_and(f32::is_finite));
    let regular_cap = if has_trigram_scores {
        8
    } else {
        SCORING_POOL_MAX
    };
    let mut regular_count = 0usize;
    let mut tri_overflow: Vec<(usize, f32, &Candidate)> = Vec::new();
    for (idx, c) in candidates.iter().enumerate() {
        if c.consumed_len != max_len
            || c.text.is_empty()
            || matches!(c.tag.as_str(), "[联想补全]" | "[记忆联想]")
        {
            continue;
        }
        let is_tri_sup = c.tag == "[三元备选]";
        let c_letters = code_letters_normalized(&c.preedit);
        let input_letter_len = if c.segment_spans.is_empty() {
            max_len
        } else {
            c.segment_spans
                .iter()
                .map(|s| s.end.saturating_sub(s.start))
                .sum()
        };
        if out.is_empty() {
            top_is_exact_word = c.segments.len() == 1 && !is_fuzzy(c) && c.l1_cost < 13.55;
            top_code_letters = c_letters;
            top_trigram_score = c.trigram_score;
            let full_code = top_code_letters.len() == input_letter_len;
            top_is_typed_english = c.text.is_ascii() && full_code;
            top_is_exact_bilingual = !c.text.is_ascii()
                && c.tag == "[中英混输]"
                && full_code
                && c.text.bytes().any(|b| b.is_ascii_alphabetic());
        } else {
            let is_diff_reading_same_len = !top_code_letters.is_empty()
                && top_code_letters.len() == input_letter_len
                && c_letters.len() == input_letter_len
                && c_letters != top_code_letters;
            let is_context_supported_split =
                c.segments.len() == 2 && c.l1_inferred_colloc_bonus > 0.0;
            let is_trigram_preferred_long_split = c.text.chars().count() >= 3
                && (is_tri_sup
                    || c.trigram_score
                        .zip(top_trigram_score)
                        .is_some_and(|(ct, tt)| ct > tt));
            if is_fuzzy(c)
                || (top_is_exact_word
                    && c.segments.len() != 1
                    && !is_diff_reading_same_len
                    && !is_context_supported_split
                    && !is_trigram_preferred_long_split)
                || (top_is_typed_english && c_letters.len() > input_letter_len)
                || (top_is_exact_bilingual && !c.text.bytes().any(|b| b.is_ascii_alphabetic()))
            {
                continue;
            }
        }
        if !is_tri_sup && regular_count < regular_cap {
            if !seen.insert(pool_dedupe_key(&c.text)) {
                continue;
            }
            regular_count += 1;
            out.push(c.clone());
        } else if has_trigram_scores {
            if let Some(ts) = c.trigram_score.filter(|v| v.is_finite()) {
                tri_overflow.push((idx, ts, c));
            }
        }
    }
    if has_trigram_scores && out.len() < SCORING_POOL_MAX && !tri_overflow.is_empty() {
        tri_overflow.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut added_tri = 0usize;
        for (_, _, c) in tri_overflow {
            if out.len() >= SCORING_POOL_MAX || added_tri >= 4 {
                break;
            }
            if !seen.insert(pool_dedupe_key(&c.text)) {
                continue;
            }
            out.push(c.clone());
            added_tri += 1;
        }
    }
    out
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

/// 根据精确对数似然（索引 0 为当前首选）决定最终首选，返回被选中的下标。
///
/// - 有上文：取最高分（[`EXACT_SCORE_MARGIN_WITH_CONTEXT`] = 0）。
/// - 无上文：最高分须比当前首选高出 [`EXACT_SCORE_MARGIN_NO_CONTEXT`]（2.3 nat）才替换。
///
/// 分数含 NaN 或为空时保持当前首选（调度器在此之前就用 [`scores_are_usable`] 把这类结果当作打分失败，
/// 不写缓存也不打标签；这里的兜底是给直接调用本函数的代码准备的）。
///
/// `-inf` 表示「这个候选不能选」，按普通的数值比较处理：`-inf` 的候选永远不会被选中；
/// 当前首选是 `-inf` 而别的候选有分数时，换成其中分数最高的（有无上文都一样，差值是 `+inf`，必然超过阈值）；
/// 全部是 `-inf` 时保持当前首选。
///
/// # 取值依据
///
/// 用 `tools/eval --explore` 在 [`select_scoring_pool`] 的候选池上实测（Qwen2.5-0.5B / Qwen3-0.6B，Q4_K_M；
/// 「改错」指规则重排本来正确、被大模型换成错误候选的用例数）：
///
/// | 用例集 | 仅规则 | 阈值 0 | 阈值 0.5 | 阈值 1.2 | 阈值 2.0 |
/// |---|---|---|---|---|---|
/// | `context_cases.tsv`（50 个，有上文） | 38 | 45 / 46，改错 0 | 44 / 46 | 43 / 46 | 43 / 46 |
/// | `phrase_split_cases.tsv`（400 个，有上文） | 358 | 386 / 388，改错 4 / 2 | 386 / 388 | 386 / 387 | 386 / 387 |
/// | `phrase_nocontext_cases.tsv`（400 个，无上文） | 397 | 396 / 395，改错 2 / 3 | 396 / 395 | 397 / 396 | 397 / 397，改错 1 |
///
/// 有上文时加阈值没有换来任何好处：对照集上的正确数不随阈值上升（少改错几个的同时也少修正几个），
/// 上下文用例却要丢掉 1~2 个靠微弱优势翻对的用例（「配制药物」只高出 0.14 nat，「权力」高出 0.94 nat），
/// 所以直接取最高分。
/// HTTP 路径的 1.2 nat 阈值是为 Top-256 近似打分的噪声准备的，精确打分不需要。
///
/// 无上文时模型只能判断「哪个词更常见」，直接取最高分是净损失（改错多于修正）；阈值到 2.0 以上才回到不亏，
/// 沿用 HTTP 路径的 2.3 nat。在没有标准答案的 `golden_inputs.tsv` 长输入上抽查（`tools/eval --audit`），
/// 2.3 nat 以上的替换里好坏参半，因此无上文时大模型的收益尚未得到证实，阈值只保证它基本不添乱。
pub fn choose_by_exact_scores(scores: &[f64], has_context: bool) -> usize {
    if scores.is_empty() || scores.iter().any(|s| s.is_nan()) {
        return 0;
    }
    let mut best = 0usize;
    for (i, &s) in scores.iter().enumerate() {
        if s > scores[best] {
            best = i;
        }
    }
    let margin = if has_context {
        EXACT_SCORE_MARGIN_WITH_CONTEXT
    } else {
        EXACT_SCORE_MARGIN_NO_CONTEXT
    };
    if best != 0 && scores[best] - scores[0] >= margin {
        best
    } else {
        0
    }
}

/// 个人记忆强度（`UserDict::user_boost`，每次默认上屏 +2.8、主动改选 +6.5、上限 12，约 7 天半衰期）
/// 折算成对数似然时乘的系数。0.25 意味着空格接受过的词最多相当于 3 nat 的先验。
/// 取值依据见 [`choose_with_user_priors`]。
pub const USER_PRIOR_WEIGHT: f64 = 0.25;

/// 无上文时，将解码器 L1 相对代价（`l1_cost[i] - l1_cost[0]`）折算为对数似然先验的线性权重。
/// 纯一元词频领先（`l1_colloc_bonus` 与 `l1_inferred_colloc_bonus` 均无优势，如 `我不想注销` vs `我不想住校`）只受温和线性系数约束，
/// 不设陡峭硬膝盖，允许大模型在具备明确语义优势时纠偏；
/// 当候选具备显式语料搭配（直接通道 `l1_colloc_bonuses`）或跨谓前桥接推测（间接通道 `l1_inferred_colloc_bonuses`）优势时，
/// 分通道计分并严格封顶任意两候选之间的最大差值（`<= L1_COLLOC_MAX_SPREAD_NO_CONTEXT`）。
pub const L1_COST_PRIOR_WEIGHT_NO_CONTEXT: f64 = 0.70;
pub const L1_DIRECT_COLLOC_DEADZONE_NO_CONTEXT: f32 = 0.55;
pub const L1_DIRECT_COLLOC_WEIGHT_NO_CONTEXT: f64 = 3.80;
pub const L1_INFERRED_COLLOC_DEADZONE_NO_CONTEXT: f32 = 0.55;
pub const L1_INFERRED_COLLOC_WEIGHT_NO_CONTEXT: f64 = 3.40;
pub const L1_COLLOC_MAX_SPREAD_NO_CONTEXT: f64 = 12.0;

/// 有上文且非纠错首选时，分通道融合强语料证据：
/// - 常规上下文消歧（直接搭配差 ≤ 1.10 且桥接推测差 ≤ 1.80）零干预、完全尊重模型条件似然；
/// - 直接证据通道（如 `我想去|冲绳` `2.19`、`我现在在|冲绳` `1.87`、`账号需要|注销` `4.12`）：超出 `1.10` 死区部分按 `5.60` 折算，通道净差封顶 `6.5`；
/// - 间接桥接推测通道（仅限有谓前桥接的二跳省略，如 `私立好像都要|住校`、`我看|私立好像都要住校`）：超出 `1.80` 死区部分按 `2.60` 折算，通道净差封顶 `6.5`；
/// - 合并后任意两候选的最大搭配差值统一封顶 `L1_COLLOC_MAX_SPREAD_WITH_CONTEXT = 7.0`，避免单条噪声搭配推翻高置信上下文判断。
pub const L1_DIRECT_COLLOC_DEADZONE_WITH_CONTEXT: f32 = 1.10;
pub const L1_DIRECT_COLLOC_WEIGHT_WITH_CONTEXT: f64 = 5.60;
pub const L1_DIRECT_COLLOC_MAX_SPREAD_WITH_CONTEXT: f64 = 6.5;
pub const L1_INFERRED_COLLOC_DEADZONE_WITH_CONTEXT: f32 = 1.80;
pub const L1_INFERRED_COLLOC_WEIGHT_WITH_CONTEXT: f64 = 2.60;
pub const L1_INFERRED_COLLOC_MAX_SPREAD_WITH_CONTEXT: f64 = 6.5;
pub const L1_COLLOC_MAX_SPREAD_WITH_CONTEXT: f64 = 7.0;

/// 有上文时，仅针对九宫格跨读音挑战者（`diff_reading_from_top[i] == true`）的 L1 相对代价先验权重与死区。
/// 全键盘精确候选与首选读音完全一致（`diff_reading_from_top` 全为 `false`），不受影响；
/// 九宫格下，若跨读音挑战者与 L1 首选代价接近（差值 ≤ 0.85，如 `出发早了` vs `出发晚了`），零惩罚、完全交由语境似然裁决；
/// 若挑战者 L1 词频与规则搭配代价明显落后（差值 > 0.85，如 `当前+路径 -> 滤镜`、`这个+前提 -> 山体`），
/// 扣除超出死区部分 × 权重，要求模型在语境似然上具备对应优势才可推翻 L1 首选。
pub const L1_COST_PRIOR_DEADZONE_T9_DIFF_READING_WITH_CONTEXT: f32 = 0.85;
pub const L1_COST_PRIOR_WEIGHT_T9_DIFF_READING_WITH_CONTEXT: f64 = 0.55;

/// 主动改选过（没要首选、点了这个词）的词，个人记忆强度再乘的倍数：最多相当于 9 nat 的先验。
///
/// 空格接受首选只说明用户不反对，主动改选才说明「对我来说模型选错了」。只按记忆强度一视同仁时，
/// 两种情况分不开：系数大了，空格养成的习惯会盖过上文给出的明确判断；系数小了，用户纠正过的词换个上文又被模型换掉。
/// 测量见 [`choose_with_user_priors`] 的表（习惯词、教会的词、反过来三个测试）。由 [`UserMemory::prior`] 乘上它：调用方（`ime-session`）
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
    /// 交给 [`choose_with_user_priors`] 的先验：主动改选过的词乘 [`EXPLICIT_CHOICE_PRIOR_FACTOR`]。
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

/// 有个人记忆时的裁决：把记忆强度当作先验与模型的对数似然相加，再按 [`choose_by_exact_scores`] 的规则取首选。
/// `priors` 与 `scores` 等长、一一对应；全为 0（没有任何记忆）时与 [`choose_by_exact_scores`] 完全相同。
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
/// 模型判断错误、需要用户纠正、而且上文末尾完全相同的地方，另由上文相关的纠正记忆（`UserDict::record_context_choice`）记住。
pub fn choose_with_user_priors(scores: &[f64], priors: &[f32], has_context: bool) -> usize {
    // 记忆强度只取有限的正数；负数、NaN、无穷大都当作没有（`-inf` 的分数加上 `+inf` 的先验会变成 NaN）
    let usable_prior = |p: f32| if p.is_finite() && p > 0.0 { f64::from(p) } else { 0.0 };
    if priors.len() != scores.len() || priors.iter().all(|p| usable_prior(*p) == 0.0) {
        return choose_by_exact_scores(scores, has_context);
    }
    // `-inf`（不能选的候选）加上有限的先验仍是 `-inf`：记忆再强也救不回一个打不出分的候选
    let adjusted: Vec<f64> = scores
        .iter()
        .zip(priors)
        .map(|(s, p)| s + USER_PRIOR_WEIGHT * usable_prior(*p))
        .collect();
    choose_by_exact_scores(&adjusted, has_context)
}

/// 封顶一组候选的证据差：谁都不会比证据最强的候选低超过 `max_spread`，不超限的候选之间差值原样保留。
///
/// 只截断落后太多的，不能整组等比例缩小：缩小时，池里只要混进一个毫无证据的句子，
/// 真正在竞争的两句之间的差也跟着变小（`youlebanxiaoshiyong` 的池里多一句「游乐半小时用」，
/// 「游了半小时泳」对「有了半小时用」的证据优势就从 6.3 缩到 4.0）。
fn clamp_pairwise_spread(deltas: &mut [f64], max_spread: f64) {
    if deltas.len() < 2 || !(max_spread.is_finite() && max_spread > 0.0) {
        return;
    }
    let floor = deltas.iter().copied().fold(f64::NEG_INFINITY, f64::max) - max_spread;
    for d in deltas.iter_mut() {
        *d = d.max(floor);
    }
}

/// 无上文且首选不是纠错结果时，候选按解码器代价比首选高出多少扣分，两步裁决共用（取值见 [`L1_COST_PRIOR_WEIGHT_NO_CONTEXT`]）。
/// 三元模型补进来的整句用的是合成代价（比首选至少高 2.5），等于要求模型对词库没想到的句子多一点把握。
fn no_context_cost_penalty(l1_costs: &[f32], i: usize) -> f64 {
    match (l1_costs.first(), l1_costs.get(i)) {
        (Some(&base), Some(&c)) if base.is_finite() && c.is_finite() && c > base => {
            L1_COST_PRIOR_WEIGHT_NO_CONTEXT * f64::from(c - base)
        }
        _ => 0.0,
    }
}

/// 计算单通道的对称死区搭配增量，并将该通道在候选池内的最大两两差值封顶至 `max_spread`（若提供）。
fn channel_colloc_deltas(
    bonuses: &[f32],
    deadzone: f32,
    weight: f64,
    max_spread: Option<f64>,
) -> Vec<f64> {
    if bonuses.is_empty() || !bonuses[0].is_finite() {
        return Vec::new();
    }
    let base = bonuses[0].max(0.0);
    let any_active = bonuses
        .iter()
        .any(|&b| b.is_finite() && (b.max(0.0) - base).abs() > deadzone);
    if !any_active {
        return Vec::new();
    }
    let mut deltas: Vec<f64> = bonuses
        .iter()
        .map(|&b| {
            if !b.is_finite() {
                return 0.0;
            }
            let rel = b.max(0.0) - base;
            if rel > deadzone {
                weight * f64::from(rel - deadzone)
            } else if rel < -deadzone {
                -weight * f64::from(-rel - deadzone)
            } else {
                0.0
            }
        })
        .collect();
    if let Some(cap) = max_spread {
        clamp_pairwise_spread(&mut deltas, cap);
    }
    deltas
}

/// 在 [`choose_with_user_priors`] 基础上融合 L1 解码器的相对代价与分通道语料搭配先验：
/// - 首选为模糊音纠错（`top_is_fuzzy == true`）时零保护，直接按有上文门槛（0 nat）放行精确候选；
/// - 有上文且非纠错时：
///   - 九宫格跨读音挑战者扣除超出 `0.85` 死区的 L1 代价差 × `0.55`；
///   - 直接语料证据超出 `1.10` 死区部分按 `5.60` 对称折算（通道最大两两差值 ≤ `6.5`）；
///   - 间接桥接推测超出 `1.80` 死区部分按 `2.60` 对称折算（通道最大两两差值 ≤ `6.5`）；
///   - 两通道合并后总最大两两差值 ≤ `7.0`；
/// - 无上文且非纠错时：
///   - 对总 L1 代价差施加温和线性先验 `0.70 * (l1_cost[i] - l1_cost[0])`；
///   - 直接证据单向保护 L1 首选（死区 `0.55` × `3.80`），间接桥接证据双向参与（死区 `0.55` × `3.40`），总最大两两差值 ≤ `12.0`。
/// 允许将进程内打分器的备选整句纳入前五备选的最大后验分差（nat）：
/// 既覆盖无上文 2.3 nat 保护门槛挡下的高分挑战者，也覆盖有上文/无上文下分数接近的第 2、3 名整句，
/// 防止正确整句在候选池中被打过分却因上限过窄被整条删光。
pub const LLM_RUNNER_UP_MAX_GAP: f64 = 5.5;
/// 进程内打分器最多保留的近分备选整句数量（外层候选栏再按模型分与去代词重码从中挑出至多 2 条展示，含首选共 3 条整句）
pub const LLM_BACKUP_MAX_COUNT: usize = 3;

/// 在 [`choose_with_priors_and_l1_costs`] 的完全同一后验打分向量上返回 `(冠军下标, 按后验分降序排列的近分备选下标列表)`。
#[allow(clippy::too_many_arguments)]
pub(crate) fn choose_top_backups_with_priors_and_l1_costs(
    scores: &[f64],
    priors: &[f32],
    l1_costs: &[f32],
    l1_colloc_bonuses: &[f32],
    l1_inferred_colloc_bonuses: &[f32],
    l1_reading_penalties: &[f32],
    diff_reading_from_top: &[bool],
    has_context: bool,
    top_is_fuzzy: bool,
) -> (usize, Vec<usize>) {
    if scores.is_empty() || scores.iter().any(|s| s.is_nan()) {
        return (0, Vec::new());
    }
    let usable_prior = |p: f32| if p.is_finite() && p > 0.0 { f64::from(p) } else { 0.0 };
    let apply_user_priors = |base_scores: &[f64]| -> Vec<f64> {
        if priors.len() != base_scores.len() || priors.iter().all(|p| usable_prior(*p) == 0.0) {
            base_scores.to_vec()
        } else {
            base_scores
                .iter()
                .zip(priors)
                .map(|(&s, &p)| s + USER_PRIOR_WEIGHT * usable_prior(p))
                .collect()
        }
    };
    let finish_top = |final_scores: &[f64], eff_has_context: bool| -> (usize, Vec<usize>) {
        let best = choose_by_exact_scores(final_scores, eff_has_context);
        let mut others: Vec<usize> = final_scores
            .iter()
            .enumerate()
            .filter_map(|(i, &s)| (i != best && s.is_finite()).then_some(i))
            .collect();
        others.sort_by(|&a, &b| {
            final_scores[b]
                .total_cmp(&final_scores[a])
                .then_with(|| a.cmp(&b))
        });
        let best_score = final_scores[best];
        let close: Vec<usize> = others
            .into_iter()
            .filter(|&i| {
                best_score.is_finite() && (best_score - final_scores[i]) <= LLM_RUNNER_UP_MAX_GAP
            })
            .take(LLM_BACKUP_MAX_COUNT)
            .collect();
        (best, close)
    };

    // 贝叶斯发射先验 $\log P(X \mid W)$：在所有分支前扣除极端不对称多音词次要读音的发射罚分，
    // 防止仅看汉字序列的端侧语言模型把主读音先验误算到次要读音（如 `bian'yi` → 「便宜」劫持「编译」）。
    let emitted_scores: Cow<'_, [f64]> = if l1_reading_penalties.len() == scores.len()
        && l1_reading_penalties.iter().any(|&p| p.is_finite() && p > 0.0)
    {
        Cow::Owned(
            scores
                .iter()
                .zip(l1_reading_penalties)
                .map(|(&s, &p)| {
                    if p.is_finite() && p > 0.0 {
                        s - f64::from(p)
                    } else {
                        s
                    }
                })
                .collect(),
        )
    } else {
        Cow::Borrowed(scores)
    };
    let scores = emitted_scores.as_ref();
    if top_is_fuzzy {
        let final_scores = apply_user_priors(scores);
        return finish_top(&final_scores, true);
    }
    if l1_costs.len() != scores.len() || l1_costs.is_empty() || !l1_costs[0].is_finite() {
        let final_scores = apply_user_priors(scores);
        return finish_top(&final_scores, has_context);
    }
    let base = l1_costs[0];
    let direct_slice = if l1_colloc_bonuses.len() == scores.len() {
        l1_colloc_bonuses
    } else {
        &[]
    };
    let inferred_slice = if l1_inferred_colloc_bonuses.len() == scores.len() {
        l1_inferred_colloc_bonuses
    } else {
        &[]
    };
    if has_context {
        let has_diff_reading =
            diff_reading_from_top.len() == scores.len() && diff_reading_from_top.iter().any(|&d| d);
        let direct_d = channel_colloc_deltas(
            direct_slice,
            L1_DIRECT_COLLOC_DEADZONE_WITH_CONTEXT,
            L1_DIRECT_COLLOC_WEIGHT_WITH_CONTEXT,
            Some(L1_DIRECT_COLLOC_MAX_SPREAD_WITH_CONTEXT),
        );
        let inferred_d = channel_colloc_deltas(
            inferred_slice,
            L1_INFERRED_COLLOC_DEADZONE_WITH_CONTEXT,
            L1_INFERRED_COLLOC_WEIGHT_WITH_CONTEXT,
            Some(L1_INFERRED_COLLOC_MAX_SPREAD_WITH_CONTEXT),
        );
        if !has_diff_reading && direct_d.is_empty() && inferred_d.is_empty() {
            let final_scores = apply_user_priors(scores);
            return finish_top(&final_scores, true);
        }
        let mut combined_colloc = vec![0.0f64; scores.len()];
        for i in 0..scores.len() {
            if let Some(&d) = direct_d.get(i) {
                combined_colloc[i] += d;
            }
            if let Some(&d) = inferred_d.get(i) {
                combined_colloc[i] += d;
            }
        }
        clamp_pairwise_spread(&mut combined_colloc, L1_COLLOC_MAX_SPREAD_WITH_CONTEXT);
        let adjusted: Vec<f64> = scores
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let mut adj = s + combined_colloc[i];
                if has_diff_reading && diff_reading_from_top[i] && l1_costs[i].is_finite() {
                    let excess =
                        (l1_costs[i] - base) - L1_COST_PRIOR_DEADZONE_T9_DIFF_READING_WITH_CONTEXT;
                    if excess > 0.0 {
                        adj -= L1_COST_PRIOR_WEIGHT_T9_DIFF_READING_WITH_CONTEXT
                            * f64::from(excess);
                    }
                }
                adj
            })
            .collect();
        let final_scores = apply_user_priors(&adjusted);
        return finish_top(&final_scores, true);
    }
    let direct_d: Vec<f64> = channel_colloc_deltas(
        direct_slice,
        L1_DIRECT_COLLOC_DEADZONE_NO_CONTEXT,
        L1_DIRECT_COLLOC_WEIGHT_NO_CONTEXT,
        None,
    )
    .into_iter()
    .map(|d| d.min(0.0))
    .collect();
    let inferred_d = channel_colloc_deltas(
        inferred_slice,
        L1_INFERRED_COLLOC_DEADZONE_NO_CONTEXT,
        L1_INFERRED_COLLOC_WEIGHT_NO_CONTEXT,
        None,
    );
    let mut combined_colloc = vec![0.0f64; scores.len()];
    for i in 0..scores.len() {
        if let Some(&d) = direct_d.get(i) {
            combined_colloc[i] += d;
        }
        if let Some(&d) = inferred_d.get(i) {
            combined_colloc[i] += d;
        }
    }
    clamp_pairwise_spread(&mut combined_colloc, L1_COLLOC_MAX_SPREAD_NO_CONTEXT);
    let adjusted: Vec<f64> = scores
        .iter()
        .enumerate()
        .map(|(i, &s)| s + combined_colloc[i] - no_context_cost_penalty(l1_costs, i))
        .collect();
    let final_scores = apply_user_priors(&adjusted);
    finish_top(&final_scores, false)
}

/// 端侧大模型 + 三元语言模型 + 句末 `"。"` 闭合的联合裁决：
/// - `joint[i] = llm_score[i] + 1.0 * eos_delta[i] + 0.6 * trigram_score_or_floor[i] + user_prior[i]`，
///   无上文时和第一步一样，再按 [`no_context_cost_penalty`] 减去解码器代价差；
/// - 默认保留第一步的裁决 `cur_pick`，仅当联合冠军领先它超过 [`JOINT_OVERRIDE_MARGIN`]
///   （`cur_pick` 的搭配证据更多时，按 [`JOINT_EVIDENCE_MARGIN_WEIGHT`] 加高）时才改判；
/// - 无论是否改判，近分备选整句均按 `joint[i]` 降序排列（上限 3 条），确保联合高分挑战者优先展示在前五位。
///
/// # 取值依据
///
/// 2026-12-23 换成自己量化的模型文件时一起调的。首选正确数，斜杠前后是新旧两份模型文件
/// （候选池和引导语都用现在的；「没见过」只用来核对，没有参与挑选）：
///
/// | 门槛 / 句末 / 三元 / 代价先验 / 证据 | 调参 5,600 句 | 修过 1,927 句 | `data/eval` 1,637 句 | 没见过 3,668 句 |
/// |---|---|---|---|---|
/// | 6.0 / 0.5 / 1.0 / 不扣 / 1.2（原来） | 4,215 / 4,194 | 1,835 / 1,834 | 1,599 / 1,599 | 2,836 / 2,831 |
/// | **2.0 / 1.0 / 0.6 / 0.70 / 2.7** | 4,314 / 4,304 | 1,840 / 1,837 | 1,602 / 1,602 | 2,859 / 2,867 |
/// | 门槛 3.0，其余不变 | 4,272 / 4,257 | 1,838 / 1,838 | 1,601 / 1,604 | 2,856 / 2,846 |
/// | 不扣代价先验，其余不变 | 4,350 / 4,341 | 1,833 / 1,830 | 1,594 / 1,595 | 2,867 / 2,877 |
///
/// 单项在这附近小幅变动，结果几乎不变；原来的门槛 6.0 才是明显偏高，模型看得出来的错也改不过来。
/// 证据的斜率不能小：降到 1.2 时「冲绳攻略」「公立需要住校」这类有语料依据的句子会被模型翻掉。
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_joint_trigram_eos_decision(
    scores: &[f64],
    eos_deltas: Option<&[f64]>,
    trigram_scores: &[Option<f32>],
    priors: &[f32],
    l1_costs: &[f32],
    l1_colloc_bonuses: &[f32],
    l1_inferred_colloc_bonuses: &[f32],
    l1_reading_penalties: &[f32],
    cost_prior: bool,
    cur_pick: usize,
    cur_backups: Vec<usize>,
) -> (usize, Vec<usize>) {
    let Some(eos) = eos_deltas else {
        return (cur_pick, cur_backups);
    };
    if scores.len() < 2
        || eos.len() != scores.len()
        || trigram_scores.len() != scores.len()
        || cur_pick >= scores.len()
    {
        return (cur_pick, cur_backups);
    }
    let min_tri = trigram_scores
        .iter()
        .filter_map(|t| *t)
        .filter(|v| v.is_finite())
        .fold(f32::INFINITY, f32::min);
    if !min_tri.is_finite() {
        return (cur_pick, cur_backups);
    }
    let floor = min_tri - 0.5;
    let usable_prior = |p: f32| if p.is_finite() && p > 0.0 { f64::from(p) } else { 0.0 };

    let mut joint = vec![f64::NEG_INFINITY; scores.len()];
    for i in 0..scores.len() {
        if !scores[i].is_finite() {
            continue;
        }
        let tri_opt = trigram_scores[i].filter(|v| v.is_finite());
        let tri = tri_opt.unwrap_or(floor);
        let eos_i = if eos[i].is_finite() { eos[i] } else { 0.0 };
        let prior_i = USER_PRIOR_WEIGHT * usable_prior(priors.get(i).copied().unwrap_or(0.0));
        // 贝叶斯发射先验 $\log P(X \mid W)$：端侧大模型的原始 `scores[i]` 只看汉字序列、不知用户所输拼音，
        // 无论是否落入三元束内都必须扣除 `l1_reading_penalties`（如 `bian'yi` 下「便宜」次要读音罚分），
        // 避免大模型把主读音先验（`pian'yi`）直接跨读音带入联合总分劫持「编译」。
        let read_pen_i = f64::from(l1_reading_penalties.get(i).copied().unwrap_or(0.0).max(0.0));
        joint[i] = scores[i]
            - read_pen_i
            + JOINT_EOS_WEIGHT * eos_i
            + JOINT_TRIGRAM_WEIGHT * f64::from(tri)
            + prior_i
            - if cost_prior { no_context_cost_penalty(l1_costs, i) } else { 0.0 };
    }

    let mut best_joint = cur_pick;
    for (i, &j) in joint.iter().enumerate() {
        if j > joint[best_joint] {
            best_joint = i;
        }
    }
    let ev_of = |idx: usize| -> f64 {
        let d = l1_colloc_bonuses.get(idx).copied().unwrap_or(0.0).max(0.0);
        let inf = l1_inferred_colloc_bonuses
            .get(idx)
            .copied()
            .unwrap_or(0.0)
            .max(0.0);
        f64::from((d + inf).min(JOINT_EVIDENCE_CAP))
    };
    let cur_ev_adv = (ev_of(cur_pick) - ev_of(best_joint)).max(0.0);
    let effective_margin = JOINT_OVERRIDE_MARGIN + cur_ev_adv * JOINT_EVIDENCE_MARGIN_WEIGHT;

    let final_pick = if joint[best_joint].is_finite()
        && (!joint[cur_pick].is_finite() || (joint[best_joint] - joint[cur_pick]) > effective_margin)
    {
        best_joint
    } else {
        cur_pick
    };

    let mut others: Vec<usize> = joint
        .iter()
        .enumerate()
        .filter_map(|(i, &j)| (i != final_pick && j.is_finite()).then_some(i))
        .collect();
    others.sort_by(|&a, &b| joint[b].total_cmp(&joint[a]).then_with(|| a.cmp(&b)));
    let pick_score = joint[final_pick];
    let backups: Vec<usize> = others
        .into_iter()
        .filter(|&i| !pick_score.is_finite() || (pick_score - joint[i]) <= LLM_JOINT_BACKUP_MAX_GAP)
        .take(LLM_BACKUP_MAX_COUNT)
        .collect();

    (final_pick, backups)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn choose_top2_with_priors_and_l1_costs(
    scores: &[f64],
    priors: &[f32],
    l1_costs: &[f32],
    l1_colloc_bonuses: &[f32],
    l1_inferred_colloc_bonuses: &[f32],
    l1_reading_penalties: &[f32],
    diff_reading_from_top: &[bool],
    has_context: bool,
    top_is_fuzzy: bool,
) -> (usize, Option<usize>) {
    let (best, backups) = choose_top_backups_with_priors_and_l1_costs(
        scores,
        priors,
        l1_costs,
        l1_colloc_bonuses,
        l1_inferred_colloc_bonuses,
        l1_reading_penalties,
        diff_reading_from_top,
        has_context,
        top_is_fuzzy,
    );
    (best, backups.first().copied())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn choose_with_priors_and_l1_costs(
    scores: &[f64],
    priors: &[f32],
    l1_costs: &[f32],
    l1_colloc_bonuses: &[f32],
    l1_inferred_colloc_bonuses: &[f32],
    l1_reading_penalties: &[f32],
    diff_reading_from_top: &[bool],
    has_context: bool,
    top_is_fuzzy: bool,
) -> usize {
    choose_top2_with_priors_and_l1_costs(
        scores,
        priors,
        l1_costs,
        l1_colloc_bonuses,
        l1_inferred_colloc_bonuses,
        l1_reading_penalties,
        diff_reading_from_top,
        has_context,
        top_is_fuzzy,
    )
    .0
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
    /// 与 `pool` 等长：各候选的先验（[`UserMemory::prior`]，即个人记忆强度，主动改选过的词乘
    /// [`EXPLICIT_CHOICE_PRIOR_FACTOR`]），没有记忆为 0
    pub(crate) priors: Vec<f32>,
    /// 与 `pool` 等长：各候选的 L1 解码代价（供无上文及九宫格跨读音场景融合先验，避免 0.5B 模型仅凭词频噪声推翻高置信 L1 首选）
    pub(crate) l1_costs: Vec<f32>,
    /// 与 `pool` 等长：各候选在 L1 解码路径上获得的直接语料搭配与确定性动宾/处所证据
    pub(crate) l1_colloc_bonuses: Vec<f32>,
    /// 与 `pool` 等长：各候选在 L1 解码路径上获得的间接跨词桥接推测证据（如二跳省略中心语）
    pub(crate) l1_inferred_colloc_bonuses: Vec<f32>,
    /// 与 `pool` 等长：各候选因极端不对称多音词次要读音产生的贝叶斯发射先验罚分（nat）
    pub(crate) l1_reading_penalties: Vec<f32>,
    /// 与 `pool` 等长：候选是否与 `pool[0]` 等长但拼音读音不同（九宫格跨读音候选为 `true`，全键盘精确候选恒为 `false`）
    pub(crate) diff_reading_from_top: Vec<bool>,
    /// 与 `pool` 等长：可选的三元语言模型得分（`log10` 含多音词读音先验），供与端侧大模型及句末闭合分联合重排
    pub(crate) trigram_scores: Vec<Option<f32>>,
    /// 与 `pool` 等长：标记该项是否为三元模型额外补充进候选池的新整句（基线 `cur_pick` 仅在原有候选里裁决，
    /// 补充整句只通过 `joint > cur_pick + margin` 联合门槛改判首选，绝不以合成 `l1_cost` 劫持原有 2.3/0 nat 裁决）
    pub(crate) is_trigram_supplement: Vec<bool>,
    /// 当前首选（`pool[0]`）是否为模糊音/错音纠错候选；若是，则无上文时也允许模型直接选用更通顺的精确候选（门槛降为 0）
    pub(crate) top_is_fuzzy: bool,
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
    pub(crate) priors: Vec<f32>,
    pub(crate) l1_costs: Vec<f32>,
    pub(crate) l1_colloc_bonuses: Vec<f32>,
    pub(crate) l1_inferred_colloc_bonuses: Vec<f32>,
    pub(crate) l1_reading_penalties: Vec<f32>,
    pub(crate) diff_reading_from_top: Vec<bool>,
    pub(crate) trigram_scores: Vec<Option<f32>>,
    pub(crate) is_trigram_supplement: Vec<bool>,
    pub(crate) top_is_fuzzy: bool,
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

/// 大模型仲裁缓存项：同时记录首选冠军与按模型后验分排序的近分备选整句（最多 3 条，供外层候选栏挑出 2 条展示，零额外模型调用）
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
                        priors: r.priors,
                        l1_costs: r.l1_costs,
                        l1_colloc_bonuses: r.l1_colloc_bonuses,
                        l1_inferred_colloc_bonuses: r.l1_inferred_colloc_bonuses,
                        l1_reading_penalties: r.l1_reading_penalties,
                        diff_reading_from_top: r.diff_reading_from_top,
                        trigram_scores: r.trigram_scores,
                        is_trigram_supplement: r.is_trigram_supplement,
                        top_is_fuzzy: r.top_is_fuzzy,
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
                        priors: r.priors,
                        l1_costs: r.l1_costs,
                        l1_colloc_bonuses: r.l1_colloc_bonuses,
                        l1_inferred_colloc_bonuses: r.l1_inferred_colloc_bonuses,
                        l1_reading_penalties: r.l1_reading_penalties,
                        diff_reading_from_top: r.diff_reading_from_top,
                        trigram_scores: r.trigram_scores,
                        is_trigram_supplement: r.is_trigram_supplement,
                        top_is_fuzzy: r.top_is_fuzzy,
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
        let question = !job.top_is_fuzzy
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
        let has_trigram = !question
            && job.trigram_scores.len() == job.pool.len()
            && job
                .trigram_scores
                .iter()
                .any(|t| t.is_some_and(|v| v.is_finite()));
        let result: Result<(Vec<f64>, Option<Vec<f64>>), ScoreError> = if question {
            let closed: Vec<_> = job.pool.iter().map(|s| format!("{s}？")).collect();
            scorer
                .score(&job.surrounding_context, &closed)
                .map(|s| (s, None))
        } else if has_trigram {
            scorer.score_with_eos(&job.surrounding_context, &job.pool)
        } else {
            scorer
                .score(&job.surrounding_context, &job.pool)
                .map(|s| (s, None))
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
            Ok((scores, eos_deltas))
                if !voided && scores.len() == job.pool.len() && scores_are_usable(&scores) =>
            {
                let trimmed_ctx = eff_ctx.trim();
                // 仅由指示词/系词/方式疑问词/虚副词构成的裸疑问起手（如先上屏「这是咋」「那是咋」再打 `qujian`）不含话题实词，
                // 与连打整句语义等价，不因中途按空格上屏而丢失无话题保护；
                // 含人称主语（「他怎么｜发火」「你咋｜颓废」）或实词（「他今年怎么｜收获」）时完整保留 `has_context = true`。
                let bare_question_opener = question
                    && !trimmed_ctx.is_empty()
                    && trimmed_ctx.chars().count() <= 5
                    && trimmed_ctx.chars().all(|c| {
                        matches!(
                            c,
                            '这' | '那' | '是' | '咋' | '怎' | '么' | '如' | '何' | '样'
                                | '就' | '都' | '也' | '还' | '又'
                        )
                    });
                let has_context = !trimmed_ctx.is_empty() && !bare_question_opener;
                // 基线裁决 `cur_pick` 仅在原有候选池内比较（屏蔽三元新补充的 `[三元备选]`），
                // 防止合成 `l1_cost` 在原有 0/2.3 nat 规则下提前劫持首选；随后再通过联合打分门槛 [`JOINT_OVERRIDE_MARGIN`] 统一裁决。
                let has_supplements = job.is_trigram_supplement.len() == scores.len()
                    && job.is_trigram_supplement.iter().any(|&b| b);
                let cur_scores: Cow<'_, [f64]> = if has_supplements {
                    Cow::Owned(
                        scores
                            .iter()
                            .enumerate()
                            .map(|(i, &s)| {
                                if job.is_trigram_supplement[i] {
                                    f64::NEG_INFINITY
                                } else {
                                    s
                                }
                            })
                            .collect(),
                    )
                } else {
                    Cow::Borrowed(&scores)
                };
                let (cur_pick, cur_backup_idxs) = choose_top_backups_with_priors_and_l1_costs(
                    cur_scores.as_ref(),
                    &job.priors,
                    &job.l1_costs,
                    &job.l1_colloc_bonuses,
                    &job.l1_inferred_colloc_bonuses,
                    &job.l1_reading_penalties,
                    &job.diff_reading_from_top,
                    has_context,
                    job.top_is_fuzzy,
                );
                let (pick, backup_idxs) = if has_trigram {
                    apply_joint_trigram_eos_decision(
                        &scores,
                        eos_deltas.as_deref(),
                        &job.trigram_scores,
                        &job.priors,
                        &job.l1_costs,
                        &job.l1_colloc_bonuses,
                        &job.l1_inferred_colloc_bonuses,
                        &job.l1_reading_penalties,
                        !has_context && !job.top_is_fuzzy,
                        cur_pick,
                        cur_backup_idxs,
                    )
                } else {
                    (cur_pick, cur_backup_idxs)
                };
                let backups: Vec<String> = backup_idxs
                    .into_iter()
                    .filter_map(|bi| job.pool.get(bi))
                    .filter(|t| *t != &job.pool[pick])
                    .cloned()
                    .collect();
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

    #[test]
    fn user_priors_are_added_to_the_scores_before_choosing() {
        // 没有任何记忆：与 choose_by_exact_scores 完全相同
        let scores = [-5.0, -4.0, -9.0];
        assert_eq!(choose_with_user_priors(&scores, &[0.0, 0.0, 0.0], true), 1);
        assert_eq!(choose_with_user_priors(&scores, &[], true), choose_by_exact_scores(&scores, true));
        // 模型只领先 1 nat：首选有很强的个人记忆（8 × 0.25 = 2 nat）时保持首选
        assert_eq!(choose_with_user_priors(&scores, &[8.0, 0.0, 0.0], true), 0);
        // 记忆较弱（2 × 0.25 = 0.5 nat）时模型说了算
        assert_eq!(choose_with_user_priors(&scores, &[2.0, 0.0, 0.0], true), 1);
        // 模型领先很多：再强的记忆（上限 12 → 3 nat）也挡不住
        assert_eq!(choose_with_user_priors(&[-12.0, -4.0], &[12.0, 0.0], true), 1);
        // 记忆也可以帮非首选的候选
        assert_eq!(choose_with_user_priors(&[-4.0, -5.0], &[0.0, 8.0], true), 1);
        // 两边记忆一样强：相互抵消
        assert_eq!(choose_with_user_priors(&scores, &[6.0, 6.0, 6.0], true), 1);
        // 负数或 NaN 的记忆强度当作没有
        assert_eq!(choose_with_user_priors(&scores, &[-3.0, f32::NAN, 0.0], true), 1);
        // 长度对不上：忽略记忆
        assert_eq!(choose_with_user_priors(&scores, &[12.0], true), 1);
        // 无上文时仍然要过 2.3 nat 的门槛
        assert_eq!(choose_with_user_priors(&[-5.0, -4.0], &[0.0, 1.0], false), 0);
        assert_eq!(choose_with_user_priors(&[-8.0, -4.0], &[0.0, 1.0], false), 1);
        // 分数里有 NaN：保持首选
        assert_eq!(choose_with_user_priors(&[f64::NAN, -4.0], &[0.0, 5.0], true), 0);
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
            l1_reading_penalty: 0.0,
            trigram_score: None,
        }
    }

    #[test]
    fn pool_keeps_full_input_candidates_in_order_up_to_eight() {
        let mut list = vec![cand("实验", 6, 1.0), cand("是", 3, 0.5), cand("试验", 6, 2.0)];
        for i in 0..10 {
            list.push(cand(&format!("同音{i}"), 6, 30.0 + i as f32));
        }
        let pool = select_scoring_pool(&list);
        assert_eq!(pool.len(), SCORING_POOL_MAX);
        assert_eq!(pool[0].text, "实验");
        assert_eq!(pool[1].text, "试验");
        // 代价差距再大也保留（由精确似然来判断），但只覆盖部分输入的前缀候选不进池
        assert_eq!(pool[2].text, "同音0");
        assert!(pool.iter().all(|c| c.consumed_len == 6));
    }

    #[test]
    fn pool_deduplicates_ignoring_display_spaces() {
        let list = vec![cand("AI 选词", 8, 1.0), cand("AI选词", 8, 1.5), cand("爱选词", 8, 2.0)];
        let texts: Vec<String> = select_scoring_pool(&list).into_iter().map(|c| c.text).collect();
        assert_eq!(texts, ["AI 选词", "爱选词"]);
        assert!(select_scoring_pool(&[]).is_empty());
    }

    /// 带编码的候选：`preedit` 是解码器给出的编码展示串（音节之间 `'`，词之间空格）
    fn coded(text: &str, preedit: &str, consumed_len: usize) -> Candidate {
        let mut c = cand(text, consumed_len, 1.0);
        c.preedit = preedit.to_string();
        c
    }

    fn pool_texts(list: &[Candidate]) -> Vec<String> {
        select_scoring_pool(list).into_iter().map(|c| c.text).collect()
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
        for has_context in [true, false] {
            // 非首选是 -inf：永远不选它
            assert_eq!(choose_by_exact_scores(&[-3.0, ninf], has_context), 0);
            assert_eq!(choose_by_exact_scores(&[-30.0, ninf, ninf], has_context), 0);
            // 当前首选是 -inf、别的候选有分数：换成其中最高的（无上文时差值是 +inf，同样超过 2.3 nat 的门槛）
            assert_eq!(choose_by_exact_scores(&[ninf, -3.0], has_context), 1);
            assert_eq!(choose_by_exact_scores(&[ninf, -5.0, -3.0, ninf], has_context), 2);
            // 全部是 -inf：保持首选
            assert_eq!(choose_by_exact_scores(&[ninf, ninf, ninf], has_context), 0);
            // 记忆再强也救不回 -inf 的候选，也不会让别人输给它
            assert_eq!(choose_with_user_priors(&[ninf, -3.0], &[12.0, 0.0], has_context), 1);
            assert_eq!(choose_with_user_priors(&[-3.0, ninf], &[0.0, 12.0], has_context), 0);
            assert_eq!(choose_with_user_priors(&[ninf, ninf], &[0.0, 12.0], has_context), 0);
            // 无穷大的记忆强度当作没有（否则 -inf + inf = NaN）
            assert_eq!(choose_with_user_priors(&[ninf, -3.0], &[f32::INFINITY, 0.0], has_context), 1);
            assert_eq!(choose_with_user_priors(&[-3.0, ninf], &[1.0, f32::INFINITY], has_context), 0);
        }
        // -inf 之外的候选之间照常比较
        assert_eq!(choose_by_exact_scores(&[-5.0, ninf, -4.0], true), 2);
        assert_eq!(choose_by_exact_scores(&[-5.0, ninf, -4.0], false), 0);
        assert_eq!(choose_with_user_priors(&[-5.0, ninf, -4.0], &[8.0, 0.0, 0.0], true), 0);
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
    fn exact_score_rule_is_argmax_with_context_and_guarded_without() {
        // 有上文：直接取最高分，哪怕只高一点
        assert_eq!(choose_by_exact_scores(&[-5.0, -4.9, -9.0], true), 1);
        assert_eq!(choose_by_exact_scores(&[-2.0, -4.9, -9.0], true), 0);
        // 并列时保持当前首选
        assert_eq!(choose_by_exact_scores(&[-3.0, -3.0], true), 0);
        // 无上文：须高出 2.3 nat
        assert_eq!(choose_by_exact_scores(&[-6.0, -4.0], false), 0);
        assert_eq!(choose_by_exact_scores(&[-6.0, -3.5], false), 1);
        // 异常输入保持首选
        assert_eq!(choose_by_exact_scores(&[], true), 0);
        assert_eq!(choose_by_exact_scores(&[-1.0, f64::NAN], true), 0);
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
            priors: vec![0.0, 0.0],
            l1_costs: vec![],
            l1_colloc_bonuses: vec![],
            l1_inferred_colloc_bonuses: vec![],
            l1_reading_penalties: vec![],
            diff_reading_from_top: vec![],
            trigram_scores: vec![],
            is_trigram_supplement: vec![],
            top_is_fuzzy: false,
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
                priors: vec![0.0, 0.0],
                l1_costs: vec![],
                l1_colloc_bonuses: vec![],
                l1_inferred_colloc_bonuses: vec![],
                l1_reading_penalties: vec![],
                diff_reading_from_top: vec![],
                trigram_scores: vec![],
                is_trigram_supplement: vec![],
                top_is_fuzzy: false,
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
    fn fuzzy_top_candidate_does_not_require_no_context_margin_against_exact_candidate() {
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

        // 无上文时，精确候选只比模糊纠错首选高 1.5 nat（< 2.3 nat）：
        // 若 top_is_fuzzy=true，模型仍应直接采用更通顺的精确候选；
        // 若 top_is_fuzzy=false，仍保持 2.3 nat 防抖门槛不动原首选。
        for (top_is_fuzzy, expect) in [(true, "麻烦死了"), (false, "麻烦事了")] {
            let shared = InProcessShared::new(LlmCache::default(), NotifySlot::default());
            shared.set_scorer(Some(Arc::new(FixedScorer(vec![-24.5, -23.0]))));
            let key = format!("scorer:fixed:0:\tmafansile_{top_is_fuzzy}");
            let mut dispatched = Vec::new();
            shared.lookup_or_request(
                Some(InProcessRequest {
                    cache_key: key.clone(),
                    pinyin_input: "mafansile".to_string(),
                    surrounding_context: String::new(),
                    pool: vec!["麻烦事了".to_string(), "麻烦死了".to_string()],
                    priors: vec![0.0, 0.0],
                    l1_costs: vec![],
                    l1_colloc_bonuses: vec![],
                    l1_inferred_colloc_bonuses: vec![],
                    l1_reading_penalties: vec![],
                    diff_reading_from_top: vec![],
                    trigram_scores: vec![],
                    is_trigram_supplement: vec![],
                    top_is_fuzzy,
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
            assert_eq!(picked.as_deref(), Some(expect), "top_is_fuzzy={top_is_fuzzy}");
        }
    }

    #[test]
    fn no_context_l1_cost_prior_guards_confident_l1_without_affecting_context() {
        // 无上文时：候选 1 虽在 LLM 分数上高出 3.0 nat，但 L1 代价落后 3.0（扣 0.70 * 3.0 = 2.1，净优势 0.9 < 2.3），保持 L1 首选
        assert_eq!(
            choose_with_priors_and_l1_costs(&[-22.0, -19.0], &[0.0, 0.0], &[10.0, 13.0], &[0.0, 0.0], &[0.0, 0.0], &[0.0, 0.0], &[false, false], false, false),
            0
        );
        // 无上文纯一元词频领先（colloc=[0, 0]）：无硬膝盖阻断，若 LLM 具备明确语义优势（+5.0 - 0.70*2.9 = +2.97 >= 2.3）仍可纠偏
        assert_eq!(
            choose_with_priors_and_l1_costs(&[-22.0, -17.0], &[0.0, 0.0], &[10.0, 12.9], &[0.0, 0.0], &[0.0, 0.0], &[0.0, 0.0], &[false, false], false, false),
            1
        );
        // 无上文强语料搭配领先（direct=[2.2, 0.0]，如 `去冲绳` vs `去重生`）：叠加搭配先验，阻止小模型词频误翻
        assert_eq!(
            choose_with_priors_and_l1_costs(&[-22.0, -17.0], &[0.0, 0.0], &[10.0, 11.8], &[2.2, 0.0], &[0.0, 0.0], &[0.0, 0.0], &[false, false], false, false),
            0
        );
        // 无上文时：若 L1 接近（仅差 0.4）且 LLM 优势足够（+3.0 - 0.28 = +2.72 >= 2.3），仍允许模型纠偏
        assert_eq!(
            choose_with_priors_and_l1_costs(&[-22.0, -19.0], &[0.0, 0.0], &[10.0, 10.4], &[0.0, 0.0], &[0.0, 0.0], &[0.0, 0.0], &[false, false], false, false),
            1
        );
        // 有上文且同读音（全键盘）、无强搭配优势：完全尊重语境条件似然
        assert_eq!(
            choose_with_priors_and_l1_costs(&[-22.0, -21.0], &[0.0, 0.0], &[10.0, 14.0], &[0.0, 0.0], &[0.0, 0.0], &[0.0, 0.0], &[false, false], true, false),
            1
        );
        // 有上文且强间接桥接领先（inferred=[4.74, 0.0]，如 `我看|私立好像都要住校`）：在封顶内保护首选
        assert_eq!(
            choose_with_priors_and_l1_costs(&[-50.7, -44.4], &[0.0, 0.0], &[10.0, 12.8], &[0.0, 0.0], &[4.74, 0.0], &[0.0, 0.0], &[false, false], true, false),
            0
        );
        // 有上文且两两最大搭配差值严格封顶（<= 7.0 nat）：即使某候选拿到极高单边搭配分（4.85 vs 0.0），
        // 也绝不可能推翻高置信上下文判断（如 `诺贝尔|和平奖` -0.03 vs `和平将` -9.71，差值 9.68 > 7.0）
        assert_eq!(
            choose_with_priors_and_l1_costs(&[-0.03, -9.71], &[0.0, 0.0], &[10.0, 12.2], &[0.0, 4.85], &[0.0, 0.0], &[0.0, 0.0], &[false, false], true, false),
            0
        );
        // 极端不对称多音词次要读音发射罚分（如 `bian'yi` → 「便宜」罚 5.73 nat）：
        // 即使模型按主读音「pián yi」给出 +2.2 nat 偏好，扣除发射罚分后仍保留精确主读音词「编译」
        assert_eq!(
            choose_with_priors_and_l1_costs(&[-12.56, -10.36], &[0.0, 0.0], &[10.0, 13.2], &[0.0, 0.0], &[0.0, 0.0], &[0.0, 5.73], &[false, false], true, false),
            0
        );
        // 三候选一正一负时（原始跨度 12 > 6.5），`clamp_pairwise_spread` 确保任意两候选差值严格 <= max_spread，
        // 而且只动落后太多的那一个
        let mut d = vec![0.0, 6.0, -6.0];
        clamp_pairwise_spread(&mut d, 6.5);
        assert_eq!(d, [0.0, 6.0, -0.5]);
        // 有上文且九宫格跨读音（diff_reading_from_top[1] == true）：
        // 1) L1 差值在死区 0.85 以内（如 `出发早了` vs `出发晚了`）：零惩罚，完全交由语境似然裁决
        assert_eq!(
            choose_with_priors_and_l1_costs(&[-22.0, -21.8], &[0.0, 0.0], &[20.35, 21.16], &[0.0, 0.0], &[0.0, 0.0], &[0.0, 0.0], &[false, true], true, false),
            1
        );
        // 2) 若 L1 落后 3.6（如 `当前+路径` vs `滤镜`），扣除 0.55 * (3.6 - 0.85) = 1.5125 nat，微小优势 +1.2 不足替换
        assert_eq!(
            choose_with_priors_and_l1_costs(&[-22.0, -20.8], &[0.0, 0.0], &[7.2, 10.8], &[0.0, 0.0], &[0.0, 0.0], &[0.0, 0.0], &[false, true], true, false),
            0
        );
        // 3) 若语境明确偏向跨读音候选（LLM 优势 +3.5 > 1.5125），仍正常替换
        assert_eq!(
            choose_with_priors_and_l1_costs(&[-22.0, -18.5], &[0.0, 0.0], &[7.2, 10.8], &[0.0, 0.0], &[0.0, 0.0], &[0.0, 0.0], &[false, true], true, false),
            1
        );
    }

    /// 池里多一个毫无证据的句子，不能改变真正在竞争的两句之间的证据差
    #[test]
    fn capping_evidence_keeps_the_gap_between_contenders() {
        let mut two = vec![0.0, -6.3];
        clamp_pairwise_spread(&mut two, 7.0);
        assert_eq!(two, [0.0, -6.3]);
        let mut three = vec![0.0, -6.3, -11.0];
        clamp_pairwise_spread(&mut three, 7.0);
        assert_eq!(three, [0.0, -6.3, -7.0]);
    }

    #[test]
    fn joint_trigram_eos_overrides_only_above_margin_and_ranks_backups() {
        let eos = [-4.0, -3.0, -3.0];
        let trigram = [Some(-8.0), Some(-7.5), None];
        let decide = |scores: &[f64], l1_costs: &[f32], direct: &[f32], cost_prior: bool| {
            apply_joint_trigram_eos_decision(
                scores,
                Some(&eos),
                &trigram,
                &[0.0; 3],
                l1_costs,
                direct,
                &[0.0; 3],
                &[0.0; 3],
                cost_prior,
                0,
                vec![2],
            )
        };
        // 1) 联合分差 1.8 <= 2.0：保持既有 cur_pick=0 不变，但把联合分最高的候选 1 排作第 1 备选
        let (pick, backups) = decide(&[-20.0, -19.5, -22.0], &[10.0; 3], &[0.0; 3], true);
        assert_eq!(pick, 0);
        assert_eq!(backups.first().copied(), Some(1));

        // 2) 联合分差 2.3 > 2.0：改判为候选 1，原首选 0 排作第 1 备选
        let close = [-20.0, -19.0, -22.0];
        let (pick, backups) = decide(&close, &[10.0; 3], &[0.0; 3], true);
        assert_eq!(pick, 1);
        assert_eq!(backups.first().copied(), Some(0));
        // 原首选多 1 分搭配证据，门槛升到 4.7：不改判
        assert_eq!(decide(&close, &[10.0; 3], &[1.0, 0.0, 0.0], true).0, 0);
        // 候选 1 的解码器代价高 1.0：无上文时先扣 0.70，分差剩 1.6，不改判；有上文时不看代价
        assert_eq!(decide(&close, &[10.0, 11.0, 12.0], &[0.0; 3], true).0, 0);
        assert_eq!(decide(&close, &[10.0, 11.0, 12.0], &[0.0; 3], false).0, 1);

        // 3) 缺失 eos_deltas 时原样保留既有裁决
        let (pick3, backups3) = apply_joint_trigram_eos_decision(
            &[-24.0, -10.0],
            None,
            &[Some(-9.0), Some(-5.0)],
            &[0.0, 0.0],
            &[0.0, 0.0],
            &[0.0, 0.0],
            &[0.0, 0.0],
            &[0.0, 0.0],
            true,
            0,
            vec![1],
        );
        assert_eq!((pick3, backups3), (0, vec![1]));
    }
}
