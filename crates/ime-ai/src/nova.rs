//! Nova 式拼音约束整句生成。
//!
//! 先沿词库音节 Trie 做词级 beam 搜索，生成若干条覆盖全部音节的整句候选（与星语
//! `nova_sentences.lua` 的整句读法一致）；再让本机模型给每条整句打整句对数概率，重排出首选：
//! - `Gpt2Charmap`（Nova-1 Lite / 星语内置 GPT-2）：词表走 `charmap.tsv` 逐字 token，逐 token 取
//!   top-logprobs 累加 logprob；
//! - `PinyinGeneration`（Nova-1 Large / Ultra 等 Qwen3）：按模型 BPE 分词后逐 token 累加 logprob，
//!   prompt 带 `prompt_prefix` 与最近 30 字上文。
//!
//! 分数 = 整句平均每字 logprob − 微小词库代价先验。词级候选为空时回退到旧的逐字对齐 beam。
//! 当前实现走 HTTP 原生 `/tokenize` + `/completion`，可以直接复用已下载的 Qwen / Nova GGUF，
//! 不需要在 Windows 上另编 llama.cpp 静态库。默认关闭；`KeySession::set_nova_generator` 显式安装后才工作。

use crate::inprocess::{NovaScoreSession, NovaScorer};
use crate::openai_client::{
    llama_next_token_top_logprobs_batch, llama_native_root_for, llama_tokenize_text, AiProvider,
};
use ime_core::ShuangpinScheme;
use ime_lexicon::CompiledLexicon;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// Nova 生成器的两条路线。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NovaEngine {
    /// 用 Qwen3 / Nova Large / Ultra 给词库整句候选逐 token 打整句 logprob 重排。
    #[default]
    PinyinGeneration,
    /// 星语 v1 路线：读 GPT-2 GGUF 词表 + charmap.tsv，逐字 token 给整句候选打分重排
    /// （词库整句候选为空时回退逐字对齐束搜索）。
    Gpt2Charmap,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NovaConfig {
    pub enabled: bool,
    /// 本机 llama-server 地址，必须是回环 HTTP。
    pub api_base: String,
    /// 模型名仅用于展示/缓存键；真正加载哪个 GGUF 由 `model_path` 或 llama-server 启动参数决定。
    pub model: String,
    /// 自定义 GGUF 绝对路径。留空时使用 `nova-1-lite/large/ultra` 的内置文件名约定。
    pub model_path: String,
    pub timeout_ms: u64,
    /// 引导续写的固定前缀。Nova/Qwen3 基础模型也需要一个非空 prompt 才能取到 top logprobs。
    pub prompt_prefix: String,
    pub beam_width: usize,
    /// 每个音节最多考虑多少个词库高频字。
    pub top_chars_per_syllable: usize,
    /// 少于该音节数不做整句生成，避免短输入被拖慢。
    pub min_syllables: usize,
    pub max_syllables: usize,
    /// 词库字频对分数的权重（词库 cost 越小越常用）。
    pub char_prior_weight: f32,
    /// 整句重排路线：默认 `PinyinGeneration`（Qwen3 / Nova Large/Ultra），
    /// `Gpt2Charmap` 用于星语 v1 内置 GPT-2 / Nova Lite。
    #[serde(default)]
    pub engine: NovaEngine,
    /// `charmap.tsv` 路径。留空时从内置本地模型目录读取星语 v1 charmap。
    #[serde(default)]
    pub charmap_path: String,
    /// 每步向 llama-server 请求的 Top-K logprob 数量。K 越小响应体越小、延迟越低；
    /// 需保证 charmap 允许的汉字大概率落在 Top-K 内。默认 256。
    #[serde(default = "default_logprob_top_k")]
    pub logprob_top_k: usize,
}

fn default_logprob_top_k() -> usize {
    256
}

/// 读音权重：与星语 `reading_w_` 默认值一致（`nova_lm.cc` 里 `float reading_w = 0.5f`）。
/// `NOVA_READING_W` 可覆盖做 A/B（星语 run_bpe_v3 的 W_RD 是 0.85）。
fn reading_weight() -> f64 {
    std::env::var("NOVA_READING_W")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.5)
}

/// 解析星语 `nova_rare.txt`：`code \t 字 \t share`（share 为该读音占该字词频的比例）。
/// 表缺失时返回空表——读音先验只是增益，不影响正确性。
fn load_reading_prior() -> HashMap<(String, char), f64> {
    let mut map = HashMap::new();
    for line in include_str!("../assets/nova-rare.tsv").lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("rare_share") {
            continue;
        }
        let mut parts = line.split('\t');
        let (Some(code), Some(ch), Some(share)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let mut chars = ch.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            continue;
        };
        if let Ok(share) = share.parse::<f64>() {
            if share > 0.0 && share.is_finite() {
                map.insert((code.to_string(), c), share.ln());
            }
        }
    }
    map
}

impl Default for NovaConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            api_base: "http://127.0.0.1:18434/v1".to_string(),
            model: "nova-1-large".to_string(),
            model_path: String::new(),
            timeout_ms: 900,
            prompt_prefix: "下面是一句通顺的中文：".to_string(),
            // 星语 v1 活跃敲键用 20、停顿重排用 32；默认取 20。
            beam_width: 20,
            top_chars_per_syllable: 24,
            // 星语单字/双字也走整句模型（单音节 `yi` 也要给出词块和同音备选），
            // 因此不再以 3 音节为门槛。
            min_syllables: 1,
            max_syllables: 24,
            char_prior_weight: 0.12,
            engine: NovaEngine::PinyinGeneration,
            charmap_path: String::new(),
            logprob_top_k: default_logprob_top_k(),
        }
    }
}

impl NovaConfig {
    pub fn clamp(&mut self) {
        self.beam_width = self.beam_width.clamp(1, 32);
        self.logprob_top_k = self.logprob_top_k.clamp(1, 256);
        self.top_chars_per_syllable = self.top_chars_per_syllable.clamp(1, 256);
        self.min_syllables = self.min_syllables.clamp(1, 64);
        self.max_syllables = self.max_syllables.clamp(self.min_syllables, 128);
        self.timeout_ms = self.timeout_ms.clamp(100, 10_000);
        if self.model.trim().is_empty() {
            self.model = "nova-1-large".to_string();
        }
    }
}

/// 星语式词块语义：颜色由 pinned / corrected / uncertain / focused 四个 flag 决定，
/// 与 `nova-ui` 的 `NOVA_COLOR_*` 一一对应。
#[derive(Debug, Clone, PartialEq)]
pub struct NovaBlock {
    pub text: String,
    /// 句内字符下标区间 `[start, end)`。
    pub start: usize,
    pub end: usize,
    /// GPT-2 对整句做 softmax 后，认同该写法的句子份额。
    pub confidence: f64,
    pub alternatives: Vec<NovaAlternative>,
    pub pinned: bool,
    pub focused: bool,
    /// 词频首选被 GPT-2 推翻（紫）。
    pub corrected: bool,
    /// GPT-2 拿不准（橙，`confidence < tau`）。
    pub uncertain: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NovaAlternative {
    pub text: String,
    pub confidence: f64,
}

#[derive(Debug, Clone)]
pub struct NovaCandidate {
    pub text: String,
    /// 平均每个汉字的对数概率，越大越好。
    pub score: f64,
    /// 整句累计对数概率；星语式 softmax 用的是它，不是平均分。
    pub full_score: f64,
    pub syllables: Vec<String>,
    /// 星语式词块（含置信度与快速替换备选）；HTTP 路径为空。
    pub blocks: Vec<NovaBlock>,
}

#[derive(Debug, Clone)]
struct Beam {
    tokens: Vec<i64>,
    text: String,
    /// 已经覆盖了多少个拼音音节（一个 token 可以覆盖多个）。
    syllable_index: usize,
    score: f64,
}

/// 内置本地模型目录（与 `managed_llm::ManagedLocalLlm::root_dir()` 保持一致）。
fn builtin_model_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("RustAiPinyinIME").join("local_llm").join("models")
}

fn resolve_nova_model_path(config: &NovaConfig) -> Option<PathBuf> {
    if !config.model_path.trim().is_empty() {
        let path = PathBuf::from(config.model_path.trim());
        return path.exists().then_some(path);
    }
    let filename = match config.model.trim() {
        "nova-gpt2-v1" | "nova-1-gpt2" => "nova-gpt2-v1.gguf",
        "nova-1-lite" => "nova-1-lite.gguf",
        "nova-1-large" => "nova-1-large.gguf",
        "nova-1-ultra" => "nova-1-ultra.gguf",
        _ => return None,
    };
    let path = builtin_model_dir().join(filename);
    path.exists().then_some(path)
}

fn load_charmap(path: &Path) -> Result<HashMap<String, HashSet<char>>, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("读取 charmap.tsv 失败 ({}): {e}", path.display()))?;
    let mut out: HashMap<String, HashSet<char>> = HashMap::new();
    for line in content.lines() {
        let line = line.trim_start_matches('\u{feff}').trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((code, chars)) = line.split_once('\t') else {
            continue;
        };
        let code = code.trim().to_ascii_lowercase();
        if code.is_empty() {
            continue;
        }
        out.entry(code)
            .or_default()
            .extend(chars.trim().chars().filter(|c| !c.is_whitespace()));
    }
    if out.is_empty() {
        return Err(format!("charmap.tsv 没有可用条目: {}", path.display()));
    }
    Ok(out)
}

struct GgufReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> GgufReader<'a> {
    fn new(data: &'a [u8]) -> Result<Self, String> {
        if data.len() < 24 || &data[..4] != b"GGUF" {
            return Err("不是有效的 GGUF 文件".to_string());
        }
        Ok(Self { data, pos: 4 })
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| "GGUF 读取长度溢出".to_string())?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| "GGUF 文件被截断".to_string())?;
        self.pos = end;
        Ok(slice)
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, String> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn string(&mut self) -> Result<String, String> {
        let len = usize::try_from(self.u64()?)
            .map_err(|_| "GGUF 字符串长度溢出".to_string())?;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|e| format!("GGUF 字符串不是 UTF-8: {e}"))
    }

    fn skip_value(&mut self, kind: u32) -> Result<(), String> {
        match kind {
            0 | 1 | 7 => {
                self.take(1)?;
            }
            2 | 3 => {
                self.take(2)?;
            }
            4 | 5 | 6 => {
                self.take(4)?;
            }
            8 => {
                self.string()?;
            }
            10 | 11 | 12 => {
                self.take(8)?;
            }
            other => return Err(format!("不支持的 GGUF 值类型: {other}")),
        }
        Ok(())
    }
}

/// 只读取 `tokenizer.ggml.tokens` 元数据，不加载权重；这是星语 `MixedTokenizer` 必需的最小能力。
///
/// 只读 mmap，绝不 `std::fs::read` 整份文件：Nova Lite 的 GGUF 约 66MB，若把权重也拷进
/// 匿名堆，iOS 键盘扩展会在「切到 Nova」瞬间多出 66MB phys_footprint，直接顶破 Jetsam 上限
/// 被系统切走输入法。mmap 的文件页可随时丢弃、不计入进程内存配额，与词库 / 模型权重的
/// 加载方式一致。返回的是剥离出来的 `Vec<String>`（owned），map 生命周期只在本函数内。
fn read_gguf_tokens(path: &Path) -> Result<Vec<String>, String> {
    const ARRAY: u32 = 9;
    const STRING: u32 = 8;
    let file = std::fs::File::open(path)
        .map_err(|e| format!("打开 GGUF 失败 ({}): {e}", path.display()))?;
    // SAFETY: 文件以只读方式打开，映射期间没有其他进程写它（模型是随 App 分发的只读资源 /
    // 用户下载的只读文件）；我们只读不写映射区，drop 后不再持有其引用。
    let data = unsafe { memmap2::MmapOptions::new().map(&file) }
        .map_err(|e| format!("mmap GGUF 失败 ({}): {e}", path.display()))?;
    let mut r = GgufReader::new(&data)?;
    let _version = r.u32()?;
    let tensor_count = r.u64()?;
    let kv_count = r.u64()?;
    // GGUF 顺序：header -> metadata KV -> tensor info -> tensor data。
    let mut tokens = None;
    for _ in 0..kv_count {
        let key = r.string()?;
        let kind = r.u32()?;
        if kind == ARRAY {
            let item_kind = r.u32()?;
            let count = usize::try_from(r.u64()?)
                .map_err(|_| "GGUF 数组长度溢出".to_string())?;
            if key == "tokenizer.ggml.tokens" && item_kind == STRING {
                let mut vals = Vec::with_capacity(count.min(200_000));
                for _ in 0..count {
                    vals.push(r.string()?);
                }
                tokens = Some(vals);
            } else {
                for _ in 0..count {
                    r.skip_value(item_kind)?;
                }
            }
        } else {
            r.skip_value(kind)?;
        }
    }
    // 读 tokenizer 只需要元数据，tensor info 直接跳过；调用方只解析词表，不加载权重。
    for _ in 0..tensor_count {
        r.string()?;
        let dims = usize::try_from(r.u32()?).map_err(|_| "GGUF 张量维度溢出".to_string())?;
        r.take(dims.saturating_mul(8))?;
        r.u32()?;
        r.u64()?;
    }
    tokens.ok_or_else(|| "GGUF 缺少 tokenizer.ggml.tokens".to_string())
}

fn build_gpt2_vocab(tokens: Vec<String>) -> (HashMap<i64, String>, HashMap<char, Vec<i64>>, Option<i64>) {
    let mut vocab = HashMap::with_capacity(tokens.len());
    let mut char_tokens: HashMap<char, Vec<i64>> = HashMap::new();
    let mut bos_token = None;
    for (id, token) in tokens.into_iter().enumerate() {
        let id = id as i64;
        if matches!(token.as_str(), "[CLS]" | "<s>" | "<|startoftext|>") {
            bos_token = Some(id);
        }
        let is_word_start = !token.starts_with("##");
        let normalized = token
            .strip_prefix("##")
            .map(|s| s.to_string())
            .unwrap_or_else(|| token.clone());
        let mut chars = normalized.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            if !ch.is_control() {
                // 星语 `MixedTokenizer` 的单字表只收 BERT 词表里不带 `##` 的单字 token（`vocab.emplace` 取首个），
                // 这里保持一致，避免用 `##字` 抬高某些字的概率导致整句打分偏离星语。
                if is_word_start {
                    let entry = char_tokens.entry(ch).or_default();
                    entry.insert(0, id);
                } else {
                    let entry = char_tokens.entry(ch).or_default();
                    if entry.is_empty() {
                        entry.push(id);
                    }
                }
            }
        }
        vocab.insert(id, normalized);
    }
    (vocab, char_tokens, bos_token)
}

/// 整句候选池里最多保留多少条词级整句（按词库代价取前 N 条交给模型打分）。
const WORD_SENTENCE_CANDIDATES: usize = 24;
/// 每个音节跨度最多取多少个词库词（按词频/代价排序）。
const WORDS_PER_SPAN: usize = 16;
/// 每个词块最多从模型 beam 里取多少个同音写法作备选（以前只取份额最高的 1 个，
/// 词库没有同音词的短词（如三字词「动不动」）因此只有一个模型备选）。
const NOVA_MODEL_ALTERNATIVES: usize = 4;
/// 词块备选池上限：单字内联备选最多要 9 个（首选 + 9 备选共 10 个），浮层也复用这份列表。
const NOVA_ALTERNATIVES_MAX: usize = 9;
/// 词级整句搜索每个位置保留的路径数。
const WORD_BEAM: usize = 32;
/// 词级整句搜索一次最多覆盖的音节数（与星语 `MAX_WORD_SYLLABLES` 一致）。
const MAX_WORD_SYLLABLES: usize = 6;
/// 词库解码代价作为先验的权重：模型分数（logprob）减 `权重 * (代价 - 最低代价)`。
const DECODER_PRIOR_WEIGHT: f64 = 0.15;
/// 逐字词库先验的权重：候选里每个字若比该音节最常用单字冷僻（单字 cost 更高），按差值扣分。
/// 主要压制「苯基」这类词库里成词但用字冷僻的整句候选。
const CHAR_PRIOR_WEIGHT: f64 = 0.12;
/// 星语上下文窗口：只取最近 30 个字作为 GPT-2 / Qwen3 的左侧上文。
const CONTEXT_CHARS: usize = 30;
/// 星语 `nova_lm/tau`：词块认同度低于该值标橙（解码器拿不准）。
const NOVA_TAU: f64 = 0.075;
/// 模型 beam 备选的读音份额下限：低于该值的读音视为冷僻读音。
/// 例：「宁」在 `vu`(zhù) 下的份额只有 0.00516，lite 模型会拼出「安宁」当作 `an'zhu`
/// 的同音写法；这种冷僻读音拼出来的写法不应进入词块备选。
const NOVA_ALT_RARE_SHARE: f64 = 0.02;

