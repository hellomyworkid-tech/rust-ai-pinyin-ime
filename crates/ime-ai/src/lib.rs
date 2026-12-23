//! `ime-ai`: 双模「AI 理解选词」与异步无阻塞并发调度引擎
//!
//! 同时支持：
//! 1. **端侧极速模式（默认，`<0.15ms`）**：基于 KV-Cache 上下文状态预热 + 单次前向 N-Best 重打分 + 句内同音搭配矩阵 + 拼音 Trie 掩码约束 (`PinyinLogitsMask`)
//! 2. **本地/云端大模型模式（可选，后台异步无阻塞）**：
//!    - 本地最优解：`Qwen2.5-1.5B-Instruct` / `Qwen2.5-0.5B-Instruct`（Ollama / llama.cpp）
//!    - 主流云端大模型：**OpenAI (ChatGPT)**、**Anthropic (Claude)**、**Google (Gemini)**
//!    - **自定义云端 (Custom Cloud)**：DeepSeek、硅基流动、阿里云百炼、OpenRouter 等
//! 3. **进程内打分器 / 宿主选词器（可选，见 [`inprocess`]）**：不经过 HTTP 的大模型选词后端，
//!    供不能创建子进程的平台（iOS 键盘扩展）使用；未安装时行为与上面两种模式完全相同

pub mod inprocess;
pub mod lm_text;
pub mod local_engine;
pub mod managed_llm;
pub mod openai_client;
pub mod pinyin_mask;

pub use inprocess::{
    choose_by_exact_scores, rerank_next_words_by_scores, select_scoring_pool, CandidateScorer,
    ChooserCallback, ChooserDelivery, ChooserEvent, ChooserHandle, ChooserRequest, HostChooser,
    ScoreError, NEXT_WORD_LEN_NORM_ALPHA, SCORING_POOL_MAX, choose_with_user_priors,
    USER_PRIOR_WEIGHT, EXPLICIT_CHOICE_PRIOR_FACTOR, UserMemory, scores_are_usable,
};
pub use local_engine::{AiRerankReport, CachedContextState, OnDeviceAiEngine};
pub use managed_llm::{BuiltinModelTier, ManagedLocalLlm, MANAGED_LLM_BASE_URL, MANAGED_LLM_PORT};
pub use openai_client::{
    AiProvider, ChatCompletionRequest, LocalEndpointStatus, OpenAiCompatibleClient,
    OpenAiCompatibleConfig, ProviderProfile,
};
pub use pinyin_mask::{PinyinLogitsMask, VocabTokenEntry};

use ime_core::{AppScene, Candidate};
use inprocess::{
    CachedLlmPick, InProcessDispatch, InProcessJob, InProcessRequest, InProcessShared, LlmCache,
    NextWordJob,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

struct AsyncRerankJob {
    gen_id: u64,
    cache_key: String,
    pinyin_input: String,
    surrounding_context: String,
    scene: AppScene,
    candidates: Vec<Candidate>,
    config: OpenAiCompatibleConfig,
}

/// 投递给后台线程的任务
enum AsyncJob {
    /// HTTP 路径（本机 llama-server / 云端接口）
    Http(AsyncRerankJob),
    /// 进程内打分器
    Score(InProcessJob),
    /// 宿主选词器（`None` 表示只清理已作废的等待项）
    Choose(Option<InProcessJob>),
    /// 进程内打分器执行空闲态下一词异步重排
    ScoreNextWords(NextWordJob),
}

/// 带版本号防抖、后台异步推理与结果缓存的双模 AI 选词调度器
///
/// 关键设计：
/// Windows `WH_KEYBOARD_LL` 低级键盘钩子严禁在回调线程执行耗时网络 I/O。
/// 因此当开启本地 Ollama 或云端 ChatGPT/Claude/Gemini 时，击键线程仅做 `<0.15ms` 的端侧重排与缓存查表；
/// 未命中的大模型请求通过 `mpsc` 投递给后台常驻线程，推理完成后写入 `llm_cache` 并触发 UI 刷新回调。
pub struct DualModeAiOrchestrator {
    pub local_engine: OnDeviceAiEngine,
    pub cloud_client: OpenAiCompatibleClient,
    generation_counter: Arc<AtomicU64>,
    /// 缓存键 → [`CachedLlmPick`]（同时供进程内打分器 / 宿主选词器 / HTTP 路径共用）
    llm_cache: LlmCache,
    async_tx: mpsc::Sender<AsyncJob>,
    notify_cb: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
    /// 进程内打分器 / 宿主选词器的共享状态（两者都未安装时不参与任何流程）
    inprocess: Arc<InProcessShared>,
    /// 首选是个人记忆词（`[记忆·N次]`）时，是否连进程内打分器也不请求。
    /// 默认 `false`：打分器给的是精确分数，有上文时把记忆强度当作先验与它一起裁决
    /// （见 [`inprocess::choose_with_user_priors`]）。设为 `true` 回到「记忆一律挡住大模型」的旧行为，
    /// 评测对照用。调用方给不出首选的记忆强度（为 0）时不管这个开关，照旧挡住，见 [`Self::rerank_with_user_priors`]。
    /// HTTP 路径与宿主选词器不受这个开关影响，宿主选词器另见 `chooser_memory_policy`
    pub memory_blocks_scorer: bool,
    /// 首选是个人记忆词、又有上文时，要不要请宿主选词器裁决，见 [`ChooserMemoryPolicy`]。
    /// 默认 [`ChooserMemoryPolicy::Blocked`]（原先的行为）
    pub chooser_memory_policy: ChooserMemoryPolicy,
}

/// 首选是个人记忆词（`[记忆·N次]`）且有上文时，要不要请宿主选词器裁决。
///
/// 进程内打分器给的是精确分数，可以把记忆强度当作先验一起比较（见 [`inprocess::choose_with_user_priors`]）；
/// 宿主选词器（iOS 上是 Apple 的端侧模型）只回答「选哪一个」，没法和记忆强度相加，只能二选一：要么记忆说了算，
/// 要么模型说了算。同一串拼音在不同上文里要选不同的词（「做实验」/「立下誓言」），记忆说了算时，
/// 用户用过其中一个之后，这串拼音就再也轮不到模型；模型说了算时，用户一直只用的那个词也会被模型的错误答案换掉。
///
/// 用 `crates/ime-ffi/examples/ffi_session` 模拟：`--chooser-model` 让本地模型（Qwen2.5-0.5B）扮演只答选项的选词器，
/// `--chooser-noise 0.3` 让它答错三成（答不答错由请求本身的哈希决定，同样的请求总是同样的答案；
/// 30% 的几行是种子 0–4 五次的范围）。测试与 [`inprocess::choose_with_user_priors`] 相同：
/// 同音异境会话（`alternating_cases.tsv` 连续 4 轮，再换一批上文 `alternating_cases_b.tsv`）、
/// 习惯词（同一拼音先把一个词用空格连打 8 遍，再在各自上文里打其余的词，共 63 个）、
/// 教会的词（只算第 1 行经过主动改选的组）、反过来（教会之后，另一个词在它自己明确的上文里），
/// 另加只空格接受过的词（`habit_space_cases.tsv`：一个词在它明确的上文里被接受，再看它到了 4 个中性上文还在不在首位）。2026-11-12：
///
/// | 策略 | 答错率 | 同一批上文第 1~4 轮（共 107） | 换一批上文第 1 轮 | 习惯词之后的其余词（共 63） | 教会的词仍在首位 | 反过来仍能选对 | 只空格接受过的词，到了中性上文 |
/// |---|---|---|---|---|---|---|---|
/// | `Blocked` | 0 | 46 → 62 → 107 → 107 | 47 | 0 | 37/37 | 0/37 | 176/176 |
/// | `Contested` | 0 | 65 → 107 → 107 → 107 | 103 | 19 | 37/37 | 0/37 | 176/176 |
/// | `Always` | 0 | 106 → 107 → 107 → 107 | 103 | 62 | 10/37 | 37/37 | 107/176 |
/// | `Taught` | 0 | 106 → 107 → 107 → 107 | 103 | 62 | 37/37 | 0/37 | 145/176 |
/// | `Blocked` | 30% | 28–35 → 73–79 → 107 → 107 | 47 | 0 | 全部 | 0 | 全部 |
/// | `Contested` | 30% | 40–47 → 105–107 → 106–107 → 107 | 66–75 | 12–15 | 全部 | 0 | 全部 |
/// | `Always` | 30% | 71–76 → 105–107 → 106–107 → 107 | 66–75 | 41–45 | 约 23% | 约 68% | 42%–56% |
/// | `Taught` | 30% | 60–70 → 105–107 → 107 → 107 | 66–75 | 32–37 | 全部 | 0 | 75%–81% |
///
/// （30% 时教过的组随种子是 36–39 组。）习惯词连打 8 遍时，四种做法都没有换错过一次。但这有一部分是模拟的结果：
/// 同样的请求总给同样的答案，模拟的选词器也不看候选的顺序；只空格接受过的词没有上文相关的纠正记忆护着，
/// 每一遍其实都在问选词器。真机上 Apple 模型看到的候选顺序会随个人记忆变，不一定如此。
///
/// - `Blocked` 换一批上文时几乎完全不用模型；`Contested` 好一些，但用户只用过一个词的拼音照样不问，
///   上文明确要另一个词时，习惯词大多错、反过来全错。
/// - `Always` 让模型说了算，用户主动纠正过的词到了中性上文也保不住：答错率 0 时只剩 27%，答错三成时约 23%。
/// - `Taught` 按用户做了什么区分（和打分器的两档先验同一个道理）：空格接受养成的记忆照样交给模型，
///   主动改选过的词不让模型换掉。答错率 0 时会话和习惯词与 `Always` 相同，答错三成时比 `Always` 少对 5–13 个；
///   教会的词和 `Contested` 一样全保住。代价有两处，各要用户纠正一次：只空格接受过的词到了中性上文，
///   约五分之一会被模型换掉（纠正之后就算教过）；教过的词遇到上文明确要另一个词时不会自己换过去
///   （纠正之后这串拼音有了争议，又交给模型）。
///
/// # 真机上的 Apple 端侧模型（iPhone 16 Pro Max，iOS 27.2，2026-11-12，`platforms/ios/DeviceEval` 的 `testD`）
///
/// 第一次见到同音异境用例时 Apple 模型对 70 / 107，正好在上表「答错三成」那一档；但它对同样的请求不总给同样的答案
/// （候选顺序随个人记忆变），这一点模拟没有：
///
/// | 策略 | 同一批上文第 1~3 轮 | 换一批上文第 1~2 轮 | 习惯词之后的其余词（共 63） | 教会的词仍在首位 | 反过来仍能选对 | 只空格接受过的词，到了中性上文 |
/// |---|---|---|---|---|---|---|
/// | `Blocked` | 39 → 69 → 107 | 47 → 67 | 0 | 37/37 | 0/37 | 148/148 |
/// | `Contested` | 48 → 96 → 105 | 67 → 99 | 8 | 37/37 | 0/37 | 148/148 |
/// | `Always` | 71 → 96 → 103 | 71 → 96 | 32 | 23/37 | 23/37 | 109/148 |
/// | `Taught` | 68 → 96 → 103 | 71 → 95 | 29 | 37/37 | 0/37 | 134/148 |
///
/// `Taught` 在上文该说了算的地方比 `Contested` 多对（会话第 1 轮 +20、换一批上文第 1 轮 +4、习惯词 +21），
/// 在记忆本来就对的地方因为又去问 Apple 模型而少对（会话后几轮 2–4 条、只空格接受过的词 14 条）。
/// 各项加起来 `Taught` 658、`Always` 645、`Contested` 635、`Blocked` 541，所以 iOS 用 `Taught`。
/// 每问一次 Apple 模型要等约 450ms；答复晚到时用户可能已经按空格上屏，这一点评测没有量（评测总等到答复）。
/// 没有模拟、也没有量的：记忆随时间衰减（`Taught` 的保护在约 20 天不用之后失效）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChooserMemoryPolicy {
    /// 不请求：个人记忆说了算（原先的行为）
    #[default]
    Blocked,
    /// 只在「有争议」时请求：候选池里至少有两个词各自有近期的个人记忆
    /// （没乘主动改选倍数的记忆强度 [`UserMemory::boost`] 不低于 [`CONTESTED_MEMORY_MIN`]）
    Contested,
    /// 有上文就请求
    Always,
    /// 只挡用户教过的词：首选曾经被主动改选过（[`UserMemory::explicit`]，不随时间消失），而且它的记忆强度
    /// （[`UserMemory::boost`]：空格上屏与主动改选合计、按时间衰减、不乘倍数）不低于 [`CONTESTED_MEMORY_MIN`]，
    /// 这串拼音也没有争议（见 `Contested`）时不请求；其余有上文就请求。
    /// 与进程内打分器的两档先验同一个道理：空格上屏只说明用户不反对，上文明确时让模型改；
    /// 主动改选说明模型对这个用户选错了，不让它再换回去
    Taught,
}