/// 星语 `PROT_SLOTS = 4`：字级 beam 剪枝时，除了按分数取 beam_width 个，
/// 额外为「词库词首字」保留的保护名额。让词库整词不会因为首字单字分数低被剪掉。
/// 默认开启（对齐星语）；如需回退到旧行为可设 `NOVA_LEX_GRAFT=0`。
const GRAFT_PROT_SLOTS: usize = 4;

// ── 星语对齐开关 ────────────────────────────────────────────────────────────
// 每项都是独立可 A/B 的 env 开关，默认关闭，验证涨分后再逐个默认开启。
// 这样任何一项退化都能单独关掉，不互相干扰。
/// 星语 run_bpe_v3 末尾 top-3 beam 句的 1-span 词库词回填（L=2..4）。
fn nova_one_span() -> bool {
    std::env::var("NOVA_ONE_SPAN").map(|v| v == "1").unwrap_or(false)
}
/// 星语 run_bpe_v3 末尾：末音节编码 `de` 时把 top1 末字在 的/地/得 间按模型分纠正。
fn nova_de_rule() -> bool {
    std::env::var("NOVA_DE_RULE").map(|v| v == "1").unwrap_or(false)
}
/// 星语 run_bpe_v3：BEAM = max(4, min(beam_w, cap))。字级 beam 上限收窄。
/// 从 12 收到 8：eval1 1435 句准确率完全持平（1174/1435，修 2 破 2），
/// 冷启动末键延迟 p50 223→204ms / p95 481→425ms；真实逐键 p50 ~211→182ms。
/// 设 NOVA_BPE_BEAM_CAP=0 可恢复旧的 beam_width（20），设 12 可回到旧上限。
fn nova_bpe_beam_cap() -> usize {
    std::env::var("NOVA_BPE_BEAM_CAP")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8)
}
/// 逐键增量调度：取消 debounce 攒帧，每键到达立即算、只提交最新帧。
///
/// 默认开启：逐键立即计算让 tree_lm 前缀缓存逐帧建立，末键只算增量，
/// 既降末键延迟又提升准确率（debounce 折叠中间帧会让快速打字时缓存失效、
/// 末键冷启动整句，长句可达 1.2-1.8s）。设 NOVA_STREAMING=0 可回退到旧 debounce 口径。
fn nova_streaming() -> bool {
    std::env::var("NOVA_STREAMING")
        .map(|v| v != "0")
        .unwrap_or(true)
}

/// 星语 `norm()`：的/地/得、他/她/它在计算 share 时算同一类，
/// 否则「用的/用地」这类同音写法会把模型份额摊薄，误标成橙色。
fn nova_norm(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '地' | '得' => '的',
            '她' | '它' => '他',
            other => other,
        })
        .collect()
}

/// 词库里「真实长词」的权重区间。雾凇 rime-ice 把大量 4~6 字的自由组合短语（如「你在干吗」
/// 「服务人民」「显示画面」）以最低占位权重 50 收进词库；而真成语/固定词（胸有成竹 17685、
/// 不上不下 2240、开开心心 23245）权重远高于此。下限滤掉占位短语，上限滤掉项目为演示混输
/// 手工塞进 seed 的超高频词条（「中英文混输」82000，折算 raw_weight=820000），避免它们冒充
/// 成语被整块显示。
const REAL_LONG_WORD_MIN_WEIGHT: f64 = 200.0;
const REAL_LONG_WORD_MAX_WEIGHT: f64 = 200_000.0;

/// 真词后面接一个结构助词/语气词构成的短语（如「开开心心的」「妈妈的话」）不是独立整词，
/// 星语词库里也没有这类条目；按「真词 + 助词」拆开，才不会把尾字吞进长块、导致无法逐块换词。
/// 只收纯虚词，不收「不 / 有 / 在 / 和 / 与」这类兼类实词，避免误伤「不上不下」「与世长辞」。
const PHRASE_TAIL_PARTICLES: &[char] = &[
    '的', '地', '得', '了', '着', '过', '们', '之', '乎', '者', '也', '矣', '焉', '哉',
    '吧', '呢', '吗', '啊', '呀', '哦', '嘛', '呗', '咯', '啦', '喽', '喔', '嗯',
];

fn is_real_long_word(word: &str, raw_weight: f64) -> bool {
    if !(REAL_LONG_WORD_MIN_WEIGHT..=REAL_LONG_WORD_MAX_WEIGHT).contains(&raw_weight) {
        return false;
    }
    !word
        .chars()
        .last()
        .is_some_and(|c| PHRASE_TAIL_PARTICLES.contains(&c))
}

/// 用词库把整句切成词块。对齐星语 `split_blocks`：普通词块最多 3 音节（`MAX_BLOCK_SYLLABLES=3`，
/// 块太长就没有东西可选），只有词库里真实存在的整词（4~6 音节成语/固定词）才允许整块显示。
/// 本引擎雾凇词库含大量低权重合成短语，因此长块额外用 `is_real_long_word` 校验，避免
/// 「开开心心的」「你在干吗」「中英文混输」被吞成一大块。
///
/// 切分本身按词库代价做全局最优 DP：保留「测试 / 打字」「服务 / 人民」这类自然切法，
/// 不会被低频三字词「服务人」贪心切歪；单字加一笔拆分惩罚，避免拆开常用词。
pub fn segment_nova_sentence(
    lexicon: &CompiledLexicon,
    syllables: &[String],
    chars: &[char],
) -> Vec<(usize, usize)> {
    const MAX_BLOCK_SYLLABLES: usize = 3;
    const MAX_WORD_SYLLABLES: usize = 6;
    /// 单字块额外代价：避免两个常用单字合起来的词库代价低于一个常用词时把词拆开。
    const SINGLE_CHAR_PENALTY: f32 = 4.0;
    /// 词库查不到单字时给一个偏高的默认代价。
    const UNKNOWN_CHAR_COST: f32 = 9.0;
    let n = syllables.len().min(chars.len());
    if n == 0 {
        return Vec::new();
    }
    // 中英混输时，英文/数字段在 mixed_nova_input 里被展开成逐字符字面步，对应的输出字符
    // 也是 ASCII（而拼音步的输出一定是汉字）。把连续 ASCII 字面步先合并成原子段，DP 里
    // 整段成块，避免出现「G / o / o / g / l / e」逐字母打散、看起来像没分词的块。
    let mut literal_run_end = vec![0usize; n + 1];
    let mut i = n;
    while i > 0 {
        i -= 1;
        let is_literal = chars[i].is_ascii()
            && syllables[i].len() == 1
            && syllables[i].as_bytes()[0].is_ascii();
        literal_run_end[i] = if is_literal {
            literal_run_end[i + 1].max(i + 1)
        } else {
            i
        };
    }
    let trie = lexicon.syllable_trie();
    let word_info = |i: usize, len: usize| -> Option<(f32, f64)> {
        let word: String = chars[i..i + len].iter().collect();
        let mut best: Option<(f32, f64)> = None;
        if len == 1 {
            for id in trie.exact_lookup(&syllables[i]).iter() {
                let e = lexicon.entry(id);
                if e.text() == word && e.syllable_count() == 1 {
                    let c = e.cost();
                    let w = e.raw_weight();
                    best = Some(best.map_or((c, w), |m| if c < m.0 { (c, w) } else { m }));
                }
            }
        } else {
            let key = syllables[i..i + len].join("'");
            for id in trie.exact_lookup(&key).iter() {
                let e = lexicon.entry(id);
                if e.text() == word && e.syllable_count() as usize == len {
                    let c = e.cost();
                    let w = e.raw_weight();
                    best = Some(best.map_or((c, w), |m| if c < m.0 { (c, w) } else { m }));
                }
            }
        }
        best
    };
    // best[i]：切到第 i 个音节时的最小总代价；prev[i]：该最优切法最后一块的起点。
    let mut best = vec![f32::INFINITY; n + 1];
    let mut prev = vec![0usize; n + 1];
    best[0] = 0.0;
    for i in 0..n {
        if !best[i].is_finite() {
            continue;
        }
        // 连续 ASCII 字面段（英文/数字词）整段成块，不逐字符拆、也不和相邻汉字拼块。
        if literal_run_end[i] > i {
            let len = literal_run_end[i] - i;
            let total = best[i] + len as f32 * 0.1;
            if total + 1e-4 < best[i + len] {
                best[i + len] = total;
                prev[i + len] = i;
            }
            continue;
        }
        let max_len = MAX_WORD_SYLLABLES.min(n - i);
        for len in (1..=max_len).rev() {
            if chars[i..i + len].iter().any(|c| c.is_ascii()) {
                continue;
            }
            // 超过 3 音节的长块只允许真实整词，合成短语退回 1~3 音节切分。
            if len > MAX_BLOCK_SYLLABLES {
                let Some((_, weight)) = word_info(i, len) else {
                    continue;
                };
                let word: String = chars[i..i + len].iter().collect();
                if !is_real_long_word(&word, weight) {
                    continue;
                }
            }
            let cost = match word_info(i, len) {
                Some((c, _)) if len >= 2 => c,
                Some((c, _)) => c + SINGLE_CHAR_PENALTY,
                None if len == 1 => UNKNOWN_CHAR_COST + SINGLE_CHAR_PENALTY,
                None => continue,
            };
            let total = best[i] + cost;
            if total + 1e-4 < best[i + len] {
                best[i + len] = total;
                prev[i + len] = i;
            }
        }
    }
    let mut spans = Vec::new();
    let mut end = n;
    while end > 0 {
        let start = prev[end];
        spans.push((start, end));
        end = start;
    }
    spans.reverse();
    spans
}

/// 星语 `span_weights` 的本地近似：同一段编码下按词库代价换算词频份额。
/// `max_cost - cost` 对应星语里的 `quality - lowest`，再归一到 0..1。
fn lexicon_span_shares(
    lexicon: &CompiledLexicon,
    syllables: &[String],
    chars: &[char],
) -> HashMap<String, f64> {
    let mut out = HashMap::new();
    if syllables.len() != chars.len() || chars.is_empty() {
        return out;
    }
    let key = syllables.join("'");
    let word_len = chars.len();
    let mut seen = HashSet::new();
    let mut top: Vec<(String, f32)> = Vec::new();
    for id in lexicon.syllable_trie().exact_lookup(&key).iter() {
        let entry = lexicon.entry(id);
        let text = entry.text();
        if text.chars().count() != word_len || !seen.insert(text.to_string()) {
            continue;
        }
        top.push((text.to_string(), entry.cost()));
        if top.len() >= WORDS_PER_SPAN {
            break;
        }
    }
    if top.is_empty() {
        return out;
    }
    let max_cost = top.iter().fold(f32::NEG_INFINITY, |m, (_, c)| m.max(*c));
    let weights: Vec<(String, f64)> = top
        .into_iter()
        .map(|(text, cost)| (text, (max_cost - cost).max(0.0) as f64 + 0.001))
        .collect();
    let total: f64 = weights.iter().map(|(_, w)| *w).sum();
    if total <= 0.0 {
        return out;
    }
    for (text, w) in weights {
        out.insert(text, w / total);
    }
    out
}

/// 判断一个模型写法是否用到了冷僻读音（`reading` 存的是 `ln(share)`）。
/// 没有记录的字视为单读音（份额 1），不算冷僻。
fn alt_uses_rare_reading(
    reading: &HashMap<(String, char), f64>,
    syllables: &[String],
    text: &str,
) -> bool {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() != syllables.len() {
        return false;
    }
    let Some(zrm) = ShuangpinScheme::Ziranma.scheme() else {
        return false;
    };
    syllables.iter().zip(chars.iter()).any(|(syl, ch)| {
        let Some(code) = zrm
            .encode(syl)
            .map(|[a, b]| String::from_utf8_lossy(&[a, b]).to_string())
        else {
            return false;
        };
        reading
            .get(&(code, *ch))
            .is_some_and(|ln_share| ln_share.exp() < NOVA_ALT_RARE_SHARE)
    })
}

/// 词库在该音节跨度下是否有 `text` 这个整词条目（保留「目的」这类含多音字但确实成词的写法）。
fn lexicon_supports_span(lexicon: &CompiledLexicon, syllables: &[String], text: &str) -> bool {
    let key = syllables.join("'");
    let len = text.chars().count();
    lexicon
        .syllable_trie()
        .exact_lookup(&key)
        .iter()
        .any(|id| {
            let entry = lexicon.entry(id);
            entry.text().chars().count() == len && entry.text() == text
        })
}

/// 照搬星语的颜色来源：GPT-2 对整句解码结果 + beam 句做 softmax，
/// 每个词块得到「认同该写法的句子份额」；低于 `tau` 标橙，词频首选被推翻标紫。
/// 展示的百分比统一用词库词频份额（与星语 UI 的 `share` 同口径），模型份额只用于橙块判定。
fn attach_nova_blocks(
    candidates: &mut [NovaCandidate],
    lexicon: &CompiledLexicon,
    syllables: &[String],
    reading: &HashMap<(String, char), f64>,
) {
    if candidates.is_empty() || syllables.is_empty() {
        return;
    }
    let best = candidates
        .iter()
        .map(|c| c.full_score)
        .fold(f64::NEG_INFINITY, f64::max);
    if !best.is_finite() {
        return;
    }
    let z: f64 = candidates.iter().map(|c| (c.full_score - best).exp()).sum();
    if !z.is_finite() || z <= 0.0 {
        return;
    }

    // 先把整句字符与 softmax 权重冻结，避免在给候选写入 blocks 时再借 candidates。
    let scored: Vec<Vec<char>> = candidates
        .iter()
        .map(|c| c.text.chars().collect())
        .collect();
    let weights: Vec<f64> = candidates
        .iter()
        .map(|c| (c.full_score - best).exp() / z)
        .collect();

    for (ci, cand) in candidates.iter_mut().enumerate() {
        let chars = scored[ci].clone();
        if chars.len() != syllables.len() {
            continue;
        }
        let spans = segment_nova_sentence(lexicon, syllables, &chars);
        let mut blocks = Vec::with_capacity(spans.len());
        for (start, end) in spans {
            // softmax over sentences：与星语 `nova_lm.cc` 的 `mass[cls] += w` 一致。
            let mut mass: HashMap<String, f64> = HashMap::new();
            let mut shown: HashMap<String, (f64, String)> = HashMap::new();
            for (sc, w) in scored.iter().zip(weights.iter()) {
                if sc.len() != chars.len() || end > sc.len() {
                    continue;
                }
                let part: String = sc[start..end].iter().collect();
                let cls = nova_norm(&part);
                *mass.entry(cls.clone()).or_insert(0.0) += *w;
                let entry = shown.entry(cls).or_insert((-1.0, String::new()));
                if *w > entry.0 {
                    *entry = (*w, part);
                }
            }
            let cur: String = chars[start..end].iter().collect();
            let cls = nova_norm(&cur);
            // 模型整句 softmax 份额只用于「橙块（模型拿不准）」判定，不再作为 UI 百分比显示：
            // 对齐星语 UI，词块与备选统一显示词库词频份额（`span_weights` / `share`），
            // 否则会出现首选显示模型份额 76%、备选显示词库份额 90% 的口径混用。
            let model_share = mass.get(&cls).copied().unwrap_or(0.0);
            // 模型 beam 里与当前写法不同的同音写法，按句子份额从高到低取前几个作备选。
            // 星语原版只取份额最高的 1 个，词库没有同音词的短词（如「动不动」）只剩 1 个备选，
            // 内联备选就永远凑不够数；这里多取几个，内联与浮层都够用。
            let mut alt_writings: Vec<(String, f64)> = mass
                .iter()
                .filter(|(k, _)| **k != cls)
                .map(|(k, v)| {
                    (
                        shown.get(k).map(|(_, t)| t.clone()).unwrap_or_default(),
                        *v,
                    )
                })
                .filter(|(text, _)| {
                    if text.is_empty() || text == &cur {
                        return false;
                    }
                    let span_syllables = &syllables[start..end];
                    // 冷僻读音拼出的模型写法不是真正的同音词；除非词库确实有该编码下的这个词。
                    !alt_uses_rare_reading(reading, span_syllables, text)
                        || lexicon_supports_span(lexicon, span_syllables, text)
                })
                .collect();
            alt_writings.sort_by(|a, b| b.1.total_cmp(&a.1));
            alt_writings.truncate(NOVA_MODEL_ALTERNATIVES);

            // 词频份额：星语 `span_weights` 用同编码候选的相对权重；紫块只在词频也支持别的写法时出现。
            let freq = lexicon_span_shares(lexicon, &syllables[start..end], &chars[start..end]);
            let own_freq = freq.get(&cur).copied();
            let corrected = if end - start == 1 && own_freq.is_none() && !freq.is_empty() {
                true
            } else if let Some(own) = own_freq {
                freq.iter().any(|(text, share)| text != &cur && *share > own)
            } else {
                false
            };

            let mut alternatives: Vec<NovaAlternative> = freq
                .iter()
                .filter(|(text, _)| *text != &cur)
                .map(|(text, share)| NovaAlternative {
                    text: text.clone(),
                    confidence: *share,
                })
                .collect();
            for (alt_text, _model_share) in alt_writings {
                // 模型独有、词库没有同码词条的写法没有词频份额，按 0 显示（与星语模型备选不带 share 一致）。
                let share = freq.get(&alt_text).copied().unwrap_or(0.0);
                if let Some(existing) = alternatives.iter_mut().find(|a| a.text == alt_text) {
                    existing.confidence = existing.confidence.max(share);
                } else {
                    alternatives.push(NovaAlternative {
                        text: alt_text,
                        confidence: share,
                    });
                }
            }
            alternatives.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
            alternatives.truncate(NOVA_ALTERNATIVES_MAX);

            // 对齐星语 `nova_sentences.lua` 的 `measure_block`：词块百分比用当前写法在本段同码词里的
            // 词库份额；词库没有该写法（模型生造/极低频）时记 0。
            let display_share = own_freq.unwrap_or(0.0).clamp(0.0, 1.0);
            blocks.push(NovaBlock {
                text: cur,
                start,
                end,
                confidence: display_share,
                alternatives,
                pinned: false,
                focused: false,
                corrected,
                uncertain: model_share < NOVA_TAU,
            });
        }
        cand.blocks = blocks;
    }
}

/// 前缀 → 下一 token 的 Top-256 对数概率缓存。整句重选与字级 beam 共用；
/// 用 `Arc` 包一层，让命中缓存时只复制一个指针，而不是复制两万多个 `(id, logprob)`。
type LogprobCache = HashMap<Vec<i64>, Arc<Vec<(i64, f64)>>>;

/// 跨击键复用的字级 beam 状态。只有 tree_lm 这类节点句柄稳定的后端会写入。
#[derive(Clone)]
struct PersistentBeam {
    node: usize,
    text: String,
    score: f64,
}

#[derive(Default)]
struct BeamReuseCache {
    context: String,
    epoch: u64,
    beam_width: usize,
    /// 每一步的音节码 + 候选字集合签名；与星语 `beam_step_key` 同用途。
    step_sigs: Vec<String>,
    /// 处理完第 i 个音节之后的 beam；下标 i 对应前缀长度 i，`saved[0]` 是根节点。
    saved: Vec<Vec<PersistentBeam>>,
}

/// 星语 `beam_step_key` 的本地等价：只有这一步的编码与允许字集合完全没变，
/// 上一次算出的 beam 才能跨击键复用。读音先验由 `(code, 字)` 决定，token id 已排序，
/// 所以把三者都写进签名即可覆盖本步全部输入；后续步的变化不会影响本步前缀。
fn beam_step_signature(code: &str, opts: &[(i64, char, f64)]) -> String {
    let mut sig = String::with_capacity(code.len() + 1 + opts.len() * 12);
    sig.push_str(code);
    sig.push('|');
    for (id, ch, prior) in opts {
        sig.push_str(&format!("{}:{:x}:{:x};", id, *ch as u32, prior.to_bits()));
    }
    sig
}

/// 词库整句打分的跨击键复用状态：key 是已经打过分的前缀文本，value 是该前缀在
/// tree_lm 里的持久节点与累计 logprob。下一次击键时，旧前缀只需补最后一个字。
#[derive(Clone)]
struct WordScoreState {
    node: usize,
    score: f64,
    /// 该节点对应的已打分前缀长度（音节数），用于续打分起点。
    len: usize,
}

#[derive(Default)]
struct WordRankCache {
    context: String,
    epoch: u64,
    /// 前缀文本 -> 持久节点与累计分数；跨击键复用词库整句的前缀打分。
    prefixes: HashMap<String, WordScoreState>,
}

/// 词级整句前缀缓存开关（默认开，`NOVA_WORD_REUSE=0` 回退到每轮从根打分）。
fn word_prefix_reuse() -> bool {
    std::env::var("NOVA_WORD_REUSE")
        .map(|v| v != "0")
        .unwrap_or(true)
}

pub struct NovaGenerator {
    config: NovaConfig,
    root: String,
    /// 词级整句候选来自内置词库的音节 Trie（`CompiledLexicon::clone` 只增加引用计数）。
    lexicon: CompiledLexicon,
    /// GPT-2 字对齐路线：自然码双拼码 -> 允许汉字。
    charmap: HashMap<String, HashSet<char>>,
    /// GPT-2 GGUF 词表：`token_id -> 归一化后的 token 文本`。
    vocab: HashMap<i64, String>,
    /// 汉字 -> token id 列表（BERT 风格 `字` 与 `##字` 都可能是同一个字的合法 token）。
    char_tokens: HashMap<char, Vec<i64>>,
    /// `[CLS]` / `<s>` 之类的句首 token id。
    bos_token: Option<i64>,
    /// 进程内打分后端（星语式前缀树）。`Some` 时字对齐 beam 走它，不再经 HTTP；
    /// `None` 时保持原有 HTTP 路径。由宿主显式安装（`with_scorer` / `set_scorer`）。
    scorer: Option<Arc<dyn NovaScorer>>,
    /// 读音先验：`(双拼码, 汉字) -> ln(该读音占该字词频的比例)`，来自星语 `nova_rare.txt`。
    /// 多音字的冷僻读音在这里被压低，是星语准确率的重要来源。
    reading: HashMap<(String, char), f64>,
    /// 跨击键复用的字级 beam（星语 `bpe_saved_dp_`），仅 tree_lm 后端启用。
    beam_reuse: Mutex<BeamReuseCache>,
    /// 跨击键复用的词库整句前缀打分，仅 tree_lm 后端启用。
    word_reuse: Mutex<WordRankCache>,
}

impl NovaGenerator {
    pub fn new(mut config: NovaConfig, lexicon: &CompiledLexicon) -> Result<Self, String> {
        config.clamp();
        let root = llama_native_root_for(&config.api_base, AiProvider::LocalQwen)
            .ok_or_else(|| "Nova 只支持本机回环 llama.cpp 服务（如 http://127.0.0.1:18434/v1）".to_string())?;

        let (charmap, vocab, char_tokens, bos_token) = if config.engine == NovaEngine::Gpt2Charmap {
            let model_path = resolve_nova_model_path(&config)
                .ok_or_else(|| format!("未找到星语 GPT-2 模型 (model = {})", config.model))?;
            let tokens = read_gguf_tokens(&model_path)?;
            let (vocab, char_tokens, bos_token) = build_gpt2_vocab(tokens);
            if char_tokens.is_empty() {
                return Err("GPT-2 GGUF 词表没有可用汉字 token".to_string());
            }
            let charmap_path = if config.charmap_path.trim().is_empty() {
                builtin_model_dir().join("nova-gpt2-v1-charmap.tsv")
            } else {
                PathBuf::from(config.charmap_path.trim())
            };
            let charmap = load_charmap(&charmap_path)?;
            (charmap, vocab, char_tokens, bos_token)
        } else {
            (HashMap::new(), HashMap::new(), HashMap::new(), None)
        };

        Ok(Self {
            config,
            root,
            lexicon: lexicon.clone(),
            charmap,
            vocab,
            char_tokens,
            bos_token,
            scorer: None,
            reading: load_reading_prior(),
            beam_reuse: Mutex::new(BeamReuseCache::default()),
            word_reuse: Mutex::new(WordRankCache::default()),
        })
    }

    /// 安装进程内打分后端（星语式前缀树）。安装后 `Gpt2Charmap` 的字对齐 beam 走它，
    /// 不再经 HTTP，`api_base` 仅保留作兼容展示。
    pub fn with_scorer(mut self, scorer: Arc<dyn NovaScorer>) -> Self {
        self.scorer = Some(scorer);
        self
    }

    /// 在已构造的生成器上替换/移除打分后端。后端一换，旧节点句柄和 beam 缓存全部作废。
    pub fn set_scorer(&mut self, scorer: Option<Arc<dyn NovaScorer>>) {
        self.clear_beam_reuse();
        self.scorer = scorer;
    }

    /// 丢弃跨击键 beam 缓存（换模型 / 换后端 / 显式清理时调用）。
    fn clear_beam_reuse(&self) {
        if let Ok(mut cache) = self.beam_reuse.lock() {
            *cache = BeamReuseCache::default();
        }
        if let Ok(mut cache) = self.word_reuse.lock() {
            *cache = WordRankCache::default();
        }
    }