/// [`ChooserMemoryPolicy::Contested`] 里「有个人记忆」的门槛，比较的是调用方给的 [`UserMemory::boost`]
/// （`UserDict::user_boost`，不乘主动改选的倍数 [`EXPLICIT_CHOICE_PRIOR_FACTOR`]——那个倍数只用在打分器的先验上）。
/// 空格上屏一次记 2.8、主动改选一次记 6.5、上限 12，按每秒 1.1e-6 指数衰减（半衰期约 7.3 天）：
/// 只空格上屏过一次的词约 11 天后低于 1.0，主动改选过一次的约 20 天，记满 12 的约 26 天。
/// 很久以前偶然用过一次的词不算，免得陈旧的记忆把模型叫醒
pub const CONTESTED_MEMORY_MIN: f32 = 1.0;

impl Default for DualModeAiOrchestrator {
    fn default() -> Self {
        Self::new(OpenAiCompatibleConfig::default())
    }
}

impl DualModeAiOrchestrator {
    pub fn new(cloud_config: OpenAiCompatibleConfig) -> Self {
        let generation_counter = Arc::new(AtomicU64::new(0));
        let llm_cache: LlmCache = Arc::new(Mutex::new(HashMap::new()));
        let notify_cb: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>> =
            Arc::new(Mutex::new(None));
        let inprocess = Arc::new(InProcessShared::new(Arc::clone(&llm_cache), Arc::clone(&notify_cb)));

        let (async_tx, rx) = mpsc::channel::<AsyncJob>();
        let gen_ref = Arc::clone(&generation_counter);
        let cache_ref = Arc::clone(&llm_cache);
        let cb_ref = Arc::clone(&notify_cb);
        let inprocess_ref = Arc::clone(&inprocess);

        std::thread::spawn(move || {
            #[cfg(target_vendor = "apple")]
            {
                // QOS_CLASS_USER_INITIATED = 0x19：确保端侧模型推理运行在性能核（P-core），避免继承默认/后台线程优先级掉进能效核
                extern "C" {
                    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
                }
                unsafe {
                    let _ = pthread_set_qos_class_self_np(0x19, 0);
                }
            }
            while let Ok(mut job) = rx.recv() {
                // 若用户在模型思考期间继续快速打字，直接跳过积压的旧拼音，只推理最新一帧
                while let Ok(newer) = rx.try_recv() {
                    job = newer;
                }
                let job = match job {
                    AsyncJob::Http(job) => job,
                    // 进程内的两种任务各自接住打分器 / 宿主回调的 panic（见 `InProcessShared`），
                    // 这条线程不会因此退出——它一旦退出，之后所有的大模型请求都会被静默丢弃
                    AsyncJob::Score(job) => {
                        inprocess_ref.run_score_job(job);
                        continue;
                    }
                    AsyncJob::Choose(job) => {
                        inprocess_ref.run_choose_job(job);
                        continue;
                    }
                    AsyncJob::ScoreNextWords(job) => {
                        inprocess_ref.run_next_words_job(job);
                        continue;
                    }
                };
                if gen_ref.load(Ordering::SeqCst) != job.gen_id {
                    continue;
                }
                let client = OpenAiCompatibleClient::new(job.config.clone());
                if let Ok(best_word) = client.query_best_candidate_http(
                    &job.pinyin_input,
                    &job.surrounding_context,
                    job.scene,
                    &job.candidates,
                ) {
                    if !best_word.is_empty() {
                        if let Ok(mut guard) = cache_ref.lock() {
                            if guard.len() > 512 {
                                guard.clear();
                            }
                            guard.insert(
                                job.cache_key,
                                CachedLlmPick {
                                    best: best_word,
                                    backups: Vec::new(),
                                    short_tag: job.config.provider.short_tag().to_string(),
                                },
                            );
                        }
                        if gen_ref.load(Ordering::SeqCst) == job.gen_id {
                            if let Ok(cb_guard) = cb_ref.lock() {
                                if let Some(cb) = cb_guard.as_ref() {
                                    cb();
                                }
                            }
                        }
                    }
                }
            }
        });

        Self {
            local_engine: OnDeviceAiEngine::new(),
            cloud_client: OpenAiCompatibleClient::new(cloud_config),
            generation_counter,
            llm_cache,
            async_tx,
            notify_cb,
            inprocess,
            memory_blocks_scorer: false,
            chooser_memory_policy: ChooserMemoryPolicy::default(),
        }
    }

    /// 安装（`Some`）或卸载（`None`）进程内打分器。
    ///
    /// 安装后，只要大模型重排处于开启状态（`cloud_client.config.enabled`），后台任务就改用打分器而不再发起
    /// HTTP 请求：候选池为 [`select_scoring_pool`]（至多 8 个覆盖整段输入的候选），按 [`choose_by_exact_scores`]
    /// 决定首选，结果同样写入缓存并触发刷新回调。更新的击键会调用 [`CandidateScorer::cancel`] 让在途的打分中途退出，
    /// 同一时刻至多有一个打分任务在执行、一个在排队。
    pub fn set_candidate_scorer(&self, scorer: Option<Arc<dyn CandidateScorer>>) {
        self.inprocess.set_scorer(scorer);
    }

    /// 安装（`Some`）或卸载（`None`）宿主选词器（Swift 一侧的系统模型或云端调用）。
    ///
    /// 只有在没有安装打分器时才会使用：调度器在后台线程上通过 [`HostChooser::callback`] 发出
    /// [`ChooserEvent::Request`]，宿主算完后调用 [`ChooserHandle::deliver`]（或
    /// [`Self::deliver_chooser_result`]）送回选中的文本。同一时刻至多有一个等待中的请求：
    /// - 用户继续输入（缓存键变化）或不再需要结果时，旧请求作废并收到 [`ChooserEvent::Cancel`]；
    /// - 超过 [`HostChooser::timeout`] 仍未答复的请求不再等，迟到的答复被丢弃：请求还登记着时返回
    ///   [`ChooserDelivery::TimedOut`]；同一输入下次重排（重新发出请求，并为旧编号补发 `Cancel`）或输入变了之后，
    ///   旧请求作废，此后的答复返回 [`ChooserDelivery::Stale`]；
    /// - 为已作废或未知编号送达的答复返回 [`ChooserDelivery::Stale`]，不产生任何效果。
    ///
    /// 调用本方法（以及在有等待中的请求时调用 [`Self::set_candidate_scorer`] 安装打分器）会作废等待中的请求，
    /// 对应的 `Cancel` 在**调用线程**上同步发给原先的选词器，而不是后台线程；回调里不得再调用会加锁的接口。
    /// 线程与先后顺序的完整约定见 [`ChooserCallback`]。
    pub fn set_host_chooser(&self, chooser: Option<HostChooser>) {
        self.inprocess.set_chooser(chooser);
    }

    /// 宿主送回选词结果用的句柄（可克隆、可跨线程）
    pub fn chooser_handle(&self) -> ChooserHandle {
        ChooserHandle { shared: Arc::clone(&self.inprocess) }
    }

    /// 等价于 `self.chooser_handle().deliver(id, choice)`
    pub fn deliver_chooser_result(&self, id: u64, choice: Option<&str>) -> ChooserDelivery {
        self.inprocess.deliver(id, choice)
    }

    /// 最新一次 [`Self::rerank`] 是否还在等进程内打分器 / 宿主选词器的结果。
    /// 结果写入缓存（随即触发刷新回调）、打分失败或被取消、宿主答复没有结果或答复不在候选池内、
    /// 请求因新的击键或 [`Self::cancel_pending_llm_work`] 作废、安装或卸载打分器（没有打分器时，安装或卸载选词器）
    /// 之后变回 `false`；宿主选词请求超过 [`HostChooser::timeout`] 仍未答复、同一输入也没有新请求排着队等着发出时
    /// 同样返回 `false`（迟到的答复只会被丢弃：请求还登记着时是 [`ChooserDelivery::TimedOut`]，已经作废时是
    /// [`ChooserDelivery::Stale`]；同一输入再次重排会重新发出请求，又变回 `true`）。
    /// HTTP 路径不参与统计，始终返回 `false`。
    pub fn inprocess_result_pending(&self) -> bool {
        self.inprocess.result_pending()
    }

    /// 空闲态下一词异步重排是否仍在等待进程内打分器返回
    pub fn inprocess_next_words_pending(&self) -> bool {
        self.inprocess.next_words_pending()
    }

    /// 空闲态复用已常驻的进程内打分器异步重排下一词候选池前 [`SCORING_POOL_MAX`] 项：
    /// 缓存命中时立即返回重排后的完整列表；未命中时派发后台任务并返回 `None`，完成后通过 `notify_cb` 唤醒 UI。
    /// 未开启 AI、未安装进程内打分器、正在组词或上文非中文结尾时立即返回 `None`。
    pub fn rerank_next_words_async(
        &self,
        surrounding_context: &str,
        candidates: &[String],
        protected_prefix: usize,
    ) -> Option<Vec<String>> {
        if !self.cloud_client.config.enabled {
            return None;
        }
        let tx = &self.async_tx;
        self.inprocess.lookup_or_request_next_words(
            surrounding_context,
            candidates,
            protected_prefix,
            &mut |d| Self::dispatch_inprocess(tx, d),
        )
    }

    /// 放弃所有尚未完成的后台大模型工作（例如输入结束、键盘收起时调用）：
    /// 版本号加一使在途的 HTTP 结果不再触发刷新，取消在途的打分，并作废等待中的宿主请求。
    /// 已经写入缓存的结果不受影响。
    pub fn cancel_pending_llm_work(&self) {
        self.next_generation();
        let tx = &self.async_tx;
        self.inprocess.lookup_or_request(None, &mut |d| Self::dispatch_inprocess(tx, d));
    }