    /// 开启一次打分会话；tree_lm 树满导致 begin 失败时，安全地 reset 后重试一次。
    ///
    /// 调用方必须保证此刻 worker 上没有别的 generate 在跑（NovaScheduler 单 worker 满足）。
    /// reset 会让上一次的持久节点句柄失效，所以同时清掉所有跨击键缓存。
    fn begin_scorer_with_retry(
        &self,
        scorer: &Arc<dyn NovaScorer>,
        base: &[i64],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Box<dyn NovaScoreSession>, String> {
        for attempt in 0..2 {
            if cancelled() {
                return Err("打分已取消".to_string());
            }
            match scorer.begin(base) {
                Ok(session) => return Ok(session),
                Err(e) if attempt == 0 => {
                    eprintln!("[nova] begin 失败，reset 后重试一次: {e}");
                    scorer.reset();
                    self.clear_beam_reuse();
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("begin 重试后仍失败".to_string())
    }

    /// 是否安装了进程内打分后端。
    pub fn has_scorer(&self) -> bool {
        self.scorer.is_some()
    }

    pub fn config(&self) -> &NovaConfig {
        &self.config
    }

    /// 当前词库能否提供某个音节的候选字（用于启动自检）。
    pub fn syllable_ready(&self, syllable: &str) -> bool {
        !self.lexicon.syllable_trie().exact_lookup(syllable).is_empty()
    }

    /// 词库词跨度表：`spans[i][len-1]` = 从第 i 个音节起、恰好覆盖 len 个音节的词库词
    /// （按代价升序，每长度最多 `WORDS_PER_SPAN` 个）。词级整句搜索与字级 beam graft 共用。
    fn word_spans(&self, syllables: &[String]) -> Vec<Vec<Vec<(String, f32)>>> {
        let n = syllables.len();
        let trie = self.lexicon.syllable_trie();
        let mut spans: Vec<Vec<Vec<(String, f32)>>> = Vec::with_capacity(n);
        for i in 0..n {
            let max_len = MAX_WORD_SYLLABLES.min(n - i);
            let mut per_len: Vec<Vec<(String, f32)>> = Vec::with_capacity(max_len);
            let mut key = String::new();
            for len in 1..=max_len {
                if len > 1 {
                    key.push('\'');
                }
                key.push_str(&syllables[i + len - 1]);
                let mut words: Vec<(String, f32)> = trie
                    .exact_lookup(&key)
                    .iter()
                    .filter_map(|id| {
                        let entry = self.lexicon.get_entry(id)?;
                        if entry.is_english() {
                            return None;
                        }
                        let text = entry.text();
                        if text.chars().count() != len {
                            return None;
                        }
                        Some((text.to_string(), entry.cost()))
                    })
                    .collect();
                words.sort_by(|a, b| a.1.total_cmp(&b.1));
                words.dedup_by(|a, b| a.0 == b.0);
                words.truncate(WORDS_PER_SPAN);
                per_len.push(words);
            }
            spans.push(per_len);
        }
        spans
    }

    /// 按词库音节 Trie 做词级整句搜索，返回 `(整句文本, 词库总代价)`，按代价升序取前 N 条。
    ///
    /// 对应星语 `nova_sentences.lua` 的「每个音节位置查词、用词频做 beam search」：所有候选整句都是
    /// 词库词（含单字词）拼出来的，模型只在这些整句里做重选（`repick`），因此不会凭空拼出生造散字。
    fn word_sentence_candidates(&self, syllables: &[String]) -> Vec<(String, f32)> {
        let n = syllables.len();
        if n == 0 || n > 64 {
            return Vec::new();
        }
        let spans = self.word_spans(syllables);

        // states[pos] = 恰好覆盖前 pos 个音节的路径（文本、累计代价）。
        let mut states: Vec<Vec<(String, f32)>> = vec![Vec::new(); n + 1];
        states[0].push((String::new(), 0.0));
        for i in 0..n {
            if states[i].is_empty() {
                continue;
            }
            states[i].sort_by(|a, b| a.1.total_cmp(&b.1));
            states[i].truncate(WORD_BEAM);
            let active = std::mem::take(&mut states[i]);
            for (len_idx, words) in spans[i].iter().enumerate() {
                if words.is_empty() {
                    continue;
                }
                let target = i + len_idx + 1;
                for (word, wcost) in words {
                    for (prefix, pcost) in &active {
                        let mut text = String::with_capacity(prefix.len() + word.len());
                        text.push_str(prefix);
                        text.push_str(word);
                        states[target].push((text, pcost + wcost));
                    }
                }
            }
        }
        let mut out = std::mem::take(&mut states[n]);
        out.sort_by(|a, b| a.1.total_cmp(&b.1));
        // 同一整句可能由不同切分得到，只保留代价最低的一条。
        let mut seen = HashSet::new();
        out.retain(|(text, _)| seen.insert(text.clone()));
        out.truncate(WORD_SENTENCE_CANDIDATES);
        out
    }

    /// GPT-2 的左侧前缀：`[CLS]` + 可选 `prompt_prefix` 引导串 + 最近 30 个上文汉字（逐字 token）。
    fn gpt2_prefix_tokens(&self, context: &str) -> Vec<i64> {
        let mut prompt = Vec::new();
        if let Some(bos) = self.bos_token {
            prompt.push(bos);
        }
        for ch in self.config.prompt_prefix.trim().chars() {
            if let Some(id) = self.char_tokens.get(&ch).and_then(|ids| ids.first()) {
                prompt.push(*id);
            }
        }
        let tail: Vec<char> = context
            .trim()
            .chars()
            .rev()
            .take(CONTEXT_CHARS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        for ch in tail {
            if let Some(id) = self.char_tokens.get(&ch).and_then(|ids| ids.first()) {
                prompt.push(*id);
            }
        }
        prompt
    }

    /// 把整句文本逐字换成 GPT-2 单字 token；有词表里没有的字时返回 `None`。
    fn gpt2_text_tokens(&self, text: &str) -> Option<Vec<i64>> {
        let mut ids = Vec::with_capacity(text.chars().count());
        for ch in text.chars() {
            let id = self.char_tokens.get(&ch).and_then(|ids| ids.first())?;
            ids.push(*id);
        }
        Some(ids)
    }

    /// 批量预取一组前缀的 Top-256 对数概率（已缓存的跳过），并发发给本机 llama-server。
    /// 束搜索每层、候选打分每批各调用一次，把「每个 token 一次串行 HTTP」变成「一层一次并发」。
    fn prefill_logprobs(&self, prompts: &[Vec<i64>], cache: &mut LogprobCache) {
        let missing: Vec<Vec<i64>> = prompts
            .iter()
            .filter(|p| !cache.contains_key(*p))
            .cloned()
            .collect();
        if missing.is_empty() {
            return;
        }
        // 保持调用方给出的顺序（beam 逐层的前缀连续，llama-server 的 cache_prompt 命中率最高）；
        // 字典序排序会打乱逐层连续性，实测反而更慢。
        let tops = llama_next_token_top_logprobs_batch(
            &self.root,
            &missing,
            self.config.logprob_top_k,
            self.config.timeout_ms,
        );
        for (prompt, tops) in missing.into_iter().zip(tops) {
            cache.insert(prompt, tops);
        }
    }

    /// 取某个 token 前缀之后的 Top-256 对数概率；按前缀缓存，词级候选与字级 beam 共用。
    fn top_logprobs_cached(
        &self,
        prompt: &[i64],
        cache: &mut LogprobCache,
    ) -> Arc<Vec<(i64, f64)>> {
        if let Some(tops) = cache.get(prompt) {
            return Arc::clone(tops);
        }
        let tops = llama_next_token_top_logprobs_batch(
            &self.root,
            std::slice::from_ref(&prompt.to_vec()),
            self.config.logprob_top_k,
            self.config.timeout_ms,
        )
        .pop()
        .unwrap_or_else(|| Arc::new(Vec::new()));
        cache.insert(prompt.to_vec(), Arc::clone(&tops));
        tops
    }

    /// 逐 token 累计整句对数概率：每一步只请求该前缀之后的 Top-256，按前缀缓存避免重复请求。
    fn sentence_logprob(
        &self,
        prefix: &[i64],
        tokens: &[i64],
        cache: &mut LogprobCache,
    ) -> f64 {
        let mut total = 0.0;
        let mut prompt = prefix.to_vec();
        for &target in tokens {
            let tops = self.top_logprobs_cached(&prompt, cache);
            if tops.is_empty() {
                return f64::NEG_INFINITY;
            }
            let lp = tops
                .iter()
                .find(|(id, _)| *id == target)
                .map(|(_, lp)| *lp)
                .unwrap_or_else(|| {
                    tops.iter().map(|(_, lp)| *lp).fold(f64::INFINITY, f64::min) - 1.5
                });
            total += lp;
            prompt.push(target);
        }
        total
    }

    /// 把词级整句候选按模型整句对数概率重排（减去词库代价先验与逐字冷僻度先验）。
    fn rank_word_candidates(
        &self,
        prefix: &[i64],
        candidates: Vec<(String, f32)>,
        syllables: &[String],
        tokenize: impl Fn(&str) -> Option<Vec<i64>>,
        length_ok: impl Fn(&[i64], &str) -> bool,
        mut cache: &mut LogprobCache,
    ) -> Vec<NovaCandidate> {
        let min_cost = candidates
            .iter()
            .map(|c| c.1)
            .fold(f32::INFINITY, f32::min);
        // 每个音节：最常用单字的 cost + 该音节全部单字 cost 表
        let char_tables: Vec<(f32, HashMap<char, f32>)> = syllables
            .iter()
            .map(|syllable| {
                let mut min = f32::INFINITY;
                let mut map: HashMap<char, f32> = HashMap::new();
                for id in self.lexicon.syllable_trie().exact_lookup(syllable).iter() {
                    let Some(entry) = self.lexicon.get_entry(id) else { continue };
                    if entry.is_english() || entry.text().chars().count() != 1 {
                        continue;
                    }
                    let Some(ch) = entry.text().chars().next() else { continue };
                    let cost = entry.cost();
                    if cost < min {
                        min = cost;
                    }
                    map.entry(ch).or_insert(cost);
                }
                (min, map)
            })
            .collect();
        // 先收集所有候选需要的前缀，一批并发预取；sentence_logprob 内部只查缓存。
        let mut tokenized: Vec<(String, f32, Vec<i64>)> = Vec::new();
        let mut prompts: Vec<Vec<i64>> = Vec::new();
        for (text, cost) in candidates.iter() {
            let Some(ids) = tokenize(text) else { continue };
            if ids.is_empty() || !length_ok(&ids, text) {
                continue;
            }
            let mut p = prefix.to_vec();
            for &id in &ids {
                prompts.push(p.clone());
                p.push(id);
            }
            tokenized.push((text.clone(), *cost, ids));
        }
        self.prefill_logprobs(&prompts, &mut cache);

        let mut scored: Vec<(String, f64, f64)> = Vec::new();
        for (text, cost, ids) in tokenized {
            let total = self.sentence_logprob(prefix, &ids, &mut cache);
            if !total.is_finite() {
                continue;
            }
            let char_excess: f64 = text
                .chars()
                .zip(char_tables.iter())
                .filter_map(|(ch, (min, map))| {
                    map.get(&ch)
                        .filter(|_| min.is_finite())
                        .map(|c| (c - min) as f64)
                })
                .sum();
            let rank = total
                - DECODER_PRIOR_WEIGHT * (cost - min_cost) as f64
                - CHAR_PRIOR_WEIGHT * char_excess;
            let avg = total / text.chars().count().max(1) as f64;
            scored.push((text, rank, avg));
        }
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        scored
            .into_iter()
            .map(|(text, _, score)| {
                let full_score = score * text.chars().count().max(1) as f64;
                NovaCandidate {
                    text,
                    score,
                    full_score,
                    syllables: Vec::new(),
                    blocks: Vec::new(),
                }
            })
            .collect()
    }

    /// 进程内版本的词库整句候选重排。先验公式与 HTTP 版 `rank_word_candidates` 完全一致，
    /// 只有 logprob 来源不同（`NovaScorer` 前缀树 vs llama-server Top-256）。
    ///
    /// 24 条整句逐条从头打分会让 tree_lm 为每条句子单独 flush 12 个 token（共 288 次前向），
    /// 是长句末键的主要来源。这里做两层优化：
    /// 1. 同一次生成内按音节位置成批 append（一层一次 24 个 token）；
    /// 2. 跨击键复用树节点：上一条候选整句的前 n-1 个字已经打过分并留在前缀树里，
    ///    下一次击键只需补最后一个字。这是星语词级增量打分的等价实现。
    fn rank_word_candidates_inprocess(
        &self,
        scorer: &Arc<dyn NovaScorer>,
        context: &str,
        candidates: Vec<(String, f32)>,
        syllables: &[String],
        cancelled: &dyn Fn() -> bool,
    ) -> Vec<NovaCandidate> {
        let min_cost = candidates
            .iter()
            .map(|c| c.1)
            .fold(f32::INFINITY, f32::min);
        // 每个音节：最常用单字的 cost + 该音节全部单字 cost 表（与 HTTP 版一致）。
        let char_tables: Vec<(f32, HashMap<char, f32>)> = syllables
            .iter()
            .map(|syllable| {
                let mut min = f32::INFINITY;
                let mut map: HashMap<char, f32> = HashMap::new();
                for id in self.lexicon.syllable_trie().exact_lookup(syllable).iter() {
                    let Some(entry) = self.lexicon.get_entry(id) else {
                        continue;
                    };
                    if entry.is_english() || entry.text().chars().count() != 1 {
                        continue;
                    }
                    let Some(ch) = entry.text().chars().next() else {
                        continue;
                    };
                    let cost = entry.cost();
                    if cost < min {
                        min = cost;
                    }
                    map.entry(ch).or_insert(cost);
                }
                (min, map)
            })
            .collect();

        // (text, cost, char_excess, token_ids)，只保留能逐字映射到 GPT-2 词表的整句。
        let mut pool: Vec<(String, f32, f64, Vec<i64>)> = Vec::with_capacity(candidates.len());
        for (text, cost) in candidates {
            let Some(ids) = self.gpt2_text_tokens(&text) else {
                continue;
            };
            if ids.is_empty() || ids.len() != syllables.len() {
                continue;
            }
            let char_excess: f64 = text
                .chars()
                .zip(char_tables.iter())
                .filter_map(|(ch, (min, map))| {
                    map.get(&ch)
                        .filter(|_| min.is_finite())
                        .map(|c| (c - min) as f64)
                })
                .sum();
            pool.push((text, cost, char_excess, ids));
        }
        if pool.is_empty() {
            return Vec::new();
        }

        let prefix = self.gpt2_prefix_tokens(context);
        let persistent = scorer.supports_persistent_nodes();
        let cache_key = format!(
            "{}|{}",
            scorer.model_id(),
            prefix.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(",")
        );
        let mut session = match self.begin_scorer_with_retry(scorer, &prefix, cancelled) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[nova] 词库整句打分会话创建失败: {e}");
                return Vec::new();
            }
        };
        let epoch = scorer.node_epoch();
        let root = session.root();

        // 取上一次整句得分的前缀；只有同一个模型 / 同一段上文 / 同一个树纪元才有效。
        let cached: Option<HashMap<String, WordScoreState>> = if persistent && word_prefix_reuse() {
            self.word_reuse.lock().ok().and_then(|cache| {
                (cache.context == cache_key && cache.epoch == epoch).then(|| cache.prefixes.clone())
            })
        } else {
            None
        };
        // (会话节点, pool 下标, 累计 logprob, 下一个待打分音节下标)。
        // 缓存按「前缀文本」存，查询从最长可用前缀（L-1）向下回退，命中后从 state.len 层续打分。
        let mut beams: Vec<(usize, usize, f64, usize)> = pool
            .iter()
            .enumerate()
            .map(|(i, (text, _, _, _))| {
                let chars: Vec<char> = text.chars().collect();
                if let Some(map) = cached.as_ref() {
                    for k in (1..chars.len()).rev() {
                        let prefix_text: String = chars[..k].iter().collect();
                        if let Some(state) = map.get(&prefix_text) {
                            if state.len == k {
                                return (state.node, i, state.score, k);
                            }
                        }
                    }
                }
                (root, i, 0.0, 0)
            })
            .collect();
        if std::env::var_os("NOVA_DEBUG_TIMING").is_some() {
            let hits = beams.iter().filter(|b| b.3 > 0).count();
            eprintln!(
                "[nova:word] epoch={} cache={} hits={}/{}",
                epoch,
                cached.is_some(),
                hits,
                beams.len()
            );
        }
        let mut next_prefixes: HashMap<String, WordScoreState> = HashMap::new();

        for pos in 0..syllables.len() {
            if cancelled() {
                return Vec::new();
            }
            // 只有走到这一层的候选才参与本次 append；复用前缀的候选从倒数第二层开始。
            let ready: Vec<usize> = (0..beams.len())
                .filter(|&i| beams[i].3 == pos)
                .collect();
            if ready.is_empty() {
                continue;
            }
            let mut items: Vec<(usize, i64)> = Vec::with_capacity(ready.len());
            let mut lps: Vec<f64> = Vec::with_capacity(ready.len());
            for &bi in &ready {
                let (node, pool_index, _, _) = beams[bi];
                let tok = pool[pool_index].3[pos];
                let lp = match session.logprob(node, &[tok]) {
                    Ok(v) => v.first().copied().unwrap_or(f64::NEG_INFINITY),
                    Err(e) => {
                        eprintln!("[nova] 词库整句 logprob 失败: {e}");
                        return Vec::new();
                    }
                };
                if !lp.is_finite() {
                    return Vec::new();
                }
                lps.push(lp);
                items.push((node, tok));
            }
            let new_nodes = match session.append(&items) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("[nova] 词库整句扩展失败: {e}");
                    return Vec::new();
                }
            };
            for (k, &bi) in ready.iter().enumerate() {
                let new_node = new_nodes[k];
                beams[bi].0 = new_node;
                beams[bi].2 += lps[k];
                beams[bi].3 += 1;
                if persistent && word_prefix_reuse() {
                    let text = &pool[beams[bi].1].0;
                    let chars: Vec<char> = text.chars().collect();
                    let len = beams[bi].3;
                    if len >= 1 && len <= chars.len() {
                        let prefix_text: String = chars[..len].iter().collect();
                        next_prefixes.insert(
                            prefix_text,
                            WordScoreState {
                                node: new_node,
                                score: beams[bi].2,
                                len,
                            },
                        );
                    }
                }
            }
        }

        // 缓存只在整批打分完整结束后写；中途取消 / 失败不污染复用状态。
        if persistent {
            if let Ok(mut cache) = self.word_reuse.lock() {
                cache.context = cache_key;
                cache.epoch = epoch;
                cache.prefixes = next_prefixes;
            }
        }

        for (node, _, _, _) in &beams {
            session.release(*node);
        }

        let mut scored: Vec<(String, f64, f64)> = Vec::with_capacity(beams.len());
        for (_, pool_index, total, _) in beams {
            let (text, cost, char_excess, _) = &pool[pool_index];
            let rank = total
                - DECODER_PRIOR_WEIGHT * (*cost - min_cost) as f64
                - CHAR_PRIOR_WEIGHT * char_excess;
            let avg = total / text.chars().count().max(1) as f64;
            scored.push((text.clone(), rank, avg));
        }
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        scored
            .into_iter()
            .map(|(text, _, score)| NovaCandidate {
                full_score: score * text.chars().count().max(1) as f64,
                score,
                text,
                syllables: Vec::new(),
                blocks: Vec::new(),
            })
            .collect()
    }

    /// 星语 run_bpe_v3 末尾的 1-span 词库词回填：对 top-3 整句，在每个 2~4 音节窗口
    /// 用词库整词替换，生成新整句候选。新句分数 = 基准句分 − 惩罚(排名, 词库代价)，
    /// 只有确实更好（或被词库强支持）的替换才可能冲到前面。纯候选增强，不碰 beam 主流程。
    fn one_span_graft(&self, candidates: &mut Vec<NovaCandidate>, syllables: &[String]) {
        if candidates.is_empty() {
            return;
        }
        let n = syllables.len();
        if n < 2 {
            return;
        }
        let spans = self.word_spans(syllables);
        let base_count = candidates.len().min(3);
        let mut additions: Vec<NovaCandidate> = Vec::new();
        let mut seen: HashSet<String> = candidates.iter().map(|c| c.text.clone()).collect();
        // 每字对应 token id，用于过滤模型无法打分的候选字。
        let token_of = |ch: char| self.char_tokens.get(&ch).and_then(|ids| ids.first()).copied();
        // 每个音节位置的最常用单字代价，用于估算被替换片段的词库代价。
        let min_char_cost: Vec<f32> = syllables
            .iter()
            .map(|s| {
                self.lexicon
                    .syllable_trie()
                    .exact_lookup(s)
                    .iter()
                    .filter_map(|id| self.lexicon.get_entry(id))
                    .filter(|e| !e.is_english() && e.text().chars().count() == 1)
                    .map(|e| e.cost())
                    .fold(f32::INFINITY, f32::min)
            })
            .collect();

        for bi in 0..base_count {
            let base_chars: Vec<char> = candidates[bi].text.chars().collect();
            if base_chars.len() != n {
                continue;
            }
            for i in 0..n {
                // span_matches_pin：我们不改用户已 pin 的块，这里没有 pin 信息，
                // 仅保证替换长度与音节数一致（word_spans 已保证）。
                for (len_idx, words) in spans[i].iter().enumerate().take(3) {
                    let len = len_idx + 2; // L=2..4
                    if i + len > n || words.is_empty() {
                        continue;
                    }
                    for (word, wcost) in words.iter().take(WORDS_PER_SPAN) {
                        let wchars: Vec<char> = word.chars().collect();
                        if wchars.len() != len || wchars == base_chars[i..i + len] {
                            continue;
                        }
                        let mut text: String = base_chars[..i].iter().collect();
                        text.push_str(word);
                        text.extend(base_chars[i + len..].iter());
                        if !seen.insert(text.clone()) {
                            continue;
                        }
                        // 星语 graft 分 = lp − 1.0*bi；lp 是词库词自身的读音分。
                        // 这里用「原句分 − 排名惩罚 − 词库代价项」近似：词库词越冷僻(cost 越高)，
                        // 扣分越多，避免生造词冲顶。分数尺度与候选池一致（平均分）。
                        let mut score = candidates[bi].score - 0.35 * bi as f64;
                        // 词库代价差：被替换 len 个音节的最常用单字代价之和 vs 整词代价。
                        let replaced_cost: f32 = (i..i + len)
                            .map(|k| min_char_cost[k])
                            .fold(0.0f32, |a, b| a + b.min(10.0));
                        score -= (wcost - replaced_cost).max(0.0) as f64 * 0.02;
                        // 词里若有字不在 charmap 词表（模型无法打分），跳过。
                        if wchars.iter().any(|ch| token_of(*ch).is_none()) {
                            continue;
                        }
                        let full = score * n as f64;
                        additions.push(NovaCandidate {
                            text,
                            score,
                            full_score: full,
                            syllables: syllables.to_vec(),
                            blocks: Vec::new(),
                        });
                    }
                }
            }
        }
        candidates.append(&mut additions);
        candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
        candidates.truncate(WORD_SENTENCE_CANDIDATES.max(self.config.beam_width));
    }

    /// 星语 run_bpe_v3 末尾：末音节编码为 `de` 时，在候选池里找仅末字不同的 的/地/得 版本，
    /// 若其分数足够接近 top1，就把 top1 末字纠正过去。只处理末位、且只在 `de` 上触发。
    fn apply_de_rule(&self, candidates: &mut [NovaCandidate], syllables: &[String]) {
        if candidates.is_empty() || syllables.is_empty() || candidates[0].text.chars().count() != syllables.len() {
            return;
        }
        let zrm = ShuangpinScheme::Ziranma.scheme();
        let last_syl = syllables.last().unwrap().as_str();
        let code = zrm
            .and_then(|sc| sc.encode(last_syl))
            .map(|[a, b]| String::from_utf8_lossy(&[a, b]).to_string())
            .unwrap_or_else(|| last_syl.to_string());
        if code != "de" {
            return;
        }
        let top = &candidates[0].text;
        let mut top_chars: Vec<char> = top.chars().collect();
        let last = *top_chars.last().unwrap();
        if last == '地' || last == '得' {
            // 找 top1 分对应的、末字为 的 的版本（星语：de 默认倾向 的，除非模型强推地/得）。
            let mut target: Option<&NovaCandidate> = None;
            for c in candidates.iter().skip(1) {
                let cc: Vec<char> = c.text.chars().collect();
                if cc.len() == top_chars.len()
                    && cc[..cc.len() - 1] == top_chars[..top_chars.len() - 1]
                    && *cc.last().unwrap() == '的'
                {
                    target = Some(c);
                    break;
                }
            }
            if let Some(t) = target {
                // 星语 de_margin：toward 的 需要 >2 nats 才切换，避免误改。
                if t.score > candidates[0].score - 2.0 / top_chars.len().max(1) as f64 {
                    *top_chars.last_mut().unwrap() = '的';
                    let new_text: String = top_chars.into_iter().collect();
                    let first = &mut candidates[0];
                    first.text = new_text;
                    first.full_score = first.score * syllables.len() as f64;
                }
            }
        }
    }

    /// 候选池的统一收尾：回填音节并按词库切词块。
    ///
    /// 两条生成路径都必须走这里。此前只有 `merge_gpt2_candidates`（星语 GPT-2）挂了词块，
    /// Nova Large/Ultra 的 `pinyin_generation` 路径返回的候选 `blocks` 全为空，
    /// UI 只能回退到逐字 span：整词候选 1 秒后就被拆成单字块（见回归测试）。
    fn finalize_candidates(
        &self,
        mut candidates: Vec<NovaCandidate>,
        syllables: &[String],
    ) -> Vec<NovaCandidate> {
        for item in &mut candidates {
            item.syllables = syllables.to_vec();
        }
        attach_nova_blocks(&mut candidates, &self.lexicon, syllables, &self.reading);
        candidates
    }

    /// 统一字级 beam 与词库整句候选的合并：排序 → 按文本去重 → 截断 → 星语后处理 → 重算词块。
    /// 进程内与 HTTP 两条路径都走这里，保证候选池结构一致。
    fn merge_gpt2_candidates(
        &self,
        mut char_out: Vec<NovaCandidate>,
        mut word_out: Vec<NovaCandidate>,
        syllables: &[String],
    ) -> Vec<NovaCandidate> {
        char_out.append(&mut word_out);
        char_out.sort_by(|a, b| b.score.total_cmp(&a.score));
        let mut seen = HashSet::new();
        char_out.retain(|c| seen.insert(c.text.clone()));
        char_out.truncate(WORD_SENTENCE_CANDIDATES.max(self.config.beam_width));
        // 星语 run_bpe_v3 末尾两步候选增强；各自 env 开关，默认关闭便于 A/B。
        if nova_one_span() {
            self.one_span_graft(&mut char_out, syllables);
        }
        if nova_de_rule() {
            self.apply_de_rule(&mut char_out, syllables);
        }
        self.finalize_candidates(char_out, syllables)
    }

    /// 按拼音音节生成整句候选。失败时返回空列表，调用方应回退到规则候选。
    pub fn generate(&self, context: &str, syllables: &[String]) -> Vec<NovaCandidate> {
        self.generate_with_cancel(context, syllables, &|| false)
    }

    /// 与 [`Self::generate`] 相同，但每一层 beam 前检查 `cancelled`，供调度器在更新击键时中断在途生成。
    pub fn generate_with_cancel(
        &self,
        context: &str,
        syllables: &[String],
        cancelled: &dyn Fn() -> bool,
    ) -> Vec<NovaCandidate> {
        self.generate_mixed_with_cancel(context, syllables, &[], cancelled)
    }

    /// 中英混输的分段混合解码：`syllables` 与 `literal_mask` 等长。
    /// `literal_mask[i] == true` 时 `syllables[i]` 是单个 ASCII 字面字符（英文/数字），
    /// 作为固定单候选步注入 charmap beam，原样输出且参与 GPT-2 上下文打分；
    /// 其余位置仍是拼音音节，走 charmap 约束逐字 beam。纯中文传空 `literal_mask`，
    /// 与 [`Self::generate`] 完全等价。
    pub fn generate_mixed(
        &self,
        context: &str,
        syllables: &[String],
        literal_mask: &[bool],
    ) -> Vec<NovaCandidate> {
        self.generate_mixed_with_cancel(context, syllables, literal_mask, &|| false)
    }

    pub fn generate_mixed_with_cancel(
        &self,
        context: &str,
        syllables: &[String],
        literal_mask: &[bool],
        cancelled: &dyn Fn() -> bool,
    ) -> Vec<NovaCandidate> {
        if self.config.engine == NovaEngine::Gpt2Charmap {
            return self.generate_gpt2_charmap_mixed(context, syllables, literal_mask, cancelled);
        }
        self.generate_llm_sentences(context, syllables)
    }

    /// 当前安装的进程内打分后端（调度器用它协作式取消在途推理）。
    pub fn scorer(&self) -> Option<&Arc<dyn NovaScorer>> {
        self.scorer.as_ref()
    }

    /// Nova-1 Large / Ultra（Qwen3 BPE）路线：词库整句候选 + 模型整句对数概率重选。
    fn generate_llm_sentences(&self, context: &str, syllables: &[String]) -> Vec<NovaCandidate> {
        if syllables.len() < self.config.min_syllables || syllables.len() > self.config.max_syllables {
            return Vec::new();
        }
        let candidates = self.word_sentence_candidates(syllables);
        if candidates.is_empty() {
            return Vec::new();
        }
        let mut prefix_text = self.config.prompt_prefix.clone();
        let tail: String = context
            .trim()
            .chars()
            .rev()
            .take(CONTEXT_CHARS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        prefix_text.push_str(&tail);
        let mut prefix =
            match llama_tokenize_text(&self.root, &prefix_text, self.config.timeout_ms) {
                Ok(ids) => ids,
                Err(_) => return Vec::new(),
            };
        if prefix.is_empty() {
            prefix = match llama_tokenize_text(&self.root, " ", self.config.timeout_ms) {
                Ok(ids) if !ids.is_empty() => ids,
                _ => return Vec::new(),
            };
        }
        let mut cache: LogprobCache = HashMap::new();
        let out = self.rank_word_candidates(
            &prefix,
            candidates,
            syllables,
            |text| llama_tokenize_text(&self.root, text, self.config.timeout_ms).ok(),
            |_ids, text| text.chars().count() == syllables.len(),
            &mut cache,
        );
        // Nova Large/Ultra 也必须挂词块，否则 UI 回退成逐字 span，整词候选会被拆开。
        self.finalize_candidates(out, syllables)
    }

    /// 星语式 GPT-2 路线：charmap 约束的逐字 beam 为主路径，词库整句候选作为补充，统一按整句 logprob 重选。
    /// 混输时 `literal_mask` 标记英文/数字字面字符，作为固定单候选步注入 beam。
    fn generate_gpt2_charmap_mixed(
        &self,
        context: &str,
        syllables: &[String],
        literal_mask: &[bool],
        cancelled: &dyn Fn() -> bool,
    ) -> Vec<NovaCandidate> {
        if syllables.len() < self.config.min_syllables || syllables.len() > self.config.max_syllables {
            return Vec::new();
        }
        // 混输时词库整句候选会跳过英文段、产生不完整的中文串，直接让位给字面步 beam。
        let has_literal = literal_mask.iter().any(|&b| b);
        let word_candidates = if has_literal {
            Vec::new()
        } else {
            self.word_sentence_candidates(syllables)
        };
        // 进程内前缀树路径（星语式）：不依赖 llama-server，整句 beam 一次会话内完成。
        // 与 HTTP 回退路径一样合并词库整句候选，只在打分后端上有别，候选池结构完全一致。
        if let Some(scorer) = &self.scorer {
            // tree_lm 的前缀树在一次整句生成内复用（字级 beam 与 24 条词库整句共享根前缀），
            // 生成结束后由下一次生成开头的 reset 统一回收；llama.cpp 后端为空操作。
            if cancelled() {
                return Vec::new();
            }
            let timing = std::env::var_os("NOVA_DEBUG_TIMING").is_some();
            let t0 = std::time::Instant::now();
            let word_candidate_count = word_candidates.len();
            let mut char_out =
                self.char_beam_inprocess_mixed(scorer, context, syllables, literal_mask, cancelled);
            let t1 = std::time::Instant::now();
            let mut word_out = self.rank_word_candidates_inprocess(
                scorer,
                context,
                word_candidates.clone(),
                syllables,
                cancelled,
            );
            let t2 = std::time::Instant::now();
            // tree_lm 可能在打分中途撞到节点上限：append 失败后两条路径都会返回空。
            // 这时清树再从零算一次，避免整句概率变成 0%、用户要退格碰运气才恢复。
            // 取消时不重试：新击键已经到来，旧帧的结果本来就要丢弃。
            if !cancelled()
                && word_candidate_count > 0
                && (char_out.is_empty() || word_out.is_empty())
            {
                eprintln!(
                    "[nova] 整句打分为空（char={} word={}），reset 后重试一次",
                    char_out.len(),
                    word_out.len()
                );
                scorer.reset();
                self.clear_beam_reuse();
                char_out = self.char_beam_inprocess_mixed(
                    scorer,
                    context,
                    syllables,
                    literal_mask,
                    cancelled,
                );
                word_out = self.rank_word_candidates_inprocess(
                    scorer,
                    context,
                    word_candidates,
                    syllables,
                    cancelled,
                );
            }
            if timing {
                eprintln!(
                    "[nova:time] syllables={} char_beam={:.1}ms word_rank={:.1}ms candidates={}",
                    syllables.len(),
                    t1.duration_since(t0).as_secs_f64() * 1e3,
                    t2.duration_since(t1).as_secs_f64() * 1e3,
                    word_candidate_count
                );
            }
            return self.merge_gpt2_candidates(char_out, word_out, syllables);
        }
        // 旧 HTTP 后端不支持字面步 beam；混输时安全回退给规则引擎，避免把英文当拼音解。
        if has_literal {
            return Vec::new();
        }
        let prefix = self.gpt2_prefix_tokens(context);
        // 词级候选与字级 beam 共用同一份 Top-256 前缀缓存，避免重复 HTTP 请求。
        let mut cache: LogprobCache = HashMap::new();
        let char_out = self.char_beam_candidates(&prefix, syllables, &mut cache);
        let word_out = self.rank_word_candidates(
            &prefix,
            word_candidates,
            syllables,
            |text| self.gpt2_text_tokens(text),
            |ids, _text| ids.len() == syllables.len(),
            &mut cache,
        );
        self.merge_gpt2_candidates(char_out, word_out, syllables)
    }

    /// 词库里该音节最高频的一批单字（charmap 缺失时的兜底）。
    fn syllable_chars(&self, syllable: &str) -> HashSet<char> {
        let mut chars: Vec<(char, f32)> = self
            .lexicon
            .syllable_trie()
            .exact_lookup(syllable)
            .iter()
            .filter_map(|id| {
                let entry = self.lexicon.get_entry(id)?;
                if entry.is_english() || entry.text().chars().count() != 1 {
                    return None;
                }
                entry.text().chars().next().map(|ch| (ch, entry.cost()))
            })
            .collect();
        chars.sort_by(|a, b| a.1.total_cmp(&b.1));
        chars.truncate(self.config.top_chars_per_syllable);
        chars.into_iter().map(|(ch, _)| ch).collect()
    }

    /// 星语式字对齐束搜索（主路径）：charmap 决定每个双拼码能选哪些字，GPT-2 的 top logprobs 决定句子概率。
    fn char_beam_candidates(
        &self,
        prefix: &[i64],
        syllables: &[String],
        cache: &mut LogprobCache,
    ) -> Vec<NovaCandidate> {
        if syllables.len() < self.config.min_syllables || syllables.len() > self.config.max_syllables {
            return Vec::new();
        }
        let zrm = ShuangpinScheme::Ziranma.scheme();
        let codes: Vec<String> = syllables
            .iter()
            .map(|s| {
                zrm.and_then(|sc| sc.encode(s))
                    .map(|[a, b]| String::from_utf8_lossy(&[a, b]).to_string())
                    .unwrap_or_else(|| s.clone())
            })
            .collect();
        // 每个音节允许的单字 token 只算一次；charmap 缺失时退回词库该音节的高频单字。
        let allowed: Vec<HashSet<i64>> = codes
            .iter()
            .zip(syllables.iter())
            .map(|(code, syllable)| {
                let chars: HashSet<char> = self
                    .charmap
                    .get(code.as_str())
                    .cloned()
                    .unwrap_or_else(|| self.syllable_chars(syllable));
                chars
                    .iter()
                    .filter_map(|ch| self.char_tokens.get(ch).and_then(|ids| ids.first()).copied())
                    .collect()
            })
            .collect();

        let mut beams = vec![Beam {
            tokens: Vec::new(),
            text: String::new(),
            syllable_index: 0,
            score: 0.0,
        }];
        while beams.iter().any(|b| b.syllable_index < syllables.len()) {
            // 一层内所有 beam 的前缀一次性并发预取（服务端需 -np 4 以上）。
            let prompts: Vec<Vec<i64>> = beams
                .iter()
                .filter(|b| b.syllable_index < syllables.len())
                .map(|b| {
                    let mut p = prefix.to_vec();
                    p.extend_from_slice(&b.tokens);
                    p
                })
                .collect();
            self.prefill_logprobs(&prompts, cache);
            let mut next = Vec::with_capacity(beams.len() * 32);
            for beam in &beams {
                if beam.syllable_index >= syllables.len() {
                    next.push(beam.clone());
                    continue;
                }
                let allowed_ids = &allowed[beam.syllable_index];
                if allowed_ids.is_empty() {
                    return Vec::new();
                }
                let mut full_prompt = prefix.to_vec();
                full_prompt.extend_from_slice(&beam.tokens);
                let tops = self.top_logprobs_cached(&full_prompt, cache);
                if tops.is_empty() {
                    return Vec::new();
                }
                for &(id, lp) in tops.iter() {
                    if !allowed_ids.contains(&id) || !lp.is_finite() {
                        continue;
                    }
                    let Some(ch) = self.vocab.get(&id).and_then(|s| s.chars().next()) else {
                        continue;
                    };
                    let mut tokens = beam.tokens.clone();
                    tokens.push(id);
                    let mut text = beam.text.clone();
                    text.push(ch);
                    next.push(Beam {
                        tokens,
                        text,
                        syllable_index: beam.syllable_index + 1,
                        score: beam.score + lp,
                    });
                }
            }
            if next.is_empty() {
                return Vec::new();
            }
            next.sort_by(|a, b| b.score.total_cmp(&a.score));
            next.truncate(self.config.beam_width);
            beams = next;
        }

        let mut out: Vec<NovaCandidate> = beams
            .into_iter()
            .filter(|b| b.syllable_index == syllables.len())
            .map(|b| NovaCandidate {
                score: b.score / syllables.len() as f64,
                full_score: b.score,
                text: b.text,
                syllables: syllables.to_vec(),
                blocks: Vec::new(),
            })
            .collect();
        out.sort_by(|a, b| b.score.total_cmp(&a.score));
        out.dedup_by(|a, b| a.text == b.text);
        // 词块由 merge_gpt2_candidates 基于「字级 beam + 词级整句」完整候选池统一附加。
        out
    }

    /// 进程内前缀树字对齐束搜索（方案 A 产品路径，与星语 `nova_lm` 对齐）。
    ///
    /// 与 HTTP 版的差别：
    /// - 每个前缀只前向一次并保留 KV（前缀树），不做 Top-256 截断——全词表精确 logprob；
    /// - 叠加读音先验 `0.5 * ln P(读音 | 字)`（星语 `reading_weight`）；
    /// - 一层内所有扩展合成一次 `append`，紧接着读完每个新节点的 logprob，再进入下一层；
    /// - tree_lm 后端额外照搬星语 `bpe_saved_dp_` / `beam_step_key`：跨击键复用未变前缀的
    ///   beam 节点，长句只算新增的尾部。
    ///
    /// 这是 PC 原型 eval1 全量 v1 81.67% / Lite 78.68% 的直接产品化实现。
    /// 星语式字对齐束搜索（进程内前缀树）：charmap 决定每个双拼码能选哪些字，GPT-2 的 logprob 决定句子概率。
    /// `literal_mask[i]` 为真时把 `syllables[i]` 当作固定的单个 ASCII 字面字符（单候选步），而不是拼音音节。
    fn char_beam_inprocess_mixed(
        &self,
        scorer: &Arc<dyn NovaScorer>,
        context: &str,
        syllables: &[String],
        literal_mask: &[bool],
        cancelled: &dyn Fn() -> bool,
    ) -> Vec<NovaCandidate> {
        if syllables.is_empty() {
            return Vec::new();
        }
        let base = self.gpt2_prefix_tokens(context);
        let persistent = scorer.supports_persistent_nodes();
        // 星语 run_bpe_v3: BEAM = max(4, min(beam_w, cap))，默认 cap=8。
        // NOVA_BPE_BEAM_CAP=0 时恢复 beam_width（20）；设 12 可回到旧上限。
        let beam_width = {
            let cap = nova_bpe_beam_cap();
            if cap > 0 {
                self.config.beam_width.max(4).min(cap)
            } else {
                self.config.beam_width
            }
        };
        let graft = std::env::var("NOVA_LEX_GRAFT")
            .ok()
            .map(|v| v != "0")
            .unwrap_or(true);
        let rd_weight = reading_weight();
        let cache_key = format!(
            "{}|{}|g{}|w{}",
            scorer.model_id(),
            base.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(","),
            graft as u8,
            rd_weight.to_bits()
        );
        // begin 可能因前缀树容量不足而 truncate + epoch++，必须在 begin 之后再读 epoch，
        // 否则会拿旧纪元的节点句柄去读已经被回收的 KV。
        let mut session = match self.begin_scorer_with_retry(scorer, &base, cancelled) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[nova] 进程内打分会话创建失败: {e}");
                return Vec::new();
            }
        };
        let epoch = scorer.node_epoch();

        let zrm = ShuangpinScheme::Ziranma.scheme();
        // 每个音节的允许字：token id + 字；读音先验按双拼码查表。
        // 字面段（英文/数字）用单候选步：原样输出该 ASCII 字符，不查 charmap、不增加分支，
        // 但它的 GPT-2 token 会正常参与打分，使中文段能根据英文上下文选字。
        let steps: Vec<(String, Vec<(i64, char, f64)>)> = syllables
            .iter()
            .enumerate()
            .map(|(i, syllable)| {
                if literal_mask.get(i).copied().unwrap_or(false) {
                    let ch = syllable.chars().next().unwrap_or(' ');
                    // 中文 BERT 词表只有小写 ASCII 单字符 token；用小写查 token id 供 GPT-2 打分，
                    // 但输出字符 `ch` 保留规范大小写（如 Rust/API），按原样拼回候选文本。
                    let token_ch = ch.to_ascii_lowercase();
                    let opts: Vec<(i64, char, f64)> = self
                        .char_tokens
                        .get(&token_ch)
                        .and_then(|ids| ids.first())
                        .map(|&id| vec![(id, ch, 0.0)])
                        .unwrap_or_default();
                    return (format!("L{ch}"), opts);
                }
                let code = zrm
                    .and_then(|sc| sc.encode(syllable))
                    .map(|[a, b]| String::from_utf8_lossy(&[a, b]).to_string())
                    .unwrap_or_else(|| syllable.clone());
                let chars: HashSet<char> = self
                    .charmap
                    .get(&code)
                    .cloned()
                    .unwrap_or_else(|| self.syllable_chars(syllable));
                let mut opts: Vec<(i64, char, f64)> = chars
                    .into_iter()
                    .filter_map(|ch| {
                        let id = *self.char_tokens.get(&ch)?.first()?;
                        let prior = self.reading.get(&(code.clone(), ch)).copied().unwrap_or(0.0);
                        Some((id, ch, prior))
                    })
                    .collect();
                opts.sort_by_key(|(id, _, _)| *id);
                (code, opts)
            })
            .collect();
        let step_sigs: Vec<String> = steps
            .iter()
            .map(|(code, opts)| beam_step_signature(code, opts))
            .collect();

        // 星语式词库 graft：每个音节位置，收集「从这里起、覆盖 2~4 个音节的词库词」的首字 token。
        // 剪枝时为这些首字保留少量保护名额，避免它们被高分单字路径挤掉、整词连不起来。
        // 默认开启；NOVA_LEX_GRAFT=0 时全集为空，行为与旧基线完全一致。
        let prot_tokens: Vec<HashSet<i64>> = if graft {
            self.word_spans(syllables)
                .iter()
                .map(|per_len| {
                    let mut set = HashSet::new();
                    // per_len[0] 是单字词；星语 run_bpe_v3 的 prot_at 只查 L=2..=4。
                    for words in per_len.iter().skip(1).take(3) {
                        for (word, _) in words {
                            if let Some(ch) = word.chars().next() {
                                if let Some(&id) =
                                    self.char_tokens.get(&ch).and_then(|ids| ids.first())
                                {
                                    set.insert(id);
                                }
                            }
                        }
                    }
                    set
                })
                .collect()
        } else {
            vec![HashSet::new(); syllables.len()]
        };

        // 星语式前缀复用：签名前缀相同、模型/上下文/beam 宽/树纪元一致时，
        // 从缓存里恢复第 lcp 步之后的 beam，只重算尾部。llama.cpp 的节点句柄不跨会话稳定，
        // 因此只对 tree_lm 这类持久前缀树后端启用。
        let mut reuse = 0usize;
        let mut saved: Vec<Vec<PersistentBeam>> = Vec::new();
        let mut sigs: Vec<String> = Vec::new();
        if persistent {
            if let Ok(cache) = self.beam_reuse.lock() {
                if cache.context == cache_key
                    && cache.epoch == epoch
                    && cache.beam_width == beam_width
                {
                    let mut lcp = 0usize;
                    while lcp < step_sigs.len()
                        && lcp < cache.step_sigs.len()
                        && cache.step_sigs[lcp] == step_sigs[lcp]
                        && lcp < cache.saved.len()
                        && !cache.saved[lcp].is_empty()
                    {
                        lcp += 1;
                    }
                    // 星语只在 lcp >= 6 时启用复用；这里签名比它更严格（含完整候选 token 集合），
                    // 但仍保留同一门槛，避免短句上复用刚算完、还没稳定的前缀。
                    if lcp >= 6 {
                        reuse = lcp;
                        saved = cache.saved[..=reuse].to_vec();
                        sigs = cache.step_sigs[..reuse].to_vec();
                    }
                }
            }
        }
        if std::env::var_os("NOVA_DEBUG_TIMING").is_some() {
            eprintln!(
                "[nova:beam] epoch={} reuse={}/{} persistent={}",
                epoch,
                reuse,
                steps.len(),
                persistent
            );
        }
        let root = session.root();
        if reuse == 0 {
            saved = vec![vec![PersistentBeam {
                node: root,
                text: String::new(),
                score: 0.0,
            }]];
            sigs.clear();
        }
        // beam 状态：(会话节点句柄, 已生成文本, 累计分数)。
        let mut beams: Vec<(usize, String, f64)> = saved[reuse]
            .iter()
            .map(|b| (b.node, b.text.clone(), b.score))
            .collect();

        for step_idx in reuse..steps.len() {
            if cancelled() {
                return Vec::new();
            }
            let (_, opts) = &steps[step_idx];
            if opts.is_empty() {
                return Vec::new();
            }
            let targets: Vec<i64> = opts.iter().map(|(id, _, _)| *id).collect();

            // 1) 逐节点读该行 logits 对当前音节所有候选字的精确 logprob。
            //    恢复的旧节点早已 flush，`score_dot` 与它在这次生成里算出的值一致。
            let mut per_node_lp: Vec<Vec<f64>> = Vec::with_capacity(beams.len());
            for (node, _, _) in &beams {
                match session.logprob(*node, &targets) {
                    Ok(v) => per_node_lp.push(v),
                    Err(e) => {
                        eprintln!("[nova] 进程内 logprob 失败: {e}");
                        return Vec::new();
                    }
                }
            }

            // 2) 汇总所有 (父 beam, 候选字) 分数 = 累计分 + logprob + 读音先验。
            //    候选元组：(分数, 父 beam 下标, 候选字下标, 是否词库词首字)。
            let mut candidates: Vec<(f64, usize, usize, bool)> = Vec::new();
            for (bi, (_, _, score)) in beams.iter().enumerate() {
                let lprow = &per_node_lp[bi];
                for (oi, &(id, _, prior)) in opts.iter().enumerate() {
                    let lp = lprow[oi];
                    if !lp.is_finite() {
                        continue;
                    }
                    // 星语 `is_prot = (hi < 4 && prot_tids.count(opt.tid))`：
                    // 只在前 4 个父 beam 上给词库词首字保留名额，避免保护名额被摊薄到整层。
                    let prot = bi < 4 && prot_tokens[step_idx].contains(&id);
                    candidates.push((*score + lp + rd_weight * prior, bi, oi, prot));
                }
            }
            if candidates.is_empty() {
                return Vec::new();
            }
            candidates.sort_by(|a, b| a.0.total_cmp(&b.0).reverse());
            let width = beam_width;
            // 星语剪枝：先按分数保留 width 个不同文本；再看被截断的部分，
            // 最多补 GRAFT_PROT_SLOTS 个词库词首字，总数不超过 width + GRAFT_PROT_SLOTS。
            // 关闭 graft 时保持基线行为：直接取前 width 个（含原有重复文本路径）。
            let candidates = if graft {
                let mut kept: Vec<(f64, usize, usize, bool)> =
                    Vec::with_capacity(width + GRAFT_PROT_SLOTS);
                let mut seen_text: HashSet<String> = HashSet::new();
                let mut n_prot = 0usize;
                for c in candidates {
                    let mut text = beams[c.1].1.clone();
                    text.push(opts[c.2].1);
                    if seen_text.contains(&text) {
                        continue;
                    }
                    if kept.len() < width {
                        seen_text.insert(text);
                        kept.push(c);
                    } else if c.3 && n_prot < GRAFT_PROT_SLOTS {
                        seen_text.insert(text);
                        kept.push(c);
                        n_prot += 1;
                    }
                    if kept.len() >= width + GRAFT_PROT_SLOTS {
                        break;
                    }
                }
                kept
            } else {
                candidates.into_iter().take(width).collect()
            };

            // 3) 批量 append：一次前向出这一批新节点。
            let append_items: Vec<(usize, i64)> = candidates
                .iter()
                .map(|(_, bi, oi, _)| (beams[*bi].0, opts[*oi].0))
                .collect();
            let new_nodes = match session.append(&append_items) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("[nova] 进程内扩展失败: {e}");
                    return Vec::new();
                }
            };

            // 4) 生成新 beam；未被继承的旧节点释放，避免 seq 泄漏。
            let old_nodes: Vec<usize> = beams.iter().map(|(n, _, _)| *n).collect();
            let mut incoming: HashSet<usize> = HashSet::new();
            let mut next_beams: Vec<(usize, String, f64)> = Vec::with_capacity(candidates.len());
            for ((score, bi, oi, _), new_node) in candidates.into_iter().zip(new_nodes) {
                incoming.insert(bi);
                let ch = opts[oi].1;
                let mut text = beams[bi].1.clone();
                text.push(ch);
                next_beams.push((new_node, text, score));
            }
            for (i, node) in old_nodes.into_iter().enumerate() {
                if !incoming.contains(&i) {
                    session.release(node);
                }
            }
            beams = next_beams;
            saved.push(
                beams
                    .iter()
                    .map(|(node, text, score)| PersistentBeam {
                        node: *node,
                        text: text.clone(),
                        score: *score,
                    })
                    .collect(),
            );
            sigs.push(step_sigs[step_idx].clone());
        }

        // 缓存只在整条 beam 完整算完后写；中途取消 / 失败不污染复用状态。
        if persistent {
            if let Ok(mut cache) = self.beam_reuse.lock() {
                cache.context = cache_key;
                cache.epoch = epoch;
                cache.beam_width = beam_width;
                cache.step_sigs = sigs;
                cache.saved = saved;
            }
        }

        // 词级整句打分紧接着还要用同一后端；先归还字级 beam 的 KV，避免 llama.cpp 的 seq 池被占满。
        // tree_lm 的 release 是空操作，持久节点要留给下一次击键复用。
        for (node, _, _) in &beams {
            session.release(*node);
        }

        let mut out: Vec<NovaCandidate> = beams
            .into_iter()
            .map(|(_, text, score)| NovaCandidate {
                score: score / syllables.len() as f64,
                full_score: score,
                text,
                syllables: syllables.to_vec(),
                blocks: Vec::new(),
            })
            .collect();
        out.sort_by(|a, b| b.score.total_cmp(&a.score));
        out.dedup_by(|a, b| a.text == b.text);
        // 词块由 merge_gpt2_candidates 基于「字级 beam + 词级整句」完整候选池统一附加。
        out
    }
}