    /// 手指按到下一个字母键上（`true`）：字母要等抬起才打出来，那时在途的打分就作废了，先停下省电。
    /// 这一下没有打出字母（`false`）就接着算。下一次重排时自动继续，不必另外传 `false`。
    /// 只影响进程内打分器。
    pub fn hold_llm_work(&self, held: bool) {
        self.inprocess.hold(held);
    }

    fn dispatch_inprocess(tx: &mpsc::Sender<AsyncJob>, dispatch: InProcessDispatch) {
        let _ = tx.send(match dispatch {
            InProcessDispatch::Score(job) => AsyncJob::Score(job),
            InProcessDispatch::Choose(job) => AsyncJob::Choose(job),
            InProcessDispatch::ScoreNextWords(job) => AsyncJob::ScoreNextWords(job),
        });
    }

    /// 把大模型选中的候选提到首位并打上 `[{来源} 优选]` 标签（候选已在首位时只打标签）
    fn promote_llm_pick(report: &mut AiRerankReport, best_word: &str, short_tag: &str) {
        if let Some(pos) = report.candidates.iter().position(|c| c.text == best_word) {
            let tag = format!("[{short_tag} 优选]");
            if pos > 0 {
                let mut picked = report.candidates.remove(pos);
                picked.ai_boosted = true;
                picked.tag = tag;
                report.candidates.insert(0, picked);
                report.top_changed = true;
                let top_text = report.candidates[0].text.clone();
                report
                    .candidates
                    .retain(|c| c.tag != "[联想补全]" || c.text.starts_with(&top_text));
            } else {
                report.candidates[0].ai_boosted = true;
                report.candidates[0].tag = tag;
            }
        }
    }