/// Nova 异步调度器：击键线程只提交请求，整句打分在后台线程执行，结果写缓存后通过回调唤醒候选刷新。
///
/// 与 HTTP 重排一样，迟到的旧结果会被丢弃；`result_pending()` 供宿主决定是否等待刷新。
pub struct NovaScheduler {
    inner: Arc<NovaInner>,
    /// Sender 必须由调度器（而非 inner）持有：worker 持有 Arc<NovaInner> 并阻塞在 rx.recv()。
    /// 若 tx 放在 inner 里，worker 自己就攥着 Sender，channel 永不关闭，worker 永不退出，
    /// 于是 generator → scorer → llama 上下文永远不释放（卸载 Nova 后内存卡在高位、线程泄漏）。
    /// 调度器 drop 时 tx 随之 drop → rx.recv() 返回 Err → worker 退出 → 释放 generator。
    tx: mpsc::Sender<NovaMessage>,
}

struct NovaJob {
    gen_id: u64,
    cache_key: String,
    context: String,
    syllables: Vec<String>,
    /// 与 syllables 等长；true 表示该位是英文/数字字面字符（分段混合解码）。
    literal_mask: Vec<bool>,
}

enum NovaMessage {
    Job(NovaJob),
    Cancel,
    /// 等 worker 手上的生成结束后再重置前缀树；调用方会等回执，避免节点句柄失效。
    Reset(mpsc::Sender<()>),
}

struct NovaInner {
    generator: Arc<NovaGenerator>,
    /// tree_lm 的节点跨击键稳定：逐键顺序计算以建立增量缓存，旧结果只丢弃、不打断推理。
    persistent: bool,
    generation: AtomicU64,
    pending: Mutex<Option<u64>>,
    cache: Mutex<HashMap<String, Vec<NovaCandidate>>>,
    /// 最近一次写入结果缓存的 key（context + 音节序列）。评测逐键模式用它确定性地
    /// 判断「末键结果是否已就绪」，避免被中间帧的 notify/pending 间歇误判。
    last_written_key: Mutex<Option<String>>,
    notify: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// 只能在 worker 线程里、且当前没有 `generate_with_cancel` 在跑时调用。
/// 这条约束保证 tree_lm 的持久节点句柄不会在推理途中被 reset 掉。
fn reset_prefix_tree(inner: &NovaInner) {
    inner.generation.fetch_add(1, Ordering::SeqCst);
    if let Some(scorer) = inner.generator.scorer() {
        scorer.cancel();
        scorer.reset();
    }
    inner.generator.clear_beam_reuse();
    if let Ok(mut cache) = inner.cache.lock() {
        cache.clear();
    }
    if let Ok(mut pending) = inner.pending.lock() {
        pending.take();
    }
}

impl NovaScheduler {
    pub fn new(generator: NovaGenerator) -> Self {
        let (tx, rx) = mpsc::channel::<NovaMessage>();
        let persistent = generator
            .scorer()
            .map(|s| s.supports_persistent_nodes())
            .unwrap_or(false);
        let inner = Arc::new(NovaInner {
            generator: Arc::new(generator),
            persistent,
            generation: AtomicU64::new(0),
            pending: Mutex::new(None),
            cache: Mutex::new(HashMap::new()),
            last_written_key: Mutex::new(None),
            notify: Mutex::new(None),
        });
        let worker_inner = Arc::clone(&inner);
        // 仅 NOVA_STREAMING=0（非逐键增量调度）时使用的 debounce：连续击键时不在中途
        // 每一帧都跑整句模型，等安静一小段再算最后一帧。默认 streaming 模式不走此分支，
        // 故调 NOVA_DEBOUNCE_MS 对默认路径无影响。
        let debounce = std::env::var("NOVA_DEBOUNCE_MS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(120);
        // NOVA_STREAMING=1：逐键立即计算，不折叠中间帧，让跨击键 beam 缓存逐键建立，
        // 末键只算新增尾部（对齐星语把计算摊进每次按键的做法）。仅对持久后端有意义。
        let streaming = nova_streaming();
        std::thread::spawn(move || {
            'outer: while let Ok(message) = rx.recv() {
                let mut job = match message {
                    NovaMessage::Job(job) => job,
                    NovaMessage::Cancel => {
                        if let Ok(mut pending) = worker_inner.pending.lock() {
                            pending.take();
                        }
                        continue;
                    }
                    NovaMessage::Reset(reply) => {
                        reset_prefix_tree(&worker_inner);
                        let _ = reply.send(());
                        continue;
                    }
                };
                // 两种后端都 debounce 到最后一帧，避免连续击键排队。区别在于：
                // - llama.cpp 节点不跨会话稳定，旧任务直接在层间取消；
                // - tree_lm 的在途任务照常算完并写增量缓存，生成器从能复用的最长前缀补齐到最新一击。
                // streaming 模式跳过折叠，逐键立即计算以逐键建立前缀缓存（末键延迟摊平）。
                if !streaming {
                    let quiet_until = Instant::now() + Duration::from_millis(debounce);
                    loop {
                        let remaining = quiet_until.saturating_duration_since(Instant::now());
                        match rx.recv_timeout(remaining) {
                            Ok(NovaMessage::Job(next)) => {
                                job = next;
                            }
                            Ok(NovaMessage::Cancel) => {
                                if let Ok(mut pending) = worker_inner.pending.lock() {
                                    pending.take();
                                }
                            }
                            Ok(NovaMessage::Reset(reply)) => {
                                reset_prefix_tree(&worker_inner);
                                let _ = reply.send(());
                                continue 'outer;
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => break,
                            Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        }
                    }
                }
                // 启动前把已排队的消息折叠到最新一帧：旧帧的结果必然被 generation 丢弃，
                // 逐帧跑完只会让末键结果排队延后（长句体感「打完 1~2 秒后才刷新替换」）。
                // 队列空闲时仍逐键计算，保留前缀树逐帧预热；worker 落后时才合并。
                // Reset 必须按队列顺序立即执行，不能被合并掉。
                let mut newest_job = Some(job);
                loop {
                    match rx.try_recv() {
                        Ok(NovaMessage::Job(next)) => newest_job = Some(next),
                        Ok(NovaMessage::Cancel) => {
                            if let Ok(mut pending) = worker_inner.pending.lock() {
                                pending.take();
                            }
                        }
                        Ok(NovaMessage::Reset(reply)) => {
                            reset_prefix_tree(&worker_inner);
                            let _ = reply.send(());
                            newest_job = None;
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => return,
                    }
                }
                let job = match newest_job {
                    Some(job) => job,
                    None => continue,
                };
                if worker_inner.generation.load(Ordering::SeqCst) != job.gen_id {
                    continue;
                }
                let cancelled = || {
                    !worker_inner.persistent
                        && worker_inner.generation.load(Ordering::SeqCst) != job.gen_id
                };
                let result = worker_inner.generator.generate_mixed_with_cancel(
                    &job.context,
                    &job.syllables,
                    &job.literal_mask,
                    &cancelled,
                );
                if worker_inner.generation.load(Ordering::SeqCst) != job.gen_id {
                    continue;
                }
                if let Ok(mut cache) = worker_inner.cache.lock() {
                    if cache.len() > 128 {
                        cache.clear();
                    }
                    cache.insert(job.cache_key.clone(), result);
                }
                if let Ok(mut last) = worker_inner.last_written_key.lock() {
                    *last = Some(job.cache_key.clone());
                }
                if let Ok(mut pending) = worker_inner.pending.lock() {
                    if pending.as_ref() == Some(&job.gen_id) {
                        pending.take();
                    }
                }
                let callback = worker_inner
                    .notify
                    .lock()
                    .ok()
                    .and_then(|guard| guard.clone());
                if let Some(callback) = callback {
                    callback();
                }
            }
        });
        Self { inner, tx }
    }

    pub fn config(&self) -> &NovaConfig {
        self.inner.generator.config()
    }

    /// 结果写缓存后调用的 UI 唤醒回调（Windows TSF 复用 WM_APP_AI_READY）。
    pub fn set_notify_callback(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut guard) = self.inner.notify.lock() {
            *guard = Some(callback);
        }
    }

    /// 诊断：当前调度器是否已装 UI 唤醒回调（用于验证调度器重建后回调未丢失）。
    pub fn has_notify_callback(&self) -> bool {
        self.inner.notify.lock().map(|g| g.is_some()).unwrap_or(false)
    }

    pub fn result_pending(&self) -> bool {
        self.inner
            .pending
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    /// 最近一次写入结果缓存的 key（context + 音节序列）。评测逐键模式用它判断
    /// 末键结果是否已就绪：只有 last_written_key 与末键请求的 key 一致才算完成。
    pub fn last_written_key(&self) -> Option<String> {
        self.inner.last_written_key.lock().ok().and_then(|g| g.clone())
    }

    pub fn cancel_pending(&self) {
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(scorer) = self.inner.generator.scorer() {
            scorer.cancel();
        }
        if let Ok(mut pending) = self.inner.pending.lock() {
            pending.take();
        }
        let _ = self.tx.send(NovaMessage::Cancel);
    }

    pub fn clear_cache(&self) {
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(scorer) = self.inner.generator.scorer() {
            scorer.cancel();
        }
        if let Ok(mut cache) = self.inner.cache.lock() {
            cache.clear();
        }
        if let Ok(mut pending) = self.inner.pending.lock() {
            pending.take();
        }
        let _ = self.tx.send(NovaMessage::Cancel);
    }

    /// 一条输入结束（上屏 / 取消 / 删空）时只清结果缓存与增量索引。
    /// 不能直接调 `scorer.reset()`：tree_lm 的持久任务可能还在跑，reset 会让
    /// 它手里的节点句柄失效并崩溃。前缀树的回收走 worker 队列（见 `reset_tree_async`），
    /// 或在 `begin` 时按余量触发。
    pub fn reset_for_new_sentence(&self) {
        self.clear_cache();
        self.inner.generator.clear_beam_reuse();
    }

    /// 安全重置前缀树：把重置排到 worker 队列末尾，等它手上的生成完成后再执行。
    /// 用于一段输入彻底结束（上屏 / 取消）或评测换句；调用方会阻塞到重置完成。
    pub fn reset_tree(&self) {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.tx.send(NovaMessage::Reset(reply_tx)).is_err() {
            return;
        }
        let _ = reply_rx.recv_timeout(Duration::from_secs(5));
    }

    /// 非阻塞版本：上屏 / 取消时从按键线程调用，把清树排到 worker 队尾即可，
    /// 不等待在途生成结束（worker 自己会在当前任务完成后处理 Reset）。
    pub fn reset_tree_async(&self) {
        let (reply_tx, _reply_rx) = mpsc::channel();
        let _ = self.tx.send(NovaMessage::Reset(reply_tx));
    }

    /// 提交一次整句生成；命中缓存时直接返回结果，否则返回 `None` 并在后台计算。
    pub fn request(&self, context: &str, syllables: &[String]) -> Option<Vec<NovaCandidate>> {
        self.request_mixed(context, syllables, &[])
    }

    /// 分段混合解码版 [`Self::request`]：`literal_mask` 与 `syllables` 等长，
    /// true 表示该位是英文/数字字面字符。纯中文时传空 mask，与 `request` 完全等价。
    pub fn request_mixed(
        &self,
        context: &str,
        syllables: &[String],
        literal_mask: &[bool],
    ) -> Option<Vec<NovaCandidate>> {
        let mask_sig: String = literal_mask.iter().map(|&b| if b { '1' } else { '0' }).collect();
        let cache_key = format!("{}\t{}\t{}", context, syllables.join("'"), mask_sig);
        if let Some(hit) = self
            .inner
            .cache
            .lock()
            .ok()
            .and_then(|cache| cache.get(&cache_key).cloned())
        {
            if let Ok(mut pending) = self.inner.pending.lock() {
                pending.take();
            }
            return Some(hit);
        }
        // 新击键让在途生成过期。llama.cpp 后端还要打断在途 beam；tree_lm 后端
        // 故意让它跑完，好把这一前缀写进跨击键缓存（旧结果仍按 generation 丢弃）。
        if !self.inner.persistent {
            if let Some(scorer) = self.inner.generator.scorer() {
                scorer.cancel();
            }
        }
        let gen_id = self.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut pending) = self.inner.pending.lock() {
            *pending = Some(gen_id);
        }
        let _ = self.tx.send(NovaMessage::Job(NovaJob {
            gen_id,
            cache_key,
            context: context.to_string(),
            syllables: syllables.to_vec(),
            literal_mask: literal_mask.to_vec(),
        }));
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归「卸载 Nova 后内存 / 线程不释放」：调度器 drop 必须让后台 worker 退出，
    /// 进而释放 inner → generator → scorer → llama 上下文。
    /// 曾经的 bug：`NovaInner` 自己持有 Sender，worker 又持有 Arc<NovaInner> 并阻塞在
    /// rx.recv()，channel 永不关闭 → worker 永不退出 → scorer 永远驻留。
    #[test]
    fn scheduler_drop_stops_worker_and_releases_inner() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent().unwrap().parent().unwrap().to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).unwrap();
        let config = NovaConfig {
            enabled: true,
            engine: NovaEngine::PinyinGeneration, // 不读 GGUF 词表，构造最轻
            ..NovaConfig::default()
        };
        let generator = NovaGenerator::new(config, &lexicon).unwrap();
        let scheduler = NovaScheduler::new(generator);
        let weak = Arc::downgrade(&scheduler.inner);
        assert!(weak.upgrade().is_some(), "调度器存活时 inner 应可达");
        drop(scheduler);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while weak.upgrade().is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(weak.upgrade().is_none(),
                "调度器 drop 后 worker 仍持有 inner——引用循环回归，scorer / llama 上下文不会释放");
    }

    /// mmap 读词表必须与整份读入得到同一份 token（回归「切 Nova 被系统切走输入法」的修复：
    /// 词表从 66MB 匿名堆改成只读 mmap）。设 IME_LLM_NOVA_MODEL=<gguf> 时验证真实模型，
    /// 否则用一个内存里拼出的最小 GGUF 验证 mmap 解析路径本身。
    #[test]
    fn read_gguf_tokens_via_mmap() {
        // 1) 无外部模型时，用最小 GGUF 验证解析（header + 1 个 KV：tokenizer.ggml.tokens）。
        //    GGUF v3: magic + version(u32) + tensor_count(u64) + kv_count(u64) + KV...
        let mut gguf = Vec::new();
        gguf.extend_from_slice(b"GGUF");
        gguf.extend_from_slice(&3u32.to_le_bytes());
        gguf.extend_from_slice(&0u64.to_le_bytes()); // tensor_count
        gguf.extend_from_slice(&1u64.to_le_bytes()); // kv_count
        let key = b"tokenizer.ggml.tokens";
        gguf.extend_from_slice(&(key.len() as u64).to_le_bytes()); // GGUF string: u64 len + bytes
        gguf.extend_from_slice(key);
        gguf.extend_from_slice(&9u32.to_le_bytes()); // ARRAY
        gguf.extend_from_slice(&8u32.to_le_bytes()); // STRING items
        gguf.extend_from_slice(&3u64.to_le_bytes()); // count
        for tok in ["[CLS]", "你", "好"] {
            gguf.extend_from_slice(&(tok.len() as u64).to_le_bytes());
            gguf.extend_from_slice(tok.as_bytes());
        }
        let dir = std::env::temp_dir().join(format!("nova_mmap_test_{}.gguf", std::process::id()));
        std::fs::write(&dir, &gguf).unwrap();
        let tokens = read_gguf_tokens(&dir).unwrap();
        assert_eq!(tokens, vec!["[CLS]", "你", "好"]);
        let _ = std::fs::remove_file(&dir);

        // 2) 有真实模型时顺便验证条数（lite 词表应上万，且能建出汉字 token 表）。
        if let Some(path) = std::env::var_os("IME_LLM_NOVA_MODEL") {
            let tokens = read_gguf_tokens(Path::new(&path)).unwrap();
            assert!(tokens.len() > 10_000, "GGUF 词表条数异常: {}", tokens.len());
            let (_, char_tokens, bos) = build_gpt2_vocab(tokens);
            assert!(!char_tokens.is_empty(), "汉字 token 表为空");
            assert!(bos.is_some(), "缺少 BOS token");
        }
    }

    #[test]
    fn nova_config_clamps_beam_and_syllable_limits() {
        let mut config = NovaConfig {
            beam_width: 0,
            top_chars_per_syllable: 999,
            min_syllables: 0,
            max_syllables: 2,
            timeout_ms: 0,
            ..NovaConfig::default()
        };
        config.clamp();
        assert_eq!(config.beam_width, 1);
        assert_eq!(config.top_chars_per_syllable, 256);
        assert_eq!(config.min_syllables, 1);
        assert_eq!(config.max_syllables, 2);
        assert_eq!(config.timeout_ms, 100);
    }

    #[test]
    fn reading_prior_table_parses_nova_rare() {
        let table = load_reading_prior();
        assert!(!table.is_empty(), "nova-rare.tsv 应解析出读音先验");
        // 表头与注释不应被解析成条目
        assert!(!table.contains_key(&("rare_share".to_string(), '\0')));
        // 取一个已知条目做符号检查：ln(share) 必须 <= 0
        assert!(table.values().all(|v| *v <= 0.0 && v.is_finite()));
    }

    #[test]
    fn nova_only_accepts_loopback_llama_server() {
        assert_eq!(
            llama_native_root_for("http://127.0.0.1:18434/v1", AiProvider::LocalQwen),
            Some("127.0.0.1:18434".to_string())
        );
        assert_eq!(
            llama_native_root_for("https://api.openai.com/v1", AiProvider::OpenAiChatGpt),
            None
        );
    }