    /// 注册当后台大模型完成选词仲裁时的 UI 唤醒回调（例如向候选窗发送 `PostMessageW` 触发重绘）
    pub fn set_async_notify_callback(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut guard) = self.notify_cb.lock() {
            *guard = Some(cb);
        }
    }

    /// 递增并返回最新击键版本号（用于取消未完成的旧请求）
    pub fn next_generation(&self) -> u64 {
        self.generation_counter.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn current_generation(&self) -> u64 {
        self.generation_counter.load(Ordering::SeqCst)
    }

    /// 当用户主动选词或确认词条时，清除该拼音编码对应的旧大模型缓存，确保用户个人高频记忆立即生效。
    ///
    /// 此前投递给进程内打分器、尚未算完的任务同时作废：它们算完也不会再写缓存
    /// （否则一个刚好在清理之后算完的结果会把被清掉的条目写回去）。HTTP 路径的行为不变。
    pub fn invalidate_cache_for_pinyin(&self, pinyin_input: &str) {
        self.inprocess.invalidate_for_pinyin(pinyin_input);
    }

    /// 执行上下文感知选词重排：
    /// 1. 立即执行端侧微模型毫秒级重排（`<0.15ms`）
    /// 2. 若开启了本地 Qwen / 云端大模型，先查 `llm_cache` 是否已有该上下文+拼音的仲裁结果；
    ///    若未命中，则异步投递给后台推理线程，绝不阻塞当前击键！
    ///
    /// 不提供个人记忆：首选是个人记忆词（`[记忆·N次]`）时照旧不请求大模型，见 [`Self::rerank_with_user_priors`]
    pub fn rerank(
        &mut self,
        pinyin_input: &str,
        surrounding_context: &str,
        scene: AppScene,
        l1_candidates: Vec<Candidate>,
    ) -> AiRerankReport {
        self.rerank_with_user_priors(pinyin_input, surrounding_context, scene, l1_candidates, &|_| UserMemory::default())
    }

    /// 与 [`Self::rerank`] 相同，另外由调用方提供「某个候选文本的个人记忆」（[`UserMemory`]：
    /// `UserDict::user_boost` 的记忆强度，以及这个词有没有主动改选过）。首选是个人记忆词、又有上文时：
    /// - 装了进程内打分器：个人记忆不再直接挡住大模型，而是以 [`UserMemory::prior`]（主动改选过的词乘
    ///   [`EXPLICIT_CHOICE_PRIOR_FACTOR`]）作为先验与模型分数一起裁决（`memory_blocks_scorer` 关掉这个例外）；
    /// - 只有宿主选词器：按 [`ChooserMemoryPolicy`] 决定问不问，`Contested` 数的是没乘倍数的
    ///   [`UserMemory::boost`] 不低于 [`CONTESTED_MEMORY_MIN`] 的候选；
    /// - 首选的记忆强度在这里是 0（调用方没有提供，或者首选的记忆来自调用方查不到的记录）：既没有先验可用，
    ///   也数不出争议，照旧挡住大模型（与原先的做法相同）。
    pub fn rerank_with_user_priors(
        &mut self,
        pinyin_input: &str,
        surrounding_context: &str,
        scene: AppScene,
        l1_candidates: Vec<Candidate>,
        user_memory: &dyn Fn(&str) -> UserMemory,
    ) -> AiRerankReport {
        let gen_id = self.next_generation();
        let surrounding_context = lm_text::effective_lm_context(surrounding_context);
        let mut report = self
            .local_engine
            .rerank_candidates(surrounding_context, scene, l1_candidates);

        // 若首选已经是用户个人记忆词（`[记忆·X次]`），始终尊重用户个人词频记忆，不让大模型覆盖
        let top_is_user_memory = report
            .candidates
            .first()
            .is_some_and(|c| c.tag.starts_with("[记忆"));
        // 若输入仅为单音节单字（如单独敲 `lan`、`qiu`、`tuo`），严格保持常用汉字字频排序，不调用异步大模型把生僻字置顶
        let is_single_char_lookup = report
            .candidates
            .first()
            .is_some_and(|c| c.text.chars().count() <= 1 && !c.text.is_ascii());
        let has_context = !surrounding_context.trim().is_empty();
        let has_lexical_context = surrounding_context.chars().any(char::is_alphabetic);
        let is_chooser = self.inprocess.chooser_is_active();
        let top_is_fuzzy_l1 = report.candidates.first().is_some_and(|c| {
            c.tag.starts_with("[纠错") || c.tag.starts_with("[错音·近义")
        });
        let top_seg_cnt = report.candidates.first().map_or(0, |c| c.segments.len());
        let top_char_cnt = report
            .candidates
            .first()
            .map_or(0, |c| c.text.chars().count());
        let has_context_or_clause = if is_chooser {
            // 宿主选词器（如 iOS 端侧引导生成模型）只返回贪心选项、无对数似然差值门槛（margin = 0）：
            // 1) 仅含列表序号或左引号的上文（如 `"1. "`、`"“`）无实质语义上下文，按无上文处理；
            // 2) 无实质上文时，单段整词或短双段词组（如 `shayexing` -> `啥+也行`、`luodijigui` -> `落地+机柜`）
            //    已由 L1 词频与统计二元语法精确消歧，仅在首选为纠错项或构成长句（>= 12 字母且 >= 3 段或 >= 5 字）时请求选词器。
            has_lexical_context
                || top_is_fuzzy_l1
                || (pinyin_input.len() >= 12 && (top_seg_cnt >= 3 || top_char_cnt >= 5))
        } else {
            has_context || pinyin_input.len() > 8
        };

        // 个人记忆首选默认不让大模型覆盖。例外（都要求有上文，且调用方给得出首选的记忆强度）：
        // - 进程内打分器给的是精确分数，把记忆强度当先验一起裁决（`memory_blocks_scorer` 关掉这个例外）；
        // - 宿主选词器按 `chooser_memory_policy` 决定。
        // `[记忆·上文]` 是用户在同样上文下的主动改选，任何情况下都不让大模型改动
        let top_is_context_choice = report
            .candidates
            .first()
            .is_some_and(|c| c.tag.starts_with("[记忆·上文"));
        // 首选带着个人记忆标签，调用方给的记忆强度却是 0：旧入口 `rerank` 不提供记忆，或者这条记忆来自调用方
        // 查不到的记录。这时先验是 0、也数不出争议，放行就等于让模型无视用户的记忆，所以照旧挡住
        let top_memory_unseen = || {
            report
                .candidates
                .first()
                .is_some_and(|c| user_memory(&c.text).prior() == 0.0)
        };
        let memory_blocks_llm = if top_is_context_choice {
            true
        } else if !top_is_user_memory {
            false
        } else if !has_context {
            true
        } else if self.inprocess.has_scorer() {
            self.memory_blocks_scorer || top_memory_unseen()
        } else if self.inprocess.chooser_is_active() {
            // 比较的是记忆强度本身（不乘主动改选的倍数），门槛的含义见 `CONTESTED_MEMORY_MIN`
            let recent = |memory: UserMemory| memory.boost.is_finite() && memory.boost >= CONTESTED_MEMORY_MIN;
            let contested = || {
                select_scoring_pool(&report.candidates)
                    .iter()
                    .filter(|c| recent(user_memory(&c.text)))
                    .count()
                    >= 2
            };
            top_memory_unseen()
                || match self.chooser_memory_policy {
                    ChooserMemoryPolicy::Blocked => true,
                    ChooserMemoryPolicy::Always => false,
                    ChooserMemoryPolicy::Contested => !contested(),
                    ChooserMemoryPolicy::Taught => {
                        let top_taught = report.candidates.first().is_some_and(|c| {
                            let memory = user_memory(&c.text);
                            memory.explicit && recent(memory)
                        });
                        top_taught && !contested()
                    }
                }
        } else {
            true
        };
        let llm_wanted = self.cloud_client.config.enabled
            && !memory_blocks_llm
            && !is_single_char_lookup
            && has_context_or_clause
            && pinyin_input.len() >= 2
            && report.candidates.len() >= 2;

        let mut llm_backups: Vec<String> = Vec::new();
        if let Some(cache_prefix) = self.inprocess.active_cache_prefix() {
            // 已安装进程内打分器 / 宿主选词器：不走 HTTP。
            // 即使本次击键不需要大模型结果也要走一遍，上一次击键留下的在途工作才会被取消。
            let mut request = None;
            let mut pool = Vec::new();
            if llm_wanted {
                pool = select_scoring_pool(&report.candidates);
                // 无实质上文且 L1 首选为非纠错多段承接分句（首段为单字纯连词，如「并+编译+好」）时，
                // 引导语（[`LM_SCORE_PROMPT_PREFIX`]）后面直接接孤立的承接连词，天然吃亏好几 nat（句首位置偏置，BOS bias），
                // 导致无语境下生造名词块（如 `病变一号`、`病痛不好`）误胜；
                // 此时仅保留同句首连词候选参与模型消歧（如 `并编译好` vs `并变异好`、`并配置好` vs `并配制好`，公共前缀 `：并` 被自动剥离，零 BOS 偏置）。
                // 不对 `再/已` 收窄：`在/再`、`已/一/以` 属于真实同音歧义，必须留给模型裁决。
                if !has_lexical_context && !top_is_fuzzy_l1 {
                    let leading_continuation: Option<String> = pool.first().and_then(|c| {
                        (c.segments.len() >= 2)
                            .then(|| c.segments.first().map(|s| s.as_str()))
                            .flatten()
                            .filter(|s| matches!(*s, "并" | "且" | "而" | "但" | "却"))
                            .map(|s| s.to_string())
                    });
                    if let Some(lead) = leading_continuation {
                        pool.retain(|c| c.text.starts_with(&lead));
                    }
                }
                if is_chooser {
                    if !has_lexical_context && !top_is_fuzzy_l1 {
                        if let Some(best_cost) = pool.first().map(|c| c.l1_cost) {
                            let mut idx = 0usize;
                            pool.retain(|c| {
                                let keep = idx == 0 || c.l1_cost <= best_cost + 3.8;
                                idx += 1;
                                keep
                            });
                        }
                    }
                    pool.truncate(8);
                }
                if pool.len() >= 2 {
                    let pool_texts: Vec<String> = pool.iter().map(|c| c.text.clone()).collect();
                    // 候选池的指纹也是键的一部分：同一上文 + 拼音下，池会随固定分段（选了前缀候选、再撤销）而变，
                    // 为另一个池算出的结果不算命中，在途的旧池任务也要让位。
                    // 指纹放在制表符之前，`invalidate_cache_for_pinyin` 按「\t拼音」后缀清理时照样匹配
                    let pool_hash = inprocess::pool_fingerprint(&pool_texts);
                    let top_is_fuzzy = pool.first().is_some_and(|c| {
                        c.tag.starts_with("[纠错") || c.tag.starts_with("[错音·近义")
                    });
                    let max_len = pool.first().map(|c| c.consumed_len).unwrap_or(0);
                    let input_letter_len = pool
                        .first()
                        .filter(|c| !c.segment_spans.is_empty())
                        .map(|c| {
                            c.segment_spans
                                .iter()
                                .map(|s| s.end.saturating_sub(s.start))
                                .sum()
                        })
                        .unwrap_or(max_len);
                    let top_letters = pool
                        .first()
                        .map(|c| inprocess::code_letters_normalized(&c.preedit))
                        .unwrap_or_default();
                    let diff_reading_from_top: Vec<bool> =
                        if top_is_fuzzy || top_letters.is_empty() || top_letters.len() != input_letter_len {
                            vec![false; pool.len()]
                        } else {
                            pool.iter()
                                .enumerate()
                                .map(|(i, c)| {
                                    if i == 0 {
                                        false
                                    } else {
                                        let letters = inprocess::code_letters_normalized(&c.preedit);
                                        letters.len() == input_letter_len && letters != top_letters
                                    }
                                })
                                .collect()
                        };
                    request = Some(InProcessRequest {
                        cache_key: format!("{cache_prefix}:{pool_hash:016x}:{surrounding_context}\t{pinyin_input}"),
                        pinyin_input: pinyin_input.to_string(),
                        surrounding_context: surrounding_context.to_string(),
                        priors: pool.iter().map(|c| user_memory(&c.text).prior()).collect(),
                        l1_costs: pool.iter().map(|c| c.l1_cost).collect(),
                        l1_colloc_bonuses: pool.iter().map(|c| c.l1_colloc_bonus).collect(),
                        l1_inferred_colloc_bonuses: pool
                            .iter()
                            .map(|c| c.l1_inferred_colloc_bonus)
                            .collect(),
                        l1_reading_penalties: pool.iter().map(|c| c.l1_reading_penalty).collect(),
                        diff_reading_from_top,
                        trigram_scores: pool.iter().map(|c| c.trigram_score).collect(),
                        is_trigram_supplement: pool
                            .iter()
                            .enumerate()
                            .map(|(i, c)| i >= 8 || c.tag == "[三元备选]")
                            .collect(),
                        top_is_fuzzy,
                        pool: pool_texts,
                    });
                }
            }
            let tx = &self.async_tx;
            let cached_hit = self
                .inprocess
                .lookup_or_request(request, &mut |d| Self::dispatch_inprocess(tx, d));
            if let Some(hit) = cached_hit {
                // 与 HTTP 路径相同：缓存词必须仍在本次的候选池内才采纳（键里已有候选池指纹，这里是第二道保险）
                if pool.iter().any(|c| c.text == hit.best) {
                    Self::promote_llm_pick(&mut report, &hit.best, &hit.short_tag);
                    for bk in hit.backups {
                        if bk != hit.best && pool.iter().any(|c| c.text == bk) {
                            llm_backups.push(bk);
                        }
                    }
                }
            }
        } else if llm_wanted {
            let plausible = OpenAiCompatibleClient::filter_plausible_candidates(&report.candidates);
            if plausible.len() >= 2 {
                let cache_key = format!(
                    "{}:{}:{}\t{}",
                    self.cloud_client.config.provider.key_id(),
                    self.cloud_client.config.model,
                    surrounding_context,
                    pinyin_input
                );

                let cached_hit = self
                    .llm_cache
                    .lock()
                    .ok()
                    .and_then(|g| g.get(&cache_key).cloned());

                if let Some(hit) = cached_hit {
                    // 仅当缓存词属于合理候选池时才采纳，防止历史脏缓存把生造拼凑词置顶
                    let is_plausible_pick = plausible.iter().any(|c| c.text == hit.best);
                    if is_plausible_pick {
                        Self::promote_llm_pick(&mut report, &hit.best, &hit.short_tag);
                    }
                } else {
                    // 异步投递给后台线程推理（仅传递过滤后的合理候选池）
                    let _ = self.async_tx.send(AsyncJob::Http(AsyncRerankJob {
                        gen_id,
                        cache_key,
                        pinyin_input: pinyin_input.to_string(),
                        surrounding_context: surrounding_context.to_string(),
                        scene,
                        candidates: plausible,
                        config: self.cloud_client.config.clone(),
                    }));
                }
            }
        }

        // 若 AI / 大模型推翻了 L1 首选整句（如将「尾部偶尔不是」逆转为「胃部偶尔不适」），
        // 同步刷新对应的递进前缀词（如补入「胃部偶尔」并将首段词「胃部」排到同长度前缀词最前），
        // 避免首选已是「胃部…」但第 3~4 项前缀仍是旧首选留下的「尾部偶尔 / 尾部」。
        if report.top_changed && report.candidates.len() > 1 {
            Self::sync_promoted_prefixes(&mut report.candidates);
        }

        // 在完成端侧 AI 与大模型候选池提取后，剔除未入选的 `[整句备选]`，
        // 同时保留最多 **2 条** 高置信备选整句（含首选共 3 条整句，按大模型分 / 规则分排序展示在候选栏前五位）：
        // - 解决审计 4.3「开本地模型后正确整句（如 `daluzaishou` → 大陆在售）已进候选池却从候选栏消失」的问题；
        // - 优先跳过仅「他/她/它」单字代词差异的重复项，把宝贵的整句槽位留给真正不同的实词整句。
        if report.candidates.len() > 1 {
            const MAX_BACKUP_FULL_SENTENCES: usize = 2;
            let top_text = report.candidates[0].text.clone();
            let top_len = report.candidates[0].consumed_len;

            let mut chosen_texts: Vec<String> = vec![top_text.clone()];
            let mut existing_visible_backups = 0usize;
            for c in report.candidates.iter().take(5).skip(1) {
                if !matches!(c.tag.as_str(), "[整句备选]" | "[三元备选]" | "[重码整句]")
                    && c.consumed_len == top_len
                    && !c.text.is_ascii()
                    && !c.tag.starts_with("[纠错")
                    && !chosen_texts.contains(&c.text)
                {
                    chosen_texts.push(c.text.clone());
                    existing_visible_backups += 1;
                }
            }

            let mut backup_cands: Vec<(Candidate, bool)> = Vec::new();
            let mut deferred_pronoun_cands: Vec<(Candidate, bool)> = Vec::new();
            let needed = MAX_BACKUP_FULL_SENTENCES.saturating_sub(existing_visible_backups);

            if needed > 0 {
                // 优先按大模型后验分顺序挑取备选整句
                for bk_text in &llm_backups {
                    if backup_cands.len() >= needed {
                        break;
                    }
                    if chosen_texts.contains(bk_text) {
                        continue;
                    }
                    if let Some(cand) = Self::pick_llm_runner_up_backup(&report.candidates, Some(bk_text)) {
                        if Self::is_pronoun_only_clone(&top_text, &cand.text) {
                            deferred_pronoun_cands.push((cand, true));
                        } else {
                            chosen_texts.push(cand.text.clone());
                            backup_cands.push((cand, true));
                        }
                    }
                }
                // 其次补充「同前缀末词对比」高置信 `[整句备选]`（如 手机里吗 vs 手机立马、他怎么发火 vs 他怎么发货）
                if backup_cands.len() < needed {
                    for cand in Self::pick_tail_contrast_backups(&report.candidates, needed - backup_cands.len(), &chosen_texts) {
                        if Self::is_pronoun_only_clone(&top_text, &cand.text) {
                            deferred_pronoun_cands.push((cand, true));
                        } else {
                            chosen_texts.push(cand.text.clone());
                            backup_cands.push((cand, true));
                        }
                    }
                }
                // 若仍不足，再按 L1 代价/三元分补足高置信 `[整句备选]`（无模型或 LLM 备选不足时同样保留第 2、3 名整句）
                if backup_cands.len() < needed {
                    for cand in Self::pick_l1_full_sentence_backups(&report.candidates, needed - backup_cands.len(), &chosen_texts) {
                        if Self::is_pronoun_only_clone(&top_text, &cand.text) {
                            deferred_pronoun_cands.push((cand, false));
                        } else {
                            chosen_texts.push(cand.text.clone());
                            backup_cands.push((cand, false));
                        }
                    }
                }
                // 若非代词备选不足，才用被延后的代词亚军补位
                for (cand, is_priority) in deferred_pronoun_cands {
                    if backup_cands.len() >= needed {
                        break;
                    }
                    if !chosen_texts.contains(&cand.text) {
                        chosen_texts.push(cand.text.clone());
                        backup_cands.push((cand, is_priority));
                    }
                }
            }

            let mut idx = 0usize;
            report.candidates.retain(|c| {
                let is_first = idx == 0;
                idx += 1;
                is_first || !matches!(c.tag.as_str(), "[整句备选]" | "[三元备选]")
            });

            // 将保留下来的备选整句依次插入前 5 位（大模型优选与同前缀末词对比稳放下标 ≤ 3, 4；
            // 纯 L1/三元通用兜底不挤掉长句第 4 位的高频多字前缀词）
            let mut inserted = 0usize;
            for (mut alt, is_priority) in backup_cands {
                let already_in_top5 = report
                    .candidates
                    .iter()
                    .take(5)
                    .any(|c| c.text == alt.text);
                if already_in_top5 {
                    continue;
                }
                if let Some(existing_pos) =
                    report.candidates.iter().position(|c| c.text == alt.text)
                {
                    alt = report.candidates.remove(existing_pos);
                }
                if matches!(alt.tag.as_str(), "[整句备选]" | "[三元备选]") {
                    alt.tag = "[整句]".to_string();
                }
                let first_single_or_fuzzy = report
                    .candidates
                    .iter()
                    .enumerate()
                    .skip(1)
                    .find(|(_, c)| {
                        (c.consumed_len < alt.consumed_len
                            && !c.text.is_ascii()
                            && c.text.chars().count() == 1)
                            || c.tag.starts_with("[纠错")
                    })
                    .map(|(i, _)| i)
                    .unwrap_or(report.candidates.len());
                let max_slot = (3 + inserted).min(4);
                let insert_at = if is_priority {
                    first_single_or_fuzzy
                        .min(max_slot)
                        .min(report.candidates.len())
                } else {
                    first_single_or_fuzzy
                        .min(if inserted == 0 { 4 } else { 5 })
                        .min(report.candidates.len())
                };
                report.candidates.insert(insert_at, alt);
                inserted += 1;
            }
        }

        report
    }

    /// 当 AI 置顶了新的多段整句时，确保其递进前缀（前 N-1 段）与首段词排在旧首选同跨度前缀之前
    fn sync_promoted_prefixes(candidates: &mut Vec<Candidate>) {
        let Some(top) = candidates.first().cloned() else {
            return;
        };
        if top.text.is_ascii()
            || top.segment_spans.len() < 2
            || top.segment_spans.first().map_or(true, |s| s.start != 0)
        {
            return;
        }
        let max_len = top.consumed_len;
        // 若当前已有锁定的句首分段（`[前缀选词]` 起点 `> 0`），保持剩余分段候选原样，不回插已锁定的句首前缀
        if candidates.iter().any(|c| {
            c.consumed_len < max_len
                && c.tag == "[前缀选词]"
                && c.segment_spans.first().is_some_and(|s| s.start > 0)
        }) {
            return;
        }

        // 1) 若首选 >= 3 段（如 `胃部 + 偶尔 + 不适`），补齐前 N-1 段递进前缀（如 `胃部偶尔`）
        if top.segment_spans.len() >= 3 {
            let k = top.segment_spans.len() - 1;
            let slice_segs = top.segment_spans[..k].to_vec();
            let prog_end = slice_segs.last().map_or(0, |s| s.end);
            if prog_end > 0 && prog_end < max_len {
                let mut prog_text = String::new();
                let mut prev_ascii: Option<bool> = None;
                for sp in &slice_segs {
                    let cur_ascii = sp.text.is_ascii();
                    if let Some(pa) = prev_ascii {
                        if pa != cur_ascii || (pa && cur_ascii) {
                            prog_text.push(' ');
                        }
                    }
                    prog_text.push_str(&sp.text);
                    prev_ascii = Some(cur_ascii);
                }
                if !prog_text.is_empty() {
                    if let Some(existing_pos) = candidates.iter().position(|c| c.text == prog_text) {
                        if let Some(first_prefix_pos) = candidates
                            .iter()
                            .position(|c| c.consumed_len < max_len && c.tag == "[前缀选词]")
                        {
                            if existing_pos > first_prefix_pos {
                                let item = candidates.remove(existing_pos);
                                candidates.insert(first_prefix_pos, item);
                            }
                        }
                    } else if let Some(first_prefix_pos) = candidates
                        .iter()
                        .position(|c| c.consumed_len < max_len && c.tag == "[前缀选词]")
                    {
                        let prog_syls: Vec<_> = top
                            .syllable_spans
                            .iter()
                            .filter(|s| s.end <= prog_end)
                            .cloned()
                            .collect();
                        let prog_preedit = prog_syls
                            .iter()
                            .map(|s| s.code_key.as_str())
                            .collect::<Vec<_>>()
                            .join("'");
                        candidates.insert(
                            first_prefix_pos,
                            Candidate {
                                text: prog_text,
                                preedit: prog_preedit,
                                consumed_len: prog_end,
                                l1_cost: top.l1_cost + 0.3,
                                final_score: candidates[first_prefix_pos].final_score + 0.005,
                                ai_boosted: false,
                                tag: "[前缀选词]".to_string(),
                                pronunciation_hint: None,
                                segments: slice_segs.iter().map(|s| s.text.clone()).collect(),
                                segment_spans: slice_segs,
                                syllable_spans: prog_syls,
                                l1_colloc_bonus: 0.0,
                                l1_inferred_colloc_bonus: 0.0,
                                l1_reading_penalty: 0.0,
                                trigram_score: None,
                            },
                        );
                    }
                }
            }
        }

        // 2) 将首选的首段多字词（如 `胃部`）提到同跨度 `[前缀选词]`（如 `尾部`）之前
        let first_seg = &top.segment_spans[0];
        if first_seg.end > 0 && first_seg.end < max_len && first_seg.text.chars().count() >= 2 {
            if let Some(seg_pos) = candidates.iter().position(|c| {
                c.consumed_len == first_seg.end && c.text == first_seg.text && c.tag == "[前缀选词]"
            }) {
                if let Some(first_same_len_pos) = candidates.iter().position(|c| {
                    c.consumed_len == first_seg.end && c.tag == "[前缀选词]"
                }) {
                    if seg_pos > first_same_len_pos {
                        let item = candidates.remove(seg_pos);
                        candidates.insert(first_same_len_pos, item);
                    }
                }
            }
        }
    }

    fn is_pronoun_only_clone(top: &str, other: &str) -> bool {
        let mut t_iter = top.chars();
        let mut r_iter = other.chars();
        let mut diff_count = 0usize;
        loop {
            match (t_iter.next(), r_iter.next()) {
                (Some(a), Some(b)) => {
                    if a != b {
                        diff_count += 1;
                        if !(matches!(a, '他' | '她' | '它') && matches!(b, '他' | '她' | '它')) {
                            return false;
                        }
                    }
                }
                (None, None) => return diff_count > 0,
                _ => return false,
            }
        }
    }

    fn has_locked_prefix(candidates: &[Candidate], top_len: usize) -> bool {
        candidates.iter().any(|c| {
            c.consumed_len < top_len
                && c.tag == "[前缀选词]"
                && c.segment_spans.first().is_some_and(|s| s.start > 0)
        })
    }

    /// 从已打分候选列表中提取端侧大模型选出的近分备选整句（跳过已锁定句首前缀、纯英文及纠错项）
    fn pick_llm_runner_up_backup(
        candidates: &[Candidate],
        runner_up_text: Option<&str>,
    ) -> Option<Candidate> {
        let ru_text = runner_up_text?;
        let top = candidates.first()?;
        if top.consumed_len < 4 || top.text.is_ascii() || ru_text == top.text {
            return None;
        }
        if Self::has_locked_prefix(candidates, top.consumed_len) {
            return None;
        }
        candidates
            .iter()
            .skip(1)
            .find(|c| {
                c.text == ru_text
                    && c.consumed_len == top.consumed_len
                    && !c.text.is_ascii()
                    && !c.tag.starts_with("[纠错")
            })
            .cloned()
    }

    /// 挑选至多 `limit` 条「前半句与当前首选完全相同、仅末尾中文词同音不同」的高置信 `[整句备选]`
    fn pick_tail_contrast_backups(
        candidates: &[Candidate],
        limit: usize,
        exclude: &[String],
    ) -> Vec<Candidate> {
        if limit == 0 {
            return Vec::new();
        }
        let Some(top) = candidates.first() else {
            return Vec::new();
        };
        if top.consumed_len < 4 || top.text.is_ascii() || top.tag.starts_with("[纠错") {
            return Vec::new();
        }
        if Self::has_locked_prefix(candidates, top.consumed_len) {
            return Vec::new();
        }
        let ref_l1_cost = candidates
            .iter()
            .filter(|c| c.consumed_len == top.consumed_len && !c.tag.starts_with("[纠错"))
            .map(|c| c.l1_cost)
            .fold(top.l1_cost, f32::min);

        let matches_tail_contrast = |c: &Candidate| -> bool {
            if c.consumed_len != top.consumed_len || c.text.is_ascii() || c.text == top.text {
                return false;
            }
            if !top.syllable_spans.is_empty() && c.syllable_spans.len() != top.syllable_spans.len() {
                return false;
            }
            if c.segment_spans.len() < 2 {
                return false;
            }
            let Some(last_seg) = c.segment_spans.last() else {
                return false;
            };
            if last_seg.end != top.consumed_len || last_seg.text.is_ascii() {
                return false;
            }
            let last_code_letters = last_seg.code_key.bytes().filter(|&b| b != b'\'').count();
            if last_code_letters != last_seg.end.saturating_sub(last_seg.start) {
                return false;
            }
            let Some(prefix) = c.text.strip_suffix(last_seg.text.as_str()) else {
                return false;
            };
            if prefix.chars().count() < 2 || !top.text.starts_with(prefix) {
                return false;
            }
            let top_tail = &top.text[prefix.len()..];
            let last_chars = last_seg.text.chars().count();
            let top_tail_chars = top_tail.chars().count();
            top_tail != last_seg.text
                && ((last_chars >= 2 && top_tail_chars >= 2)
                    || (last_chars == 1 && top_tail_chars == 1 && c.l1_cost <= ref_l1_cost + 2.5))
        };

        let mut matched: Vec<Candidate> = candidates
            .iter()
            .skip(1)
            .filter(|c| {
                matches!(c.tag.as_str(), "[整句备选]" | "[三元备选]" | "[重码整句]")
                    && c.l1_cost <= ref_l1_cost + 4.8
                    && !exclude.contains(&c.text)
                    && matches_tail_contrast(c)
            })
            .cloned()
            .collect();
        matched.sort_by(|a, b| a.l1_cost.total_cmp(&b.l1_cost));
        matched.truncate(limit);
        matched
    }

    /// 当大模型未启用或返回备选不足时，按 L1 代价补足高置信 `[整句备选]`，防止正确整句在候选栏中完全消失
    fn pick_l1_full_sentence_backups(
        candidates: &[Candidate],
        limit: usize,
        exclude: &[String],
    ) -> Vec<Candidate> {
        if limit == 0 {
            return Vec::new();
        }
        let Some(top) = candidates.first() else {
            return Vec::new();
        };
        if top.consumed_len < 4 || top.text.is_ascii() || top.tag.starts_with("[纠错") {
            return Vec::new();
        }
        if Self::has_locked_prefix(candidates, top.consumed_len) {
            return Vec::new();
        }
        let ref_l1_cost = candidates
            .iter()
            .filter(|c| c.consumed_len == top.consumed_len && !c.tag.starts_with("[纠错"))
            .map(|c| c.l1_cost)
            .fold(top.l1_cost, f32::min);
        let best_tri = candidates
            .iter()
            .filter(|c| c.consumed_len == top.consumed_len && !c.tag.starts_with("[纠错"))
            .filter_map(|c| c.trigram_score)
            .filter(|s| s.is_finite())
            .fold(f32::NEG_INFINITY, f32::max);
        let has_tri = best_tri.is_finite();
        let mut matched: Vec<Candidate> = candidates
            .iter()
            .skip(1)
            .filter(|c| {
                if !matches!(c.tag.as_str(), "[整句备选]" | "[三元备选]" | "[重码整句]")
                    || c.consumed_len != top.consumed_len
                    || c.text.is_ascii()
                    || c.tag.starts_with("[纠错")
                    || exclude.contains(&c.text)
                {
                    return false;
                }
                let l1_close = c.l1_cost <= ref_l1_cost + 2.5;
                let tri_close = has_tri
                    && c.trigram_score
                        .is_some_and(|ts| ts.is_finite() && ts >= best_tri - 3.0);
                l1_close || tri_close
            })
            .cloned()
            .collect();
        if has_tri {
            matched.sort_by(|a, b| {
                b.trigram_score
                    .unwrap_or(f32::NEG_INFINITY)
                    .total_cmp(&a.trigram_score.unwrap_or(f32::NEG_INFINITY))
                    .then_with(|| a.l1_cost.total_cmp(&b.l1_cost))
            });
        } else {
            matched.sort_by(|a, b| a.l1_cost.total_cmp(&b.l1_cost));
        }
        matched.truncate(limit);
        matched
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_core::ImeCoreEngine;
    use ime_lexicon::CompiledLexicon;
    use std::path::PathBuf;

    #[test]
    fn test_ai_contextual_disambiguation() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let core = ImeCoreEngine::new(lexicon);
        let mut ai = DualModeAiOrchestrator::default();

        // 场景1：微积分语境下输入 "jishu" -> AI 应将 "级数" 排在第一位
        let l1_math = core.decode("jishu", AppScene::Academic, "这道微积分题需要展开成傅里叶");
        let l2_math = ai.rerank(
            "jishu",
            "这道微积分题需要展开成傅里叶",
            AppScene::Academic,
            l1_math.candidates,
        );
        assert_eq!(l2_math.candidates[0].text, "级数");

        // 场景2：软件工程语境下输入 "jishu" -> AI 应将 "技术" 排在第一位
        let l1_code = core.decode("jishu", AppScene::CodeEditor, "我们团队正在攻关核心计算机");
        let l2_code = ai.rerank(
            "jishu",
            "我们团队正在攻关核心计算机",
            AppScene::CodeEditor,
            l1_code.candidates,
        );
        assert_eq!(l2_code.candidates[0].text, "技术");

        // 场景3：释怀语境 vs 喜剧语境下输入 "buzaiyile" -> "不在意了" vs "不再一乐"
        let l1_sad = core.decode("buzaiyile", AppScene::Chat, "算了，过去的事我已经");
        let l2_sad = ai.rerank(
            "buzaiyile",
            "算了，过去的事我已经",
            AppScene::Chat,
            l1_sad.candidates,
        );
        assert_eq!(l2_sad.candidates[0].text, "不在意了");

        let l1_happy = core.decode("buzaiyile", AppScene::Chat, "听完这段搞笑相声怎么");
        let l2_happy = ai.rerank(
            "buzaiyile",
            "听完这段搞笑相声怎么",
            AppScene::Chat,
            l1_happy.candidates,
        );
        assert_eq!(l2_happy.candidates[0].text, "不再一乐");

        // 场景4：扩展同音词搭配矩阵测试（权利 vs 权力，登录 vs 登陆）
        let l1_rights = core.decode("quanli", AppScene::Document, "宪法保障公民的合法");
        let l2_rights = ai.rerank(
            "quanli",
            "宪法保障公民的合法",
            AppScene::Document,
            l1_rights.candidates,
        );
        assert_eq!(l2_rights.candidates[0].text, "权利");

        let l1_power = core.decode("quanli", AppScene::Document, "坚决防止国家机关滥用");
        let l2_power = ai.rerank(
            "quanli",
            "坚决防止国家机关滥用",
            AppScene::Document,
            l1_power.candidates,
        );
        assert_eq!(l2_power.candidates[0].text, "权力");

        let l1_login = core.decode("denglu", AppScene::CodeEditor, "请输入账号密码扫码");
        let l2_login = ai.rerank(
            "denglu",
            "请输入账号密码扫码",
            AppScene::CodeEditor,
            l1_login.candidates,
        );
        assert_eq!(l2_login.candidates[0].text, "登录");

        let l1_typhoon = core.decode("denglu", AppScene::General, "超强台风即将在东南沿海");
        let l2_typhoon = ai.rerank(
            "denglu",
            "超强台风即将在东南沿海",
            AppScene::General,
            l1_typhoon.candidates,
        );
        assert_eq!(l2_typhoon.candidates[0].text, "登陆");
    }

    fn synthetic_cand(text: &str, score: f32, segments: &[&str]) -> Candidate {
        Candidate {
            text: text.to_string(),
            preedit: String::new(),
            consumed_len: 10,
            l1_cost: 100.0 - score,
            final_score: score,
            ai_boosted: false,
            tag: String::new(),
            pronunciation_hint: None,
            segments: segments.iter().map(|s| s.to_string()).collect(),
            segment_spans: Vec::new(),
            syllable_spans: Vec::new(),
            l1_colloc_bonus: 0.0,
            l1_inferred_colloc_bonus: 0.0,
            l1_reading_penalty: 0.0,
            trigram_score: None,
        }
    }

    #[test]
    fn test_collocation_rules_do_not_misfire_on_single_char_triggers() {
        let mut ai = DualModeAiOrchestrator::default();
        // 「侦查机关」含「机」字，不应被误判为军事侦察语境而变成「侦察机关」
        let r = ai.rerank(
            "zhenchajiguan",
            "",
            AppScene::General,
            vec![
                synthetic_cand("侦查机关", 99.0, &["侦查", "机关"]),
                synthetic_cand("侦察机关", 98.5, &["侦察", "机关"]),
            ],
        );
        assert_eq!(r.candidates[0].text, "侦查机关");
        // 上文含「产品」时，「必须」不应被误改为「必需」
        let r2 = ai.rerank(
            "bixu",
            "这款产品",
            AppScene::General,
            vec![
                synthetic_cand("必须", 99.0, &["必须"]),
                synthetic_cand("必需", 98.5, &["必需"]),
            ],
        );
        assert_eq!(r2.candidates[0].text, "必须");
        // 上文含「用户」时，「爆发」不应被误改为「暴发」
        let r3 = ai.rerank(
            "baofa",
            "很多用户的不满终于",
            AppScene::General,
            vec![
                synthetic_cand("爆发", 99.0, &["爆发"]),
                synthetic_cand("暴发", 98.5, &["暴发"]),
            ],
        );
        assert_eq!(r3.candidates[0].text, "爆发");
    }

    #[test]
    fn test_ai_flip_keeps_original_top_sentence_as_alternative() {
        let mut ai = DualModeAiOrchestrator::default();
        // L1 首选「现在在研究一下」被端侧语法 AI 推翻为「现在再研究一下」后，原首选整句仍应保留可选
        let mut backup = synthetic_cand("现在再研究一下", 90.0, &["现在", "再", "研究", "一下"]);
        backup.tag = "[整句备选]".to_string();
        let mut noise = synthetic_cand("现在载研究一下", 89.0, &["现在", "载", "研究", "一下"]);
        noise.tag = "[整句备选]".to_string();
        let mut prefix = synthetic_cand("现在", 80.0, &["现在"]);
        prefix.consumed_len = 6;
        let r = ai.rerank(
            "xianzaizaiyanjiuyixia",
            "",
            AppScene::General,
            vec![
                synthetic_cand("现在在研究一下", 99.0, &["现在", "在", "研究", "一下"]),
                backup,
                noise,
                prefix,
            ],
        );
        let texts: Vec<&str> = r.candidates.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts[0], "现在再研究一下");
        assert!(texts.contains(&"现在在研究一下"), "被 AI 换下的原首选整句必须保留: {texts:?}");
        assert!(!texts.contains(&"现在载研究一下"), "未夺冠的整句备选应被剔除: {texts:?}");
        assert!(texts.contains(&"现在"));
    }

    #[test]
    fn test_grammar_modal_bonus_never_promotes_abbrev_or_partial_prefix() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let core = ImeCoreEngine::new(lexicon);
        let mut ai = DualModeAiOrchestrator::default();

        // R1 & R2 回归守护：
        // 1) 简拼 `tzlb` 必须保持「帖子列表」，绝不能因句末「了吧」把「太重了吧」提权置顶
        let l1_tzlb = core.decode("tzlb", AppScene::General, "");
        let l2_tzlb = ai.rerank("tzlb", "", AppScene::General, l1_tzlb.candidates);
        assert_eq!(l2_tzlb.candidates[0].text, "帖子列表");

        // 2) 完整英文 `plea` 必须保持 `plea`，绝不能因 `pl` 简拼展开为「跑了」+ `a` 而翻盘
        let l1_plea = core.decode("plea", AppScene::General, "");
        let l2_plea = ai.rerank("plea", "", AppScene::General, l1_plea.candidates);
        assert_eq!(l2_plea.candidates[0].text, "plea");

        // 3) 长句前缀含「了吧」时，绝不能反超覆盖整段输入的全长候选
        for py in ["yazhouilebao", "luosigailetaileilebarenheshijie"] {
            let l1 = core.decode(py, AppScene::General, "");
            let l2 = ai.rerank(py, "", AppScene::General, l1.candidates);
            assert_eq!(
                l2.candidates[0].consumed_len,
                py.len(),
                "{py} 首选必须覆盖完整输入而非被半截前缀反超: {:?}",
                l2.candidates[0].text
            );
        }

        // 4) 单一真相源守护：L1 精确整词与语法构式不再被 `local_engine` 二次叠加语气词/量词规则翻盘
        for (ctx, py, want) in [
            ("", "xiahouba", "夏侯霸"),
            ("", "qianjiadian", "千家店"),
            ("", "xiaoheya", "小河崖"),
            ("", "wenzhangliba", "文章里吧"),
            ("", "bingbianyiwan", "并编译完"),
            // 「在/再」进行体、处所短语及「先生」子串守护
            ("", "xianzaizaikaihui", "现在在开会"),
            ("", "xianzaizaishangban", "现在在上班"),
            ("", "xianzaizaichifan", "现在在吃饭"),
            ("", "xianzaizaishuijiao", "现在在睡觉"),
            ("", "wozaijialixiuxiyixia", "我在家里休息一下"),
            ("", "zaiqunliwenyixia", "在群里问一下"),
            ("", "nizaishoujishangchayixia", "你在手机上查一下"),
            ("王先生", "zaijia", "在家"),
            ("李先生", "zaixian", "在线"),
            ("", "woyegaimingtianle", "我也该明天了"),
        ] {
            let l1 = core.decode(py, AppScene::General, ctx);
            let l2 = ai.rerank(py, ctx, AppScene::General, l1.candidates);
            assert_eq!(l2.candidates[0].text, want, "L2 local_engine mismatch on {ctx}|{py}");
        }
        // `今天都/我也` 并非可改期事件主语，不应误触发 `is_reschedulable_subject` 而变成「改周末了/改明天了」
        for (ctx, py, bad) in [
            ("今天都", "gaizhoumole", "改周末了"),
            ("今天都", "gaimingtianle", "改明天了"),
            ("我也", "gaimingtianle", "改明天了"),
        ] {
            let l1 = core.decode(py, AppScene::General, ctx);
            assert_ne!(l1.candidates[0].text, bad, "{ctx}|{py} must not trigger reschedulable subject");
        }
    }

    #[test]
    fn test_multi_provider_config_switching() {
        let mut cfg = OpenAiCompatibleConfig::default();
        assert_eq!(cfg.provider, AiProvider::LocalQwen);
        assert_eq!(cfg.model, "qwen2.5:1.5b");

        cfg.switch_provider(AiProvider::OpenAiChatGpt);
        assert_eq!(cfg.api_base, "https://api.openai.com/v1");
        assert_eq!(cfg.model, "gpt-4o-mini");
        cfg.api_key = "sk-test-openai".to_string();

        cfg.switch_provider(AiProvider::AnthropicClaude);
        assert_eq!(cfg.api_base, "https://api.anthropic.com/v1");
        assert_eq!(cfg.model, "claude-3-5-haiku-latest");
        cfg.api_key = "sk-ant-test".to_string();

        cfg.switch_provider(AiProvider::GoogleGemini);
        assert_eq!(cfg.api_base, "https://generativelanguage.googleapis.com/v1beta");
        assert_eq!(cfg.model, "gemini-2.5-flash");

        cfg.switch_provider(AiProvider::CustomCloud);
        assert_eq!(cfg.api_base, "https://api.deepseek.com/v1");
        assert_eq!(cfg.model, "deepseek-chat");

        // 切回 OpenAI 时应完整保留之前填写的 Key
        cfg.switch_provider(AiProvider::OpenAiChatGpt);
        assert_eq!(cfg.api_key, "sk-test-openai");
    }

    #[test]
    fn test_short_phrase_plausibility_and_user_memory_priority() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let mut core = ImeCoreEngine::new(lexicon);

        // 1. 短句/短词合理性过滤：拦截生造散字拼凑词（如 "在乳突"、"可以乐"、"玄此"）
        let l1_zairutu = core.decode("zairutu", AppScene::General, "但是在");
        assert_eq!(l1_zairutu.candidates[0].text, "在如图");
        let plausible_zairutu =
            OpenAiCompatibleClient::filter_plausible_candidates(&l1_zairutu.candidates);
        assert!(
            !plausible_zairutu.iter().any(|c| c.text == "在乳突"),
            "生造散字组合 '在乳突' 不应进入大模型候选池"
        );

        let l1_keyile = core.decode("keyile", AppScene::General, "");
        assert_eq!(l1_keyile.candidates[0].text, "可以了");
        let plausible_keyile =
            OpenAiCompatibleClient::filter_plausible_candidates(&l1_keyile.candidates);
        assert_eq!(plausible_keyile.len(), 1);
        assert_eq!(plausible_keyile[0].text, "可以了");

        let l1_xuanci = core.decode("xuanci", AppScene::General, "还有大模型");
        assert_eq!(l1_xuanci.candidates[0].text, "选词");
        let plausible_xuanci =
            OpenAiCompatibleClient::filter_plausible_candidates(&l1_xuanci.candidates);
        assert_eq!(plausible_xuanci.len(), 1);
        assert_eq!(plausible_xuanci[0].text, "选词");

        // 2. 长句中避免散字拼凑 "急一" 压过双字词 "记忆"
        let l1_long = core.decode(
            "haiyoudamoxingxuancisihubunengjiyigaopingci",
            AppScene::General,
            "",
        );
        let pos_good = l1_long
            .candidates
            .iter()
            .position(|c| c.text == "还有大模型选词似乎不能记忆高频词")
            .expect("应包含 '还有大模型选词似乎不能记忆高频词'");
        assert!(pos_good <= 1);

        // 3. 用户高频记忆置顶保护：确认一次后即带 [记忆·1次] 标签，不被大模型覆盖
        core.commit_candidate_ex("xuanci", "选词", None, true);
        let l1_after_commit = core.decode("xuanci", AppScene::General, "");
        assert_eq!(l1_after_commit.candidates[0].text, "选词");
        assert!(l1_after_commit.candidates[0].tag.starts_with("[记忆"));
    }

    #[test]
    fn test_lm_margin_decision_rule() {
        // L1 首选略差但差距不够：保持首选（防抖）
        assert_eq!(openai_client::choose_by_lm_margin(&[-5.0, -4.5, -9.0], false), 0);
        // 无上文时需要 ≥2.3 nats 才替换
        assert_eq!(openai_client::choose_by_lm_margin(&[-8.0, -5.0], false), 1);
        // 有上文时 ≥1.2 nats 即可替换
        assert_eq!(openai_client::choose_by_lm_margin(&[-6.0, -4.6], true), 1);
        assert_eq!(openai_client::choose_by_lm_margin(&[-6.0, -5.0], true), 0);
    }

    #[test]
    fn test_thinking_model_handling_and_truncated_think_guard() {
        let cands = vec![
            Candidate {
                text: "技术".to_string(),
                preedit: "ji'shu".to_string(),
                consumed_len: 5,
                l1_cost: 1.0,
                final_score: 99.0,
                ai_boosted: false,
                tag: String::new(),
                pronunciation_hint: None,
                segments: vec!["技术".to_string()],
                segment_spans: Vec::new(),
                syllable_spans: Vec::new(),
                l1_colloc_bonus: 0.0,
                l1_inferred_colloc_bonus: 0.0,
                l1_reading_penalty: 0.0,
                trigram_score: None,
            },
            Candidate {
                text: "级数".to_string(),
                preedit: "ji'shu".to_string(),
                consumed_len: 5,
                l1_cost: 1.2,
                final_score: 98.0,
                ai_boosted: false,
                tag: String::new(),
                pronunciation_hint: None,
                segments: vec!["级数".to_string()],
                segment_spans: Vec::new(),
                syllable_spans: Vec::new(),
                l1_colloc_bonus: 0.0,
                l1_inferred_colloc_bonus: 0.0,
                l1_reading_penalty: 0.0,
                trigram_score: None,
            },
        ];

        // 1. Qwen3 模型自动注入 `/no_think` 软开关
        let mut cfg = OpenAiCompatibleConfig::default();
        cfg.model = "qwen3:1.7b".to_string();
        let client = OpenAiCompatibleClient::new(cfg);
        let req = client.build_rerank_request("jishu", "微积分傅里叶", AppScene::Academic, &cands);
        assert!(req.messages[1].content.ends_with("/no_think"));

        // 2. 完整闭合 `<think>...</think>`：正常提取思考后的候选词
        let closed_think = "<think>\n上文是微积分傅里叶，第1项是技术，第2项是级数，应选级数。\n</think>\n级数";
        assert_eq!(
            openai_client::sanitize_llm_candidate_output(closed_think, &cands),
            "级数"
        );

        // 3. 未闭合的截断 `<think>`：绝不能从思考草稿中误抓候选词，应安全回退至第 1 项首选
        let truncated_think = "<think>\n用户让我从 1. 技术 和 2. 级数 中选择一个，我们来看看级数是否";
        assert_eq!(
            openai_client::sanitize_llm_candidate_output(truncated_think, &cands),
            "技术"
        );
    }

    /// 打印候选分页结构：`cargo test -p ime-ai dump_candidate_pages -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn dump_candidate_pages() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let core = ImeCoreEngine::new(lexicon);
        let mut ai = DualModeAiOrchestrator::default();
        for py in ["zairenwulanshang", "haiyoujiushiguoduzhengjucaici", "zhileide", "shi"] {
            let l1 = core.decode(py, AppScene::General, "");
            let l2 = ai.rerank(py, "", AppScene::General, l1.candidates);
            println!("== {py} ({} 个候选)", l2.candidates.len());
            for (p, page) in l2.candidates.chunks(5).take(4).enumerate() {
                let items: Vec<String> = page
                    .iter()
                    .map(|c| format!("{}{}", c.text, if c.consumed_len < py.len() { "…" } else { "" }))
                    .collect();
                println!("  第{}页: {}", p + 1, items.join(" | "));
            }
        }
    }

    /// 需本机内置引擎在线：`cargo test -p ime-ai live_lm_scoring -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_lm_scoring_on_user_reported_cases() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let core = ImeCoreEngine::new(lexicon);
        let mut cfg = OpenAiCompatibleConfig::default();
        cfg.enabled = true;
        cfg.api_base = "http://127.0.0.1:18434/v1".to_string();
        cfg.model = "qwen2.5-1.5b-builtin".to_string();
        let client = OpenAiCompatibleClient::new(cfg);

        let cases: [(&str, &str, &str); 12] = [
            ("zairenwulanshang", "", "在任务栏上"),
            ("zairenwulanshang", "设置的图标没有显示", "在任务栏上"),
            ("zhileide", "", "之类的"),
            ("zhileide", "比如改变颜色", "之类的"),
            ("erbendimoxingbufen", "", "而本地模型部分"),
            ("aixuanci", "", ""),
            ("aixuanci", "还有在我简短的测试中，", ""),
            ("zairutu", "但是", "在如图"),
            ("keyile", "", "可以了"),
            ("xuanci", "大模型", "选词"),
            ("jishu", "这道微积分题需要展开成傅里叶", "级数"),
            ("jishu", "我们团队正在攻关核心计算机", "技术"),
        ];
        let mut failures = Vec::new();
        for (py, ctx, expect) in cases {
            let l1 = core.decode(py, AppScene::General, ctx);
            let pool = OpenAiCompatibleClient::filter_plausible_candidates(&l1.candidates);
            let t = std::time::Instant::now();
            let scores = OpenAiCompatibleClient::score_candidates_by_lm(
                "127.0.0.1:18434",
                ctx,
                &pool.iter().take(4).cloned().collect::<Vec<_>>(),
                2000,
            );
            let pick = client.query_best_candidate_http(py, ctx, AppScene::General, &l1.candidates);
            println!(
                "PY={py:<22} CTX={ctx:<14} L1={:?}\n    pool={:?}\n    scores={:?}\n    pick={pick:?} ({} ms)\n",
                l1.candidates.iter().take(4).map(|c| c.text.as_str()).collect::<Vec<_>>(),
                pool.iter().take(4).map(|c| c.text.as_str()).collect::<Vec<_>>(),
                scores.map(|v| v.iter().map(|s| (s * 100.0).round() / 100.0).collect::<Vec<_>>()),
                t.elapsed().as_millis()
            );
            if !expect.is_empty() && pick.as_deref().ok() != Some(expect) {
                failures.push(format!("{py}|{ctx} -> {pick:?}, expected {expect}"));
            }
        }
        assert!(failures.is_empty(), "failures: {failures:#?}");
    }

    #[test]
    fn test_rare_single_word_allows_two_segment_into_llm_pool() {
        let make = |text: &str, segs: &[&str], cost: f32, tag: &str| Candidate {
            text: text.to_string(),
            preedit: "ni'wa".to_string(),
            l1_cost: cost,
            final_score: 100.0 - cost,
            segments: segs.iter().map(|s| s.to_string()).collect(),
            segment_spans: Vec::new(),
            syllable_spans: Vec::new(),
            consumed_len: 4,
            tag: tag.to_string(),
            ai_boosted: false,
            pronunciation_hint: None,
            l1_colloc_bonus: 0.0,
            l1_inferred_colloc_bonus: 0.0,
            l1_reading_penalty: 0.0,
            trigram_score: None,
        };
        // 生僻单段词（l1_cost = 14.3 >= 13.55）不应拦截精确 2 段组合进入大模型候选池
        let rare_cands = vec![
            make("泥洼", &["泥洼"], 14.3, "[词库]"),
            make("你娃", &["你", "娃"], 15.8, "[整句]"),
        ];
        let inproc_rare = inprocess::select_scoring_pool(&rare_cands);
        assert_eq!(inproc_rare.len(), 2, "rare word should allow 2-seg into inprocess pool");
        let http_rare = OpenAiCompatibleClient::filter_plausible_candidates(&rare_cands);
        assert_eq!(http_rare.len(), 2, "rare word should allow 2-seg into http pool");

        // 常见单段词（l1_cost = 10.2 < 13.55）仍严格阻止 2 段碎片进入大模型候选池
        let common_cands = vec![
            make("选词", &["选词"], 10.2, "[词库]"),
            make("玄此", &["玄", "此"], 12.1, "[整句备选]"),
        ];
        let inproc_common = inprocess::select_scoring_pool(&common_cands);
        assert_eq!(inproc_common.len(), 1, "common word must still block 2-seg noise");
        let http_common = OpenAiCompatibleClient::filter_plausible_candidates(&common_cands);
        assert_eq!(http_common.len(), 1, "common word must still block 2-seg noise in http pool");
    }

    #[test]
    fn test_tail_contrast_backup_retained_and_promoted_prefixes_synced() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let core = ImeCoreEngine::new(lexicon);
        let mut ai = DualModeAiOrchestrator::default();

        // 1) 前半句相同、仅句末多字词同音不同的备选整句（如 `胸口不是 -> 胸口不适`、`有些不是 -> 有些不适`）
        //    应保留 1 条在多字前缀词之后、单字之前，避免用户无法一键选择句末同音词
        for (py, expected_alt) in [
            ("xiongkoubushi", "胸口不适"),
            ("youxiebushi", "有些不适"),
            ("mingxianbushi", "明显不适"),
        ] {
            let l1 = core.decode(py, AppScene::General, "");
            let l2 = ai.rerank(py, "", AppScene::General, l1.candidates);
            let first_single_char = l2
                .candidates
                .iter()
                .position(|c| c.consumed_len < py.len() && c.text.chars().count() == 1)
                .unwrap_or(l2.candidates.len());
            let alt_pos = l2
                .candidates
                .iter()
                .position(|c| c.text == expected_alt)
                .unwrap_or_else(|| panic!("{py} should retain tail contrast {expected_alt}"));
            assert!(
                alt_pos < first_single_char,
                "{py}: {expected_alt} at {alt_pos} should appear before single chars at {first_single_char}"
            );
        }

        // 2) 当 AI 将多段备选整句置顶时，递进前缀与首段词同步对齐新首选；
        //    而当用户已锁定句首分段（`unpinned_start > 0`）时，绝不回插已锁定的句首前缀
        let l1_wb = core.decode("weibuouerbushi", AppScene::General, "");
        assert_eq!(l1_wb.candidates[0].text, "胃部偶尔不适");
        assert_eq!(l1_wb.candidates[1].text, "胃部偶尔");

        let mut pins = std::collections::HashMap::new();
        pins.insert(0, (5, "胃部".to_string()));
        let l1_pinned = core.decode_with_pins("weibuouerbushi", AppScene::General, "", &pins);
        let l2_pinned = ai.rerank("weibuouerbushi", "", AppScene::General, l1_pinned.candidates);
        assert!(
            l2_pinned
                .candidates
                .iter()
                .filter(|c| c.tag == "[前缀选词]")
                .all(|c| c.segment_spans.first().is_some_and(|s| s.start >= 5)),
            "pinned prefix must not re-appear in unpinned [前缀选词] candidates"
        );
    }

    #[test]
    fn test_host_chooser_skips_nocontext_short_phrases_and_keeps_long_clauses() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let core = ImeCoreEngine::new(lexicon);
        let mut ai = DualModeAiOrchestrator::default();
        ai.cloud_client.config.enabled = true;

        let seen: Arc<Mutex<Vec<ChooserRequest>>> = Arc::default();
        let seen_clone = Arc::clone(&seen);
        ai.set_host_chooser(Some(HostChooser::new(
            "apple-mock",
            "端侧AI",
            Arc::new(move |ev| {
                if let ChooserEvent::Request(req) = ev {
                    seen_clone.lock().unwrap().push(req);
                }
            }),
        )));

        // 1) 无上文（及纯标点/序号列表上文 `"1. "`、`"“`）+ 2 段短语 `shayexing`（9 字母）：
        //    L1 已精确给出「啥也行」，零差值门槛的宿主选词器不应被调用
        for non_lex_ctx in ["", "1. ", "“"] {
            let l1_sha = core.decode("shayexing", AppScene::General, non_lex_ctx);
            let rep_sha = ai.rerank("shayexing", non_lex_ctx, AppScene::General, l1_sha.candidates);
            assert_eq!(rep_sha.candidates[0].text, "啥也行");
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert!(
            seen.lock().unwrap().is_empty(),
            "no-context or punctuation-only 2-segment short phrase should not query zero-margin HostChooser"
        );

        // 2) 有上文时正常调用宿主选词器，且候选池中不含已被解码器剪枝的「傻也行」
        let l1_ctx = core.decode("shayexing", AppScene::General, "吃点什么");
        let _ = ai.rerank("shayexing", "吃点什么", AppScene::General, l1_ctx.candidates);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while seen.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        {
            let reqs = seen.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            assert_eq!(reqs[0].candidates[0], "啥也行");
            assert!(!reqs[0].candidates.contains(&"傻也行".to_string()));
        }
        seen.lock().unwrap().clear();

        // 3) 无上文但构成 >= 12 字母且 >= 5 字的双段长分句（如 `huiyiguoquderizi`：`会议/回忆 + 过去的日子`）时，仍正常请求选词器消歧
        let l1_long2 = core.decode("huiyiguoquderizi", AppScene::General, "");
        let _ = ai.rerank("huiyiguoquderizi", "", AppScene::General, l1_long2.candidates);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while seen.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            !seen.lock().unwrap().is_empty(),
            "long >=12-letter >=5-char 2-segment clause should still query HostChooser"
        );
        seen.lock().unwrap().clear();

        // 4) 无上文但首选为纠错项（如邻键误触 `renfuomeishi`）时，仍可请求选词器
        let l1_typo = core.decode("renfuomeishi", AppScene::General, "");
        let _ = ai.rerank("renfuomeishi", "", AppScene::General, l1_typo.candidates);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while seen.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            !seen.lock().unwrap().is_empty(),
            "fuzzy typo input without context should still allow HostChooser disambiguation"
        );
    }

    #[test]
    fn test_no_context_continuation_clause_filters_cross_boundary_bos_bias() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let core = ImeCoreEngine::new(lexicon);
        let mut ai = DualModeAiOrchestrator::default();
        ai.cloud_client.config.enabled = true;

        let seen: Arc<Mutex<Vec<ChooserRequest>>> = Arc::default();
        let seen_clone = Arc::clone(&seen);
        ai.set_host_chooser(Some(HostChooser::new(
            "bos-test",
            "端侧AI",
            Arc::new(move |ev| {
                if let ChooserEvent::Request(req) = ev {
                    seen_clone.lock().unwrap().push(req);
                }
            }),
        )));

        // 1) 无上文输入 `bingbianyihao`（L1 首选为单字连词开头的承接分句「并+编译+好」）：
        //    剔除受 BOS 偏置虚高的跨切分名词「病变一号」后，无同前缀竞争候选时不再发请求（若有同前缀竞争则只保留「并…」候选）
        let l1_no_ctx = core.decode("bingbianyihao", AppScene::General, "");
        assert_eq!(l1_no_ctx.candidates[0].text, "并编译好");
        let rep_no_ctx = ai.rerank("bingbianyihao", "", AppScene::General, l1_no_ctx.candidates);
        assert_eq!(rep_no_ctx.candidates[0].text, "并编译好");
        std::thread::sleep(std::time::Duration::from_millis(80));
        {
            let reqs = seen.lock().unwrap();
            assert!(
                reqs.iter()
                    .all(|r| r.candidates.iter().all(|c| c.starts_with('并'))),
                "no-context continuation pool should never mix cross-boundary non-并 candidates: {:?}",
                reqs
            );
        }
        seen.lock().unwrap().clear();

        // 2) 有真实语义上文时（如「检查发现」），不做句首同前缀收窄，保留完整语境候选池供模型按上文裁决
        let l1_ctx = core.decode("bingbianyihao", AppScene::General, "检查发现");
        let _ = ai.rerank("bingbianyihao", "检查发现", AppScene::General, l1_ctx.candidates);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while seen.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        {
            let reqs = seen.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            assert!(
                reqs[0].candidates.iter().any(|c| c == "病变一号"),
                "with real context, pool should still include 病变一号 for semantic disambiguation: {:?}",
                reqs[0].candidates
            );
        }
    }

    #[test]
    fn rule_only_rerank_never_sets_ai_boosted_when_models_disabled() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let core = ImeCoreEngine::new(lexicon);
        let mut ai = DualModeAiOrchestrator::default();
        ai.cloud_client.config.enabled = false;

        for (ctx, py, expected) in [
            ("账号密码", "denglu", "登录"),
            ("把这个数学", "gongshi", "公式"),
            ("公民享有选举的", "quanli", "权利"),
        ] {
            let l1 = core.decode(py, AppScene::General, ctx);
            let report = ai.rerank(py, ctx, AppScene::General, l1.candidates);
            assert_eq!(report.candidates[0].text, expected, "{ctx}|{py}");
            assert!(
                !report.candidates[0].ai_boosted,
                "模型关闭时规则重排不应把 ai_boosted 设为 true ({ctx}|{py}, tag={})",
                report.candidates[0].tag
            );
            assert!(
                !report.candidates[0].tag.contains("AI"),
                "模型关闭时规则重排标签不应含 AI ({ctx}|{py}, tag={})",
                report.candidates[0].tag
            );
        }
    }

    #[test]
    fn t9_visible_top5_backups_ignore_deep_homophone_sentence_entries() {
        // 复现 3.1：当 [重码整句] 排在 5 位之后（如第 8、9 位）时，不应被计为“已有可见备选整句”，
        // 必须把高分备选整句提入可见前 5 位（槽位 1..5）。
        let mut cands = Vec::new();
        let mut top = synthetic_cand("首选整句", 90.0, &["首选", "整句"]);
        top.consumed_len = 12;
        top.tag = "[整句]".to_string();
        cands.push(top);

        // 槽位 1..7 全是前缀词（consumed_len < 12）
        for i in 1..=7 {
            let mut prefix = synthetic_cand(&format!("前缀{i}"), 85.0 - i as f32, &["前缀"]);
            prefix.consumed_len = 4;
            prefix.tag = "[词库]".to_string();
            cands.push(prefix);
        }

        // 第 8、9 位是九宫格 [重码整句] 备选
        let mut dup1 = synthetic_cand("备选整句甲", 88.5, &["备选", "整句", "甲"]);
        dup1.consumed_len = 12;
        dup1.tag = "[重码整句]".to_string();
        cands.push(dup1);

        let mut dup2 = synthetic_cand("备选整句乙", 87.5, &["备选", "整句", "乙"]);
        dup2.consumed_len = 12;
        dup2.tag = "[重码整句]".to_string();
        cands.push(dup2);

        let mut ai = DualModeAiOrchestrator::default();
        ai.cloud_client.config.enabled = false;
        let report = ai.rerank("644264664326", "", AppScene::General, cands);
        let top5: Vec<&str> = report.candidates.iter().take(5).map(|c| c.text.as_str()).collect();
        assert!(
            top5.contains(&"备选整句甲"),
            "第 8 位的 [重码整句] 应被提入可见前 5 位，实际前 5: {top5:?}"
        );
    }
}