    /// 需要本机探针 llama-server 在线：
    /// `cargo test -p ime-ai live_nova_sentence_choice -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_nova_sentence_choice() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let syllables: Vec<String> = "ben ji yi you mo xing shi ying gai hui zhi jie xie chu"
            .split(' ')
            .map(|s| s.to_string())
            .collect();
        // 星语内置 v1、Nova-1 Lite（配「输入法整句：」引导串）、Large / Ultra 都应选中目标句。
        let cases = [
            (
                "http://127.0.0.1:19436/v1",
                NovaEngine::Gpt2Charmap,
                "D:/tmp/nova_models/nova-1-lite.gguf",
                "D:/WorkSpace/nova-model/charmap.tsv",
                "输入法整句：",
            ),
            (
                "http://127.0.0.1:19437/v1",
                NovaEngine::Gpt2Charmap,
                "D:/tmp/rust_stripped.gguf",
                "D:/WorkSpace/nova-model/charmap.tsv",
                "",
            ),
            (
                "http://127.0.0.1:19438/v1",
                NovaEngine::PinyinGeneration,
                "D:/tmp/nova_models/nova-1-large.gguf",
                "",
                "下面是一句通顺的中文：",
            ),
            (
                "http://127.0.0.1:19439/v1",
                NovaEngine::PinyinGeneration,
                "D:/tmp/ultra_extract/model.gguf",
                "",
                "下面是一句通顺的中文：",
            ),
        ];
        let mut bad: Vec<(String, Option<String>)> = Vec::new();
        for (api_base, engine, model_path, charmap_path, prompt_prefix) in cases {
            let cfg = NovaConfig {
                enabled: true,
                api_base: api_base.to_string(),
                engine,
                model_path: model_path.to_string(),
                charmap_path: charmap_path.to_string(),
                prompt_prefix: prompt_prefix.to_string(),
                ..NovaConfig::default()
            };
            let gen = NovaGenerator::new(cfg, &lexicon).unwrap();
            let started = std::time::Instant::now();
            let out = gen.generate("", &syllables);
            println!(
                "== {api_base} {:?} ({} ms) -> {} 条",
                engine,
                started.elapsed().as_millis(),
                out.len()
            );
            for (i, c) in out.iter().take(4).enumerate() {
                println!("  {}. {} ({:.3})", i + 1, c.text, c.score);
            }
            if out.first().map(|c| c.text.as_str()) != Some("本机已有模型是应该会直接写出") {
                bad.push((api_base.to_string(), out.first().map(|c| c.text.clone())));
            }
        }
        assert!(bad.is_empty(), "首选偏离目标句: {bad:?}");
    }

    /// 星语 split_blocks：整句不能被吞成一个大块，要按词库最长匹配切成多个词块，
    /// 用户才能逐块换词（「你在干嘛」应比一块更细）。
    #[test]
    fn nova_segment_splits_into_words_not_one_block() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).unwrap();
        let syllables = vec![
            "ni".to_string(),
            "zai".to_string(),
            "gan".to_string(),
            "ma".to_string(),
        ];
        let chars: Vec<char> = "你在干嘛".chars().collect();
        let spans = segment_nova_sentence(&lexicon, &syllables, &chars);
        // 至少切成两块，且边界连续、覆盖全部音节。
        assert!(spans.len() >= 2, "整句被吞成一个块: {spans:?}");
        assert_eq!(spans.first().unwrap().0, 0);
        assert_eq!(spans.last().unwrap().1, 4);
        for pair in spans.windows(2) {
            assert_eq!(pair[0].1, pair[1].0, "块边界不连续: {spans:?}");
        }
    }

    /// 星语把 的/地/得、他/她/它 视为同一类，份额不会被同音写法摊薄。
    #[test]
    fn nova_norm_merges_homophone_classes() {
        assert_eq!(nova_norm("我的"), "我的");
        assert_eq!(nova_norm("的地得"), "的的的");
        assert_eq!(nova_norm("他们她们它们"), "他们他们他们");
    }

    /// 词块置信度必须来自整句 softmax，而不是平均每字 logprob；
    /// 多个近似整句平分概率时，词块应被标成橙色（低于 tau）。
    #[test]
    fn attach_nova_blocks_uses_sentence_softmax() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).unwrap();
        let syllables = vec!["ni".to_string(), "hao".to_string()];
        // 20 个完全不同的同长度整句平分概率：任一写法的 share = 1/20 < tau。
        let mut candidates: Vec<NovaCandidate> = (0..20)
            .map(|i| {
                let ch = char::from_u32(0x4F00 + i).unwrap();
                let text = format!("{ch}好");
                NovaCandidate {
                    text,
                    score: -2.0,
                    full_score: -2.0,
                    syllables: syllables.clone(),
                    blocks: Vec::new(),
                }
            })
            .collect();
        attach_nova_blocks(&mut candidates, &lexicon, &syllables, &load_reading_prior());
        let top = &candidates[0];
        assert!(!top.blocks.is_empty(), "应按词库切出至少一个词块");
        assert!(
            top.blocks
                .iter()
                .all(|b| (0.0..=1.0).contains(&b.confidence)),
            "share 必须落在 0..1"
        );
        // 20 句同分：模型份额远低于星语 tau=0.075，应标橙并提供替换。
        assert!(
            top.blocks.iter().any(|b| b.uncertain),
            "低模型份额词块必须可标橙: {:?}",
            top.blocks
        );
    }

    /// 对齐星语 UI：词块与备选都显示词库词频份额（同码词相对权重），
    /// 不再让首选块显示模型整句 softmax 份额、备选显示词库份额，导致「备选 90% 排在首选 76% 后面」。
    #[test]
    fn attach_nova_blocks_displays_lexicon_share_consistently() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).unwrap();
        let syllables: Vec<String> = ["cha", "kan"].iter().map(|s| s.to_string()).collect();
        let chars: Vec<char> = "察看".chars().collect();
        let freq = lexicon_span_shares(&lexicon, &syllables, &chars);
        let own_share = freq.get("察看").copied().unwrap_or(0.0);
        let alt_share = freq.get("查看").copied().unwrap_or(0.0);
        assert!(
            alt_share > own_share,
            "词库词频份额应偏向「查看」: 查看={alt_share} 察看={own_share}"
        );
        let cases = [("察看", -0.5), ("查看", -2.0)];
        let mut candidates: Vec<NovaCandidate> = cases
            .iter()
            .map(|(text, score)| NovaCandidate {
                text: (*text).to_string(),
                score: *score,
                full_score: *score,
                syllables: syllables.clone(),
                blocks: Vec::new(),
            })
            .collect();
        attach_nova_blocks(&mut candidates, &lexicon, &syllables, &load_reading_prior());
        let block = &candidates[0].blocks[0];
        assert_eq!(block.text, "察看");
        assert!(
            (block.confidence - own_share).abs() < 1e-9,
            "首选块应显示自身词库份额 {own_share}，实际 {}",
            block.confidence
        );
        assert!(
            !block.uncertain,
            "模型整句份额高（>tau），不应标橙: {:?}",
            block
        );
        let view_alt = block
            .alternatives
            .iter()
            .find(|a| a.text == "查看")
            .expect("「查看」应作为同码备选");
        assert!(
            (view_alt.confidence - alt_share).abs() < 1e-9,
            "备选「查看」应显示词库份额 {alt_share}，实际 {}",
            view_alt.confidence
        );
    }

    /// 词块备选不能只取模型 beam 里份额最高的一种写法：词库没有独立同音词的三字词
    /// （如「动不动」→「懂不懂」）也要能从模型 beam 拿到多个同音写法。
    #[test]
    fn attach_nova_blocks_collects_multiple_model_alternatives() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).unwrap();
        let syllables: Vec<String> = ["dong", "bu", "dong"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let cases = [
            ("动不动", -1.0),
            ("懂不懂", -1.2),
            ("东不东", -1.4),
            ("洞不洞", -1.6),
        ];
        let mut candidates: Vec<NovaCandidate> = cases
            .iter()
            .map(|(text, score)| NovaCandidate {
                text: (*text).to_string(),
                score: *score,
                full_score: *score,
                syllables: syllables.clone(),
                blocks: Vec::new(),
            })
            .collect();
        attach_nova_blocks(&mut candidates, &lexicon, &syllables, &load_reading_prior());
        let top = &candidates[0];
        assert_eq!(
            top.blocks.len(),
            1,
            "动不动应切成单个词块: {:?}",
            top.blocks.iter().map(|b| &b.text).collect::<Vec<_>>()
        );
        let alts: Vec<&str> = top.blocks[0]
            .alternatives
            .iter()
            .map(|a| a.text.as_str())
            .collect();
        for expected in ["懂不懂", "东不东", "洞不洞"] {
            assert!(
                alts.contains(&expected),
                "模型 beam 的多个同音写法都应成为备选，缺 {expected}: {alts:?}"
            );
        }
    }

    /// 回归「lite 模型 anvu 备选出现安宁」：宁的 zhù 读音份额只有 0.005（冷僻读音），
    /// 模型 beam 里用它拼出的「安宁」不能作为 an'zhu 词块「按住」的备选。
    #[test]
    fn attach_nova_blocks_skips_rare_reading_alternatives() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).unwrap();
        let syllables: Vec<String> = ["an", "zhu"].iter().map(|s| s.to_string()).collect();
        let cases = [("按住", -1.0), ("庵主", -1.2), ("安宁", -1.4)];
        let mut candidates: Vec<NovaCandidate> = cases
            .iter()
            .map(|(text, score)| NovaCandidate {
                text: (*text).to_string(),
                score: *score,
                full_score: *score,
                syllables: syllables.clone(),
                blocks: Vec::new(),
            })
            .collect();
        attach_nova_blocks(&mut candidates, &lexicon, &syllables, &load_reading_prior());
        let top = &candidates[0];
        assert_eq!(
            top.blocks.len(),
            1,
            "按住应切成单个词块: {:?}",
            top.blocks.iter().map(|b| &b.text).collect::<Vec<_>>()
        );
        let alts: Vec<&str> = top.blocks[0]
            .alternatives
            .iter()
            .map(|a| a.text.as_str())
            .collect();
        assert!(
            !alts.contains(&"安宁"),
            "冷僻读音拼出的写法不能进备选: {alts:?}"
        );
        assert!(
            alts.contains(&"庵主"),
            "正常同音词应保留在备选里: {alts:?}"
        );
    }

    /// 单字内联备选需要首选 + 9 个同音字，词块备选池必须能给出 9 个（不能被截到 8 个）。
    #[test]
    fn attach_nova_blocks_keeps_nine_alternatives_for_single_char() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).unwrap();
        let syllables = vec!["shi".to_string()];
        let texts = ["是", "时", "事", "十", "使", "世", "市", "式", "视", "试", "室"];
        let mut candidates: Vec<NovaCandidate> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| NovaCandidate {
                text: (*text).to_string(),
                score: -1.0 - i as f64 * 0.01,
                full_score: -1.0 - i as f64 * 0.01,
                syllables: syllables.clone(),
                blocks: Vec::new(),
            })
            .collect();
        attach_nova_blocks(&mut candidates, &lexicon, &syllables, &load_reading_prior());
        let alts: Vec<&str> = candidates[0].blocks[0]
            .alternatives
            .iter()
            .map(|a| a.text.as_str())
            .collect();
        assert_eq!(alts.len(), NOVA_ALTERNATIVES_MAX, "{alts:?}");
        assert!(!alts.contains(&"是"), "备选不能包含当前首选: {alts:?}");
        assert_eq!(
            candidates[0].blocks[0].text,
            "是",
            "单字应保持一个词块"
        );
    }

    /// 词块切分按词库代价做 DP：能成词的音节必须合并成一个词块，
    /// 不能把「测试」「服务」「人民」这类词拆开，也不能把低频三字词（如「服务人」）拼得比
    /// 「服务 + 人民」更优。
    #[test]
    fn segment_nova_sentence_prefers_lexicon_words() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).unwrap();
        for (text, syls, expected) in [
            ("测试打字", vec!["ce", "shi", "da", "zi"], vec![(0usize, 2usize), (2, 4)]),
            ("服务人民", vec!["fu", "wu", "ren", "min"], vec![(0, 2), (2, 4)]),
            ("他的候选", vec!["ta", "de", "hou", "xuan"], vec![(0, 2), (2, 4)]),
        ] {
            let chars: Vec<char> = text.chars().collect();
            let s: Vec<String> = syls.iter().map(|s| s.to_string()).collect();
            let spans = segment_nova_sentence(&lexicon, &s, &chars);
            assert_eq!(spans, expected, "{text} 词块切分不对");
        }
    }

    /// 雾凇词库中以最低占位权重收录的 4~6 字合成短语不是星语意义上的整词，
    /// 不能吞成长块；「真词 + 结构助词」也要拆开，才便于逐块换词。
    #[test]
    fn segment_nova_sentence_avoids_synthetic_long_blocks() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).unwrap();
        for (text, syls, expected) in [
            (
                "开开心心的出去玩",
                vec!["kai", "kai", "xin", "xin", "de", "chu", "qu", "wan"],
                vec!["开开心心", "的", "出去玩"],
            ),
            ("你在干吗", vec!["ni", "zai", "gan", "ma"], vec!["你在", "干吗"]),
            (
                "中英文混输",
                vec!["zhong", "ying", "wen", "hun", "shu"],
                vec!["中英文", "混输"],
            ),
        ] {
            let chars: Vec<char> = text.chars().collect();
            let s: Vec<String> = syls.iter().map(|x| x.to_string()).collect();
            let spans = segment_nova_sentence(&lexicon, &s, &chars);
            let pieces: Vec<String> = spans
                .iter()
                .map(|&(a, b)| chars[a..b].iter().collect())
                .collect();
            assert_eq!(pieces, expected, "{text} 不应把合成短语吞成长块");
        }
    }

    /// 中英混输的连续 ASCII 字面步应整段成块（如 Google / Rust），不逐字母打散。
    #[test]
    fn segment_nova_sentence_keeps_ascii_literal_runs_as_one_block() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).unwrap();
        for (text, syls, expected) in [
            (
                "使用Google输入法",
                vec!["shi", "yong", "G", "o", "o", "g", "l", "e", "shu", "ru", "fa"],
                vec!["使用", "Google", "输入法"],
            ),
            (
                "我再使用Rust的语言",
                vec!["wo", "zai", "shi", "yong", "R", "u", "s", "t", "de", "yu", "yan"],
                vec!["我再", "使用", "Rust", "的", "语言"],
            ),
        ] {
            let chars: Vec<char> = text.chars().collect();
            let s: Vec<String> = syls.iter().map(|x| x.to_string()).collect();
            let spans = segment_nova_sentence(&lexicon, &s, &chars);
            let pieces: Vec<String> = spans
                .iter()
                .map(|&(a, b)| chars[a..b].iter().collect())
                .collect();
            assert_eq!(pieces, expected, "{text} 的英文段应整段成块");
        }
    }

    /// 对齐星语：词库里真实存在的 4 字成语（如「胸有成竹」「不上不下」）应整块显示，
    /// 而不是被 3 音节上限拆成「胸 / 有成 / 竹」或「不上 / 不下」。
    /// 同时词库里没有整词的 4 字串（如「测试打字」「服务人民」）仍按词块切分，不吞成一大块。
    #[test]
    fn segment_nova_sentence_keeps_four_char_idioms_as_one_block() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).unwrap();
        for (text, syls) in [
            ("胸有成竹", vec!["xiong", "you", "cheng", "zhu"]),
            ("不上不下", vec!["bu", "shang", "bu", "xia"]),
        ] {
            let chars: Vec<char> = text.chars().collect();
            let s: Vec<String> = syls.iter().map(|s| s.to_string()).collect();
            let spans = segment_nova_sentence(&lexicon, &s, &chars);
            assert_eq!(spans, vec![(0usize, 4usize)], "{text} 应整块显示，实际 {spans:?}");
        }
    }

    /// 回归：Nova Large/Ultra（`pinyin_generation`）路径的候选也必须挂词块。
    /// 旧实现只在 GPT-2 合并路径挂词块，模型候选 `blocks` 为空，
    /// UI 回退到逐字 span —— 打字约 1 秒后整词候选「显示画面」就被拆成「显 / 示 / 画 / 面」。
    #[test]
    fn finalize_candidates_attaches_word_blocks_for_pinyin_generation() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent().unwrap().parent().unwrap().to_path_buf();
        let lexicon = CompiledLexicon::load_or_build_default(&root).unwrap();
        let generator = NovaGenerator::new(NovaConfig::default(), &lexicon).unwrap();
        let syllables: Vec<String> = ["xian", "shi", "hua", "mian"]
            .iter().map(|s| s.to_string()).collect();
        let raw = NovaCandidate {
            text: "显示画面".to_string(),
            score: -1.0,
            full_score: -4.0,
            syllables: Vec::new(),
            blocks: Vec::new(),
        };
        let out = generator.finalize_candidates(vec![raw], &syllables);
        let blocks: Vec<&str> = out[0].blocks.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(blocks, vec!["显示", "画面"], "整词必须切成词块而不是单字");
        assert_eq!(out[0].syllables, syllables, "音节信息也必须回填");
    }
}
