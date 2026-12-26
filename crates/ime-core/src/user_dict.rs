//! `user_dict`: 带指数时间衰减（Time-Decay）的个人记忆与自造词动态词库
//!
//! 核心公式：
//! $$W_{\text{user}}(w, t) = W_{\text{user}}(w, t_0) \cdot e^{-\lambda (t - t_0)} + \Delta w$$
//! 既能保证刚选过的词或自造词在下次输入时“秒上首位”，又能让久远偶发的错选随时间自然衰减。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 文件的修改时间与长度。个人词库用它判断词库文件是否被别的进程改写过
/// （iOS 上每个宿主 App 各有一个键盘进程，它们共用同一个词库文件）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl FileStamp {
    fn from_metadata(meta: &std::fs::Metadata) -> Self {
        Self {
            modified: meta.modified().ok(),
            len: meta.len(),
        }
    }

    /// `path` 现在的修改时间与长度；文件不存在时为 `Ok(None)`
    pub fn probe(path: &Path) -> std::io::Result<Option<Self>> {
        match std::fs::metadata(path) {
            Ok(meta) => Ok(Some(Self::from_metadata(&meta))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// 主动改选一次，记忆强度加多少
const EXPLICIT_PICK_BOOST: f32 = 6.5;
/// 记忆强度的上限
const MAX_BOOST: f32 = 12.0;

/// 记录超过上限时丢掉较旧的一半，`seq` 取出每条的全局序号
fn drop_older_half<T>(records: &mut HashMap<String, T>, max: usize, seq: impl Fn(&T) -> u64) {
    if records.len() > max {
        let mut seqs: Vec<u64> = records.values().map(&seq).collect();
        seqs.sort_unstable();
        let cutoff = seqs[seqs.len() / 2];
        records.retain(|_, r| seq(r) >= cutoff);
    }
}

/// 临时文件名里的计数器：同一进程里的几个写入方（几个引擎、测试里的几个线程）也各用各的临时文件
static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// `path` 旁边的临时文件名：`<文件名>.<进程号>.<计数>.tmp`
fn unique_tmp_path(path: &Path) -> PathBuf {
    let n = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().map(|s| s.to_os_string()).unwrap_or_default();
    name.push(format!(".{}.{n}.tmp", std::process::id()));
    path.with_file_name(name)
}

/// 原子写入：先写 `path` 旁边的临时文件再改名，进程被杀 / 断电时不会把原文件写坏。
/// 临时文件名对每次写入都是唯一的，几个进程同时写同一个文件也不会互相覆盖临时文件。
/// 返回写出的那份文件的修改时间与长度（改名之前从临时文件上取，所以一定是本次写出的这一份，
/// 即使改名之后别的进程立刻又换掉了它）
pub(crate) fn write_file_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<FileStamp> {
    let tmp = unique_tmp_path(path);
    let written = (|| {
        std::fs::write(&tmp, bytes)?;
        let stamp = FileStamp::from_metadata(&std::fs::metadata(&tmp)?);
        std::fs::rename(&tmp, path)?;
        Ok(stamp)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// 删掉 `path` 旁边遗留的临时文件（写到一半进程被杀时留下的），只删修改时间早于 `min_age` 之前的，
/// 免得碰到别的进程正在写的那一个。返回删掉的个数
pub(crate) fn remove_stale_tmp_files(path: &Path, min_age: Duration) -> usize {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return 0;
    };
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let prefix = format!("{name}.");
    let mut removed = 0;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        // 只认 `<文件名>.<数字>.<数字>.tmp`
        let is_ours = file_name
            .to_str()
            .and_then(|n| n.strip_prefix(&prefix))
            .and_then(|n| n.strip_suffix(".tmp"))
            .and_then(|middle| middle.split_once('.'))
            .is_some_and(|(pid, n)| {
                !pid.is_empty()
                    && !n.is_empty()
                    && pid.bytes().all(|b| b.is_ascii_digit())
                    && n.bytes().all(|b| b.is_ascii_digit())
            });
        if !is_ours {
            continue;
        }
        let old_enough = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age >= min_age);
        if old_enough && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserWordRecord {
    pub text: String,
    pub code_key: String,
    /// 动态累积权重
    pub dynamic_score: f32,
    /// 最近一次上屏的秒级时间戳
    pub last_updated_secs: u64,
    /// 累计上屏次数
    pub commit_count: u32,
    /// 单调递增使用序号（用于同秒内精确判断最近一次选词）
    #[serde(default)]
    pub last_seq: u64,
    /// 其中主动改选的次数：用户选的与输入法当时显示的不同（没要首选、点了别的候选；句中选定的词与整句里
    /// 那一段原来的字不同；含锁定词块的整句与锁定之前显示的整句不同——锁定之后又改了拼音、不知道原句时照旧算）。
    /// 句中逐段选定、但只是接受了整句里原来那几个字的，按空格上屏算，不计在内。
    /// 旧版本写出的词库没有这个字段，按 0 读入
    #[serde(default)]
    pub explicit_count: u32,
    /// 带音节边界的标准全拼编码（如 `"fan'gan"`、`"fang'an"`、`"zhe'dan"`），用于在九宫格锁音/手动分词时
    /// 精确区分同串多切分歧义词（如「反感」vs「方案」），旧版本词库缺省为 `None`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub syllable_code: Option<String>,
    /// 普通英文词：照敲的 apple，或者只是首字母大写的 Apple，记的时候查过词库里有这个词。
    /// 只管敲全的那串字母：不在句子中间用，也不靠前几个字母召回，否则选过一次 Nice，`nic` 就不出「你才」了。
    /// 光看文字分不清照敲的词和没敲完的拼音，没有这个标记的照敲字母一律当残片清掉（见 [`UserDict::is_polluted_entry`]）
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub typed_word: bool,
}

impl UserWordRecord {
    /// 这条记录能不能用：不是残片，或者是查过词库的英文词
    fn is_usable(&self) -> bool {
        self.typed_word || !UserDict::is_polluted_entry(&self.code_key, &self.text)
    }
}

/// 用户在某段上文下主动改选的结果（上文相关的纠正记忆）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextChoice {
    pub text: String,
    /// 记录时的全局序号，越大越新（淘汰时先丢旧的）
    pub seq: u64,
}

/// 用户改过的一个整句，见 [`UserDict::sentence_choices`]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SentenceChoice {
    pub text: String,
    /// 当时的分段：在按键串里的起点、终点，和字数（不算显示用的空格）。候选里没有这一句时照它拼回来
    pub segments: Vec<(usize, usize, usize)>,
    /// 连续几次都改成这一句
    pub count: u32,
    /// 记录时的全局序号，越大越新（淘汰时先丢旧的）
    pub seq: u64,
}

impl SentenceChoice {
    /// 记忆强度，和主动改选过同样次数的词一样；不随时间减弱，因为只在敲完全相同的键时才用得上
    pub fn boost(&self) -> f32 {
        (self.count as f32 * EXPLICIT_PICK_BOOST).min(MAX_BOOST)
    }

    /// 每一段都锁定成当时的字：起点 -> (终点, 文字)。分段和文字对不上时是 `None`
    pub fn pins(&self) -> Option<HashMap<usize, (usize, String)>> {
        let mut chars = self.text.chars().filter(|c| !c.is_whitespace());
        let mut pins = HashMap::new();
        for &(start, end, count) in &self.segments {
            let text: String = chars.by_ref().take(count).collect();
            if start >= end || count == 0 || text.chars().count() != count {
                return None;
            }
            pins.insert(start, (end, text));
        }
        (chars.next().is_none() && !pins.is_empty()).then_some(pins)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserDict {
    /// 键：`code_key \t text` -> 个人词频记录
    pub records: HashMap<String, UserWordRecord>,
    /// 键：`code_key` -> 用户自造词/常用词列表
    pub custom_words: HashMap<String, Vec<String>>,
    /// 键：`prev_word \t next_word` -> 个人二元搭配习惯加成
    pub user_bigrams: HashMap<String, f32>,
    /// 指数衰减率（默认半衰期约 7 天）
    pub decay_lambda: f32,
    /// 全局递增序号
    #[serde(default)]
    pub next_seq: u64,
    /// 键：`上文末尾 \t code_key` -> 用户在这段上文下主动改选的词。
    /// 与 `records` 的区别：只在同样的上文末尾 + 同样的编码下生效，不影响别的上文
    #[serde(default)]
    pub context_choices: HashMap<String, ContextChoice>,
    /// 键：敲的键（全键盘是字母，九宫格是数字，连同分隔符）-> 用户改过的整句，不分上文。
    /// `records` 不收长句，`context_choices` 只认同样的上文；没有这一份，空输入框里改过的长句再打一遍还是错的
    #[serde(default)]
    pub sentence_choices: HashMap<String, SentenceChoice>,
    /// 内存派生索引：完整拼音 T9 数字串 -> `records` 键列表（O(1) 召回，避免逐键全表扫描与重复转码）
    #[serde(skip)]
    t9_index: HashMap<String, Vec<String>>,
    /// 内存派生索引：前驱词 -> `(后继词, 分数)` 列表（O(1) 个人联想）
    #[serde(skip)]
    bigram_by_prev: HashMap<String, Vec<(String, f32)>>,
    /// 单调递增内容版本号（每次学习/加载/裁剪/清理递增，供晶格图缓存精确失效）
    #[serde(skip)]
    version: u64,
}

impl UserDict {
    pub fn new() -> Self {
        Self {
            records: HashMap::new(),
            custom_words: HashMap::new(),
            user_bigrams: HashMap::new(),
            decay_lambda: 0.000_001_1, // 约 7 天半衰期
            next_seq: 1,
            context_choices: HashMap::new(),
            sentence_choices: HashMap::new(),
            t9_index: HashMap::new(),
            bigram_by_prev: HashMap::new(),
            version: 0,
        }
    }

    /// 返回当前个人词库内容版本号（学习、裁剪、清理或外部重载时均会递增）
    #[inline]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// 根据当前 `records` 与 `user_bigrams` 重建内存派生索引并递增版本号
    pub fn rebuild_derived_indexes(&mut self) {
        self.t9_index.clear();
        for (map_key, rec) in &self.records {
            if !rec.text.is_ascii() && !rec.code_key.is_empty() {
                let t9 = crate::t9::t9_code_of_pinyin(&rec.code_key);
                if !t9.is_empty() {
                    self.t9_index.entry(t9).or_default().push(map_key.clone());
                }
            }
        }
        self.bigram_by_prev.clear();
        for (bg_key, &score) in &self.user_bigrams {
            if score <= 0.0 {
                continue;
            }
            if let Some((prev, next)) = bg_key.split_once('\t') {
                if !prev.is_empty() && !next.is_empty() {
                    self.bigram_by_prev
                        .entry(prev.to_string())
                        .or_default()
                        .push((next.to_string(), score));
                }
            }
        }
        self.version = self.version.wrapping_add(1);
    }

    /// 上文相关纠正记忆取上文末尾几个字符作键
    pub const CONTEXT_CHOICE_TAIL_CHARS: usize = 3;
    /// 上文相关纠正记忆的条数上限，超出时丢掉较旧的一半
    pub const MAX_CONTEXT_CHOICES: usize = 4000;

    /// 上文相关纠正记忆的键：仅取当前活跃行（换行符之后）去掉末尾空白与标点后的最后 3 个字符 + 规范化的编码。
    /// 与 L1 `active_line_before_cursor`、L2 `effective_lm_context` 保持统一断行边界；不足 2 个字符时返回 `None`。
    pub fn context_choice_key(context: &str, code_key: &str) -> Option<String> {
        let active_line = context.rsplit(['\n', '\r']).next().unwrap_or("");
        let trimmed = active_line.trim_end_matches(|c: char| {
            c.is_whitespace() || "，。！？、：；,.!?:;\"'“”‘’（）()".contains(c)
        });
        let chars: Vec<char> = trimmed.chars().collect();
        if chars.len() < 2 {
            return None;
        }
        let code = Self::normalize_key(code_key);
        if code.is_empty() {
            return None;
        }
        let tail: String = chars[chars.len().saturating_sub(Self::CONTEXT_CHOICE_TAIL_CHARS)..]
            .iter()
            .collect();
        Some(format!("{tail}\t{code}"))
    }

    /// 记住「在这段上文下输入这个编码时，用户没要首选、改选了 `text`」。同一上文再次改选会覆盖旧记录
    pub fn record_context_choice(&mut self, context: &str, code_key: &str, text: &str) {
        if !Self::is_polluted_entry(code_key, text) {
            self.insert_context_choice(context, code_key, text);
        }
    }

    /// 同 [`Self::record_context_choice`]，用于普通英文词。调用方要先确认词库里有这个词
    pub fn record_typed_word_context_choice(&mut self, context: &str, word: &str) {
        self.insert_context_choice(context, word, word);
    }

    fn insert_context_choice(&mut self, context: &str, code_key: &str, text: &str) {
        let Some(key) = Self::context_choice_key(context, code_key) else {
            return;
        };
        self.next_seq = self.next_seq.wrapping_add(1);
        self.context_choices.insert(
            key,
            ContextChoice {
                text: text.to_string(),
                seq: self.next_seq,
            },
        );
        self.version = self.version.wrapping_add(1);
        drop_older_half(&mut self.context_choices, Self::MAX_CONTEXT_CHOICES, |c| c.seq);
    }

    /// 几个字以上算整句。更短的是词，由 `records` 记
    pub const SENTENCE_CHOICE_MIN_CHARS: usize = 5;
    /// 整句记忆的条数上限，超出时丢掉较旧的一半
    pub const MAX_SENTENCE_CHOICES: usize = 1000;

    /// 记住「敲这些键时，用户没要显示的首选，定下来的是 `text`」。改成别的会覆盖旧记录。
    /// 太短的、英文、残片都不记。`segments` 见 [`SentenceChoice::segments`]
    pub fn record_sentence_choice(&mut self, keys: &str, text: &str, segments: Vec<(usize, usize, usize)>) {
        let length = text.chars().filter(|c| !c.is_whitespace()).count();
        if length < Self::SENTENCE_CHOICE_MIN_CHARS || text.is_ascii() || Self::is_polluted_entry(keys, text) {
            return;
        }
        let earlier = self.sentence_choices.get(keys).filter(|c| c.text == text).map_or(0, |c| c.count);
        self.next_seq = self.next_seq.wrapping_add(1);
        self.sentence_choices.insert(
            keys.to_string(),
            SentenceChoice {
                text: text.to_string(),
                segments,
                count: earlier.saturating_add(1),
                seq: self.next_seq,
            },
        );
        self.version = self.version.wrapping_add(1);
        drop_older_half(&mut self.sentence_choices, Self::MAX_SENTENCE_CHOICES, |c| c.seq);
    }

    /// 用户敲这些键时改过的整句
    pub fn sentence_choice(&self, keys: &str) -> Option<&SentenceChoice> {
        self.sentence_choices.get(keys)
    }

    /// 用户曾在这段上文下为这个编码改选的词
    pub fn context_choice(&self, context: &str, code_key: &str) -> Option<&str> {
        self.context_choice_entry(context, code_key)
            .map(|c| c.text.as_str())
    }

    /// 用户曾在这段上文下为这个编码改选的完整记录（含全局序号 `seq`，供 T9 跨读音比较新近程度）
    pub fn context_choice_entry(&self, context: &str, code_key: &str) -> Option<&ContextChoice> {
        if self.context_choices.is_empty() {
            return None;
        }
        let key = Self::context_choice_key(context, code_key)?;
        self.context_choices.get(&key)
    }

    /// 默认持久化路径（`%LOCALAPPDATA%\RustAiPinyinIME\user_dict.json`）
    pub fn default_storage_path() -> PathBuf {
        if let Some(local_app) = std::env::var_os("LOCALAPPDATA") {
            let dir = PathBuf::from(local_app).join("RustAiPinyinIME");
            let _ = std::fs::create_dir_all(&dir);
            return dir.join("user_dict.json");
        }
        PathBuf::from("user_dict.json")
    }

    /// 从指定路径加载用户记忆词库（文件不存在或损坏时返回空词库）
    pub fn load_or_new(path: &Path) -> Self {
        if path.exists() {
            if let Ok(dict) = Self::load_from_file(path) {
                return dict;
            }
        }
        Self::new()
    }

    /// 词库条目上限，超出时淘汰衰减后权重最低的记录
    pub const MAX_RECORDS: usize = 20_000;

    /// 淘汰衰减后权重最低的记录，防止词库无限膨胀
    pub fn prune(&mut self) {
        if self.records.len() <= Self::MAX_RECORDS {
            return;
        }
        let now = Self::now_secs();
        let lambda = self.decay_lambda;
        let mut scored: Vec<(String, f32)> = self
            .records
            .iter()
            .map(|(k, r)| {
                let s = r.dynamic_score
                    * (-lambda * (now.saturating_sub(r.last_updated_secs) as f32)).exp();
                (k.clone(), s)
            })
            .collect();
        scored.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        let remove_n = self.records.len() - Self::MAX_RECORDS * 9 / 10;
        for (k, _) in scored.into_iter().take(remove_n) {
            if let Some(rec) = self.records.remove(&k) {
                if let Some(list) = self.custom_words.get_mut(&rec.code_key) {
                    list.retain(|w| *w != rec.text);
                }
            }
        }
        self.custom_words.retain(|_, v| !v.is_empty());
        self.rebuild_derived_indexes();
    }

    #[inline]
    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    #[inline]
    pub fn normalize_key(code_key: &str) -> String {
        code_key
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase()
    }

    /// 上屏的就是照敲的小写字母：可能是英文词（apple），也可能是没敲完的拼音（youxuandesh）
    pub fn is_typed_letters(code_key: &str, text: &str) -> bool {
        let text = text.trim();
        !text.is_empty()
            && text.bytes().all(|b| b.is_ascii_lowercase())
            && text == Self::normalize_key(code_key)
    }

    /// 判断候选词条是否为未完成拼音兜底碎片（如 `"可以优化的地 f"`、`"切换的 w 时候"`、`"z 也不对"`）
    /// 或原样小写回显（如 `"p" -> "p"`），此类碎片绝不能写入或召回自个人记忆词库
    pub fn is_polluted_entry(code_key: &str, text: &str) -> bool {
        let norm = Self::normalize_key(code_key);
        let trimmed = text.trim();
        if norm.is_empty() || trimmed.is_empty() {
            return true;
        }
        // 原样纯小写字母（如敲 p 直接上屏 p）不应记入用户词频，防止压过正常汉字候选。
        // 词库里有的英文词另走 `record_typed_word`
        if Self::is_typed_letters(code_key, text) {
            return true;
        }
        // 若包含中文（非 ASCII 字符），同时夹杂全小写 ASCII 字母片段（如「可以优化的地 f」「切换的 w 时候」），
        // 属于未完成音节或误触产生的兜底残片（合法中英词如「AI 选词」「UI 设计」「同步到 GitHub」均含大写字母）
        let has_non_ascii = trimmed.chars().any(|c| !c.is_ascii());
        if has_non_ascii {
            let bytes = trimmed.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i].is_ascii_alphabetic() {
                    let start = i;
                    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    let token = &bytes[start..i];
                    if token.len() <= 2 && token.iter().all(|b| b.is_ascii_lowercase()) {
                        return true;
                    }
                } else {
                    i += 1;
                }
            }
        }
        // 纯汉字多字词（k >= 2）与纯小写拼音编码之间必须满足汉语拼音音系可切分性：
        // 拦截被历史跨字数误召回或截断写入的错配词条（如 `shishenm -> 是什么印章`、`ssm -> 是什么印章`、`wzj -> 文摘集合`），
        // 同时完整保留全拼、模糊音、邻键纠错、纯/混简拼（`wzj -> 文摘集`、`shishenmeyz -> 是什么印章`）与末音节未完词（`xiongh -> 凶悍`、`keyiyouhuadedif -> 可以优化的地方`）。
        if trimmed.chars().all(is_han) && norm.bytes().all(|b| b.is_ascii_lowercase()) {
            let k = trimmed.chars().count();
            if k >= 2 {
                if norm.len() < k || norm.len() > k * 7 {
                    return true;
                }
                let splits_into = |code: &str, k: usize| {
                    crate::pinyin::split_pinyin_into_k_cuts(code, k, false).is_some()
                        || crate::pinyin::split_pinyin_into_k_cuts(code, k, true).is_some()
                };
                // 敲 `z'hou` 选的「在后」：编码不存 `'`，看上去是 zhou 一个音节，按 z 和 hou 再切一次。
                // 只认平均两个字母一个字的；更长的还是截断的残片（`zhong` 中共）
                let is_lone_initial_before_h = norm.len() == k * 2
                    && matches!(norm.as_bytes(), [b'z' | b'c' | b's', b'h', ..])
                    && splits_into(&norm[1..], k - 1);
                if !splits_into(&norm, k) && !is_lone_initial_before_h {
                    return true;
                }
            }
        }
        false
    }

    /// 清理词库中历史遗留的残片/污染词条，返回清理的条目数
    pub fn sanitize(&mut self) -> usize {
        let before = self.records.len();
        self.records.retain(|_, rec| rec.is_usable());
        for (key, words) in self.custom_words.iter_mut() {
            words.retain(|w| {
                self.records
                    .get(&format!("{key}\t{w}"))
                    .is_some_and(|rec| rec.typed_word || !Self::is_polluted_entry(key, w))
            });
        }
        self.custom_words.retain(|_, v| !v.is_empty());
        self.rebuild_derived_indexes();
        before.saturating_sub(self.records.len())
    }

    /// 记录一次用户选词上屏，实时提升该词及前驱 Bigram 的动态权重
    pub fn record_commit(&mut self, code_key: &str, text: &str, prev_word: Option<&str>) {
        self.record_commit_ex(code_key, text, prev_word, true);
    }

    /// 记录用户选词上屏（区分主动改选 `is_explicit_override=true`——选了与输入法显示的不同的词，
    /// 见 [`UserWordRecord::explicit_count`]——与空格首选上屏、只是接受了显示的结果）
    pub fn record_commit_ex(
        &mut self,
        code_key: &str,
        text: &str,
        prev_word: Option<&str>,
        is_explicit_override: bool,
    ) {
        self.record_commit_at_ex(
            code_key,
            text,
            prev_word,
            Self::now_secs(),
            is_explicit_override,
        );
    }

    pub fn record_commit_at(
        &mut self,
        code_key: &str,
        text: &str,
        prev_word: Option<&str>,
        now_secs: u64,
    ) {
        self.record_commit_at_ex(code_key, text, prev_word, now_secs, true);
    }

    /// 若原始输入编码带有显式音节分隔（`'` 或空白）且切出的合法音节数与中文词字数一致，
    /// 返回规范化后的带边界拼音串（如 `"fan'gan"`、`"fang'an"`）供落盘保留。
    fn parse_explicit_syllable_code(raw_code: &str, text: &str) -> Option<String> {
        if text.is_ascii() || (!raw_code.contains('\'') && !raw_code.contains(' ')) {
            return None;
        }
        let char_cnt = text.chars().count();
        if char_cnt == 0 {
            return None;
        }
        let parts: Vec<String> = raw_code
            .split(|c: char| c == '\'' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .map(|s| crate::pinyin::canonical_syllable(&s.to_ascii_lowercase()).to_string())
            .collect();
        if parts.len() == char_cnt
            && parts
                .iter()
                .all(|s| crate::pinyin::is_valid_or_alias_syllable(s))
        {
            Some(parts.join("'"))
        } else {
            None
        }
    }

    pub fn record_commit_at_ex(
        &mut self,
        code_key: &str,
        text: &str,
        prev_word: Option<&str>,
        now_secs: u64,
        is_explicit_override: bool,
    ) {
        if !Self::is_polluted_entry(code_key, text) {
            self.record(code_key, text, prev_word, now_secs, is_explicit_override, false);
        }
    }

    /// 记录一次普通英文词上屏（敲 `apple` 选 apple 或 Apple）。调用方要先确认词库里有这个词
    pub fn record_typed_word(&mut self, word: &str, prev_word: Option<&str>, is_explicit_override: bool) {
        self.record(word, word, prev_word, Self::now_secs(), is_explicit_override, true);
    }

    fn record(
        &mut self,
        code_key: &str,
        text: &str,
        prev_word: Option<&str>,
        now_secs: u64,
        is_explicit_override: bool,
        typed_word: bool,
    ) {
        let normalized_key = Self::normalize_key(code_key);
        let explicit_syl_code = Self::parse_explicit_syllable_code(code_key, text);
        self.next_seq = self.next_seq.wrapping_add(1);
        let cur_seq = self.next_seq;
        let map_key = format!("{normalized_key}\t{text}");
        let is_new_record = !self.records.contains_key(&map_key);

        let rec = self.records.entry(map_key.clone()).or_insert_with(|| UserWordRecord {
            text: text.to_string(),
            code_key: normalized_key.clone(),
            dynamic_score: 0.0,
            last_updated_secs: now_secs,
            commit_count: 0,
            last_seq: cur_seq,
            explicit_count: 0,
            syllable_code: explicit_syl_code.clone(),
            typed_word,
        });

        let elapsed = now_secs.saturating_sub(rec.last_updated_secs) as f32;
        let decayed = rec.dynamic_score * (-self.decay_lambda * elapsed).exp();
        // 主动改选（没要首选、或分段选出与原句不同的词）给予更高单次权重，使用户改选的字词句立即晋升首选
        let delta = if is_explicit_override { EXPLICIT_PICK_BOOST } else { 2.8 };
        rec.dynamic_score = (decayed + delta).min(MAX_BOOST);
        rec.last_updated_secs = now_secs;
        rec.commit_count += 1;
        rec.last_seq = cur_seq;
        if let Some(sc) = explicit_syl_code {
            rec.syllable_code = Some(sc);
        }
        if is_explicit_override {
            rec.explicit_count = rec.explicit_count.saturating_add(1);
        }

        if is_new_record && !text.is_ascii() && !normalized_key.is_empty() {
            let t9 = crate::t9::t9_code_of_pinyin(&normalized_key);
            if !t9.is_empty() {
                let bucket = self.t9_index.entry(t9).or_default();
                if !bucket.iter().any(|k| k == &map_key) {
                    bucket.push(map_key);
                }
            }
        }
        self.version = self.version.wrapping_add(1);

        let list = self.custom_words.entry(normalized_key).or_default();
        list.retain(|w| w != text);
        list.insert(0, text.to_string());
        if list.len() > 16 {
            list.truncate(16);
        }

        if let Some(prev) = prev_word {
            self.record_bigram(prev, text);
        }
        self.prune();
    }

    /// 仅记录个人二元搭配习惯（用于句中单字改选：学习「上下文 + 字」而非全局提升该字）
    pub fn record_bigram(&mut self, prev_word: &str, next_word: &str) {
        if prev_word.is_empty() || next_word.is_empty() {
            return;
        }
        let bg_key = format!("{prev_word}\t{next_word}");
        let entry = self.user_bigrams.entry(bg_key).or_insert(0.0);
        *entry = (*entry + 1.6).min(4.0);
        let updated_score = *entry;
        if self.user_bigrams.len() > Self::MAX_RECORDS * 2 {
            // 极端情况下的简单保护：丢弃最弱的一半搭配
            let mut v: Vec<(String, f32)> = self.user_bigrams.drain().collect();
            v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            v.truncate(Self::MAX_RECORDS);
            self.user_bigrams = v.into_iter().collect();
            self.rebuild_derived_indexes();
        } else {
            let list = self.bigram_by_prev.entry(prev_word.to_string()).or_default();
            if let Some(existing) = list.iter_mut().find(|(w, _)| w == next_word) {
                existing.1 = updated_score;
            } else {
                list.push((next_word.to_string(), updated_score));
            }
            self.version = self.version.wrapping_add(1);
        }
    }

    /// 从全拼编码与上屏中文词推导首字母简拼键（例如 `("woziji", "我自己") -> Some("wzj")`）
    pub fn derive_jianpin_key(code_key: &str, text: &str) -> Option<String> {
        let chars: Vec<char> = text.chars().collect();
        let char_count = chars.len();
        if !(2..=12).contains(&char_count) || !chars.iter().all(|c| !c.is_ascii()) {
            return None;
        }
        if code_key.contains('\'') || code_key.contains(' ') {
            let parts: Vec<&str> = code_key
                .split(|c: char| c == '\'' || c.is_whitespace())
                .filter(|s| !s.is_empty())
                .collect();
            if parts.len() == char_count {
                let jp: String = parts
                    .iter()
                    .filter_map(|s| s.chars().next())
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                if jp.len() == char_count && jp.bytes().all(|b| b.is_ascii_lowercase()) {
                    return Some(jp);
                }
            }
        }
        let norm = Self::normalize_key(code_key);
        if norm.len() < char_count || !norm.bytes().all(|b| b.is_ascii_lowercase()) {
            return None;
        }
        let cuts = crate::pinyin::split_pinyin_into_k_cuts(&norm, char_count, false)
            .or_else(|| crate::pinyin::split_pinyin_into_k_cuts(&norm, char_count, true))?;
        let mut initials = Vec::with_capacity(char_count);
        let mut pos = 0usize;
        for step in cuts {
            initials.push(*norm.as_bytes().get(pos)?);
            pos += step;
        }
        String::from_utf8(initials).ok()
    }

    /// 根据简拼编码（如 `"wzj"`）检索用户曾经输入过的全拼词条（支持精确简拼匹配与 3+ 字母简拼前缀联想）。
    /// 即 [`Self::jianpin_matches`] 的结果，同一个词只留排在最前的那条
    pub fn top_jianpin_records(&self, jp_query: &str) -> Vec<UserWordRecord> {
        let mut seen = std::collections::HashSet::new();
        self.jianpin_matches(jp_query)
            .into_iter()
            .filter(|r| seen.insert(r.text.clone()))
            .collect()
    }

    /// 简拼编码 `jp_query` 匹配到的全部记录。同一个词的几条记录都在、不去重（如简拼 `wzj` 下空格上屏过的「文摘集」
    /// 与全拼 `wenzhaiji` 下主动改选出的「文摘集」，两条推导出的简拼都是 `wzj`）。
    ///
    /// 匹配：记录推导出的简拼（[`Self::derive_jianpin_key`]）与查询相同；或者查询至少 3 个字母，是它的前缀，
    /// 且至多比它短 2 个字母。查询不足 2 个字母、含数字，或者能切成完整音节（是全拼而不是简拼）时没有结果。
    /// 返回的 `dynamic_score` 已按时间衰减，前缀匹配再乘 0.85；`explicit_count` 等其余字段原样保留。
    /// 排序：精确匹配在前，其次按衰减后的记忆强度、上屏次数、最近使用从高到低
    pub fn jianpin_matches(&self, jp_query: &str) -> Vec<UserWordRecord> {
        let norm_jp = Self::normalize_key(jp_query);
        if norm_jp.len() < 2
            || !norm_jp.bytes().all(|b| b.is_ascii_lowercase())
            || can_segment_as_full_syllables(&norm_jp)
        {
            return Vec::new();
        }
        let now_secs = Self::now_secs();
        let mut matches: Vec<(f32, bool, UserWordRecord)> = Vec::new();
        for rec in self.records.values() {
            let Some(jp) = Self::derive_jianpin_key(&rec.code_key, &rec.text) else {
                continue;
            };
            let is_exact = jp == norm_jp;
            let is_prefix = !is_exact
                && norm_jp.len() >= 3
                && jp.starts_with(&norm_jp)
                && jp.len() <= norm_jp.len() + 2;
            if !is_exact && !is_prefix {
                continue;
            }
            let elapsed = now_secs.saturating_sub(rec.last_updated_secs) as f32;
            let mut decayed = rec.dynamic_score * (-self.decay_lambda * elapsed).exp();
            if !is_exact {
                decayed *= 0.85;
            }
            let mut cloned = rec.clone();
            cloned.dynamic_score = decayed;
            matches.push((decayed, is_exact, cloned));
        }
        matches.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal))
                .then_with(|| b.2.commit_count.cmp(&a.2.commit_count))
                .then_with(|| b.2.last_seq.cmp(&a.2.last_seq))
        });
        matches.into_iter().map(|(_, _, r)| r).collect()
    }

    /// 根据末尾尚未输完的半截全拼前缀（如用户输入过 `xionghan -> 凶悍` 后敲 `xiongh`，或输入过 `wuzengji -> 武增吉` 后敲 `wuzengj`）
    /// 检索个人词库中的历史词条，同一个词只保留排最前的一条。
    pub fn top_prefix_records(&self, prefix_query: &str) -> Vec<UserWordRecord> {
        let mut seen = std::collections::HashSet::new();
        self.prefix_matches(prefix_query)
            .into_iter()
            .filter(|r| seen.insert(r.text.clone()))
            .collect()
    }

    /// 末尾未完成音节前缀 `prefix_query` 匹配到的全部个人词库记录（不去重，供 AI 先验裁决与解码器共同使用）。
    ///
    /// 仅当 `prefix_query` 至少 3 个小写字母、自身不能切分为完整全拼音节（即末尾确实停在未敲完的声母/半截韵母上，
    /// 如 `xiongh`、`wuzengj`、`rengongzhin`），且命中词条的**最后一个字/词元已经开始输入、仅缺末音节尾字母**时触发，
    /// 严禁跨字数把尚未输入后面字的更长短语拉起（例如输 `shishenm` 绝不召回 `shishenmeyz -> 是什么印章` 或 `shishenmede -> 是什么的`）。
    pub fn prefix_matches(&self, prefix_query: &str) -> Vec<UserWordRecord> {
        let norm_q = Self::normalize_key(prefix_query);
        if norm_q.len() < 3
            || !norm_q.bytes().all(|b| b.is_ascii_lowercase())
            || crate::pinyin::can_segment_as_clean_full_syllables(&norm_q)
        {
            return Vec::new();
        }
        let now_secs = Self::now_secs();
        let fuzzy = crate::pinyin::FuzzyPinyinConfig::default();
        let mut matches: Vec<(f32, UserWordRecord)> = Vec::new();
        for rec in self.records.values() {
            if rec.typed_word || Self::is_polluted_entry(&rec.code_key, &rec.text) {
                continue;
            }
            let rec_norm = Self::normalize_key(&rec.code_key);
            if rec_norm.len() <= norm_q.len()
                || rec_norm.len() > norm_q.len() + 5
                || !rec_norm.starts_with(&norm_q)
                || !is_last_syllable_prefix_match(&norm_q, &rec_norm, &rec.text, &fuzzy)
            {
                continue;
            }
            let elapsed = now_secs.saturating_sub(rec.last_updated_secs) as f32;
            let decayed = rec.dynamic_score * (-self.decay_lambda * elapsed).exp() * 0.90;
            if decayed <= 0.0 {
                continue;
            }
            let mut cloned = rec.clone();
            cloned.dynamic_score = decayed;
            matches.push((decayed, cloned));
        }
        matches.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.commit_count.cmp(&a.1.commit_count))
                .then_with(|| b.1.last_seq.cmp(&a.1.last_seq))
        });
        matches.into_iter().map(|(_, r)| r).collect()
    }

    /// 获取某编码下按用户记忆强度排序的所有历史候选记录（最高频/最近使用的排最前）
    pub fn top_user_records(&self, code_key: &str) -> Vec<UserWordRecord> {
        let normalized_key = Self::normalize_key(code_key);
        if normalized_key.is_empty() {
            return Vec::new();
        }
        let now_secs = Self::now_secs();
        let Some(words) = self.custom_words.get(&normalized_key) else {
            return Vec::new();
        };
        let mut out: Vec<UserWordRecord> = words
            .iter()
            .filter_map(|w| {
                let rec = self.records.get(&format!("{normalized_key}\t{w}"))?;
                (rec.typed_word || !Self::is_polluted_entry(&normalized_key, w)).then(|| rec.clone())
            })
            .collect();
        out.sort_by(|a, b| {
            let sa = a.dynamic_score * (-self.decay_lambda * (now_secs.saturating_sub(a.last_updated_secs) as f32)).exp();
            let sb = b.dynamic_score * (-self.decay_lambda * (now_secs.saturating_sub(b.last_updated_secs) as f32)).exp();
            sb.partial_cmp(&sa)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.commit_count.cmp(&a.commit_count))
                .then_with(|| b.last_seq.cmp(&a.last_seq))
        });
        out
    }

    /// 这个词在这个编码下被主动改选过几次（见 [`UserWordRecord::explicit_count`]）
    pub fn explicit_choice_count(&self, code_key: &str, text: &str) -> u32 {
        if self.records.is_empty() {
            return 0;
        }
        let normalized_key = Self::normalize_key(code_key);
        self.records
            .get(&format!("{normalized_key}\t{text}"))
            .map_or(0, |r| r.explicit_count)
    }

    /// 这个词在这个编码下累计上屏过几次（含空格接受与主动改选）
    pub fn commit_count(&self, code_key: &str, text: &str) -> u32 {
        if self.records.is_empty() {
            return 0;
        }
        let normalized_key = Self::normalize_key(code_key);
        self.records
            .get(&format!("{normalized_key}\t{text}"))
            .map_or(0, |r| r.commit_count)
    }

    /// 获取某词在当前时刻经过时间衰减后的动态奖励分（用于抵扣解码 cost）
    #[inline]
    pub fn user_boost(&self, code_key: &str, text: &str) -> f32 {
        if self.records.is_empty() {
            return 0.0;
        }
        self.user_boost_at(code_key, text, Self::now_secs())
    }

    pub fn user_boost_at(&self, code_key: &str, text: &str, now_secs: u64) -> f32 {
        if self.records.is_empty() {
            return 0.0;
        }
        let normalized_key = Self::normalize_key(code_key);
        let map_key = format!("{normalized_key}\t{text}");
        if let Some(rec) = self
            .records
            .get(&map_key)
            .filter(|rec| rec.typed_word || !Self::is_polluted_entry(code_key, text))
        {
            let elapsed = now_secs.saturating_sub(rec.last_updated_secs) as f32;
            rec.dynamic_score * (-self.decay_lambda * elapsed).exp()
        } else {
            0.0
        }
    }

    /// 获取个人二元搭配习惯奖励分
    #[inline]
    pub fn bigram_boost(&self, prev_word: &str, next_word: &str) -> f32 {
        if self.user_bigrams.is_empty() || prev_word.is_empty() {
            return 0.0;
        }
        let bg_key = format!("{prev_word}\t{next_word}");
        self.user_bigrams.get(&bg_key).copied().unwrap_or(0.0)
    }

    /// 按前驱词查询个人二元搭配中出现过的后继词，按权重降序返回至多 `limit` 条（优先走 O(1) 派生索引）
    pub fn bigram_followers(&self, prev_word: &str, limit: usize) -> Vec<(&str, f32)> {
        if self.user_bigrams.is_empty() || prev_word.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut out: Vec<(&str, f32)> = if !self.bigram_by_prev.is_empty() {
            self.bigram_by_prev
                .get(prev_word)
                .map(|list| {
                    list.iter()
                        .filter(|(next, score)| !next.is_empty() && *score > 0.0)
                        .map(|(next, score)| (next.as_str(), *score))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            let prefix = format!("{prev_word}\t");
            self.user_bigrams
                .iter()
                .filter_map(|(k, &score)| {
                    let next = k.strip_prefix(&prefix)?;
                    (!next.is_empty() && score > 0.0).then_some((next, score))
                })
                .collect()
        };
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        out.truncate(limit);
        out
    }

    /// 查找个人词库中与九宫格数字串 `clean_digits` 匹配的自定义词条（优先走 O(1) 派生索引）
    pub fn t9_matching_records(&self, clean_digits: &str, limit: usize) -> Vec<UserWordRecord> {
        if self.records.is_empty() || clean_digits.is_empty() || limit == 0 {
            return Vec::new();
        }
        let now = Self::now_secs();
        let mut matched: Vec<(f32, UserWordRecord)> = Vec::new();
        if !self.t9_index.is_empty() {
            if let Some(keys) = self.t9_index.get(clean_digits) {
                for key in keys {
                    if let Some(rec) = self.records.get(key) {
                        if rec.text.is_ascii() || rec.code_key.is_empty() {
                            continue;
                        }
                        let elapsed = now.saturating_sub(rec.last_updated_secs) as f32;
                        let decayed = rec.dynamic_score * (-self.decay_lambda * elapsed).exp();
                        matched.push((decayed, rec.clone()));
                    }
                }
            }
        } else {
            for rec in self.records.values() {
                if rec.text.is_ascii() || rec.code_key.is_empty() {
                    continue;
                }
                let full_t9 = crate::t9::t9_code_of_pinyin(&rec.code_key);
                if full_t9 == clean_digits {
                    let elapsed = now.saturating_sub(rec.last_updated_secs) as f32;
                    let decayed = rec.dynamic_score * (-self.decay_lambda * elapsed).exp();
                    matched.push((decayed, rec.clone()));
                }
            }
        }
        matched.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.commit_count.cmp(&a.1.commit_count)));
        matched.into_iter().take(limit).map(|(_, r)| r).collect()
    }

    /// 原子写入：先写临时文件再重命名，避免进程被杀/断电时把词库写坏。
    /// 临时文件名带进程号和计数器（见 [`write_file_atomically`]），几个进程同时保存也不会互相覆盖临时文件
    pub fn save_to_file(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        write_file_atomically(path.as_ref(), &self.to_json_bytes()?).map(|_| ())
    }

    /// 写盘用的 JSON（与 [`Self::save_to_file`] 写出的内容相同）
    pub(crate) fn to_json_bytes(&self) -> std::io::Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    /// 读入词库并清理历史遗留的残片条目，不写回文件。第二个返回值表示是否清掉了条目
    pub(crate) fn read_from_file(path: &Path) -> std::io::Result<(Self, bool)> {
        let content = std::fs::read_to_string(path)?;
        let mut dict: Self = serde_json::from_str(&content)?;
        let cleaned = dict.sanitize() > 0;
        Ok((dict, cleaned))
    }

    pub fn load_from_file(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let path = path.as_ref();
        let (dict, cleaned) = Self::read_from_file(path)?;
        if cleaned {
            let _ = dict.save_to_file(path);
        }
        Ok(dict)
    }
}

#[inline]
fn is_han(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c)
}

/// 校验 `norm_q` 是否严格命中 `(rec_norm, text)` 的「最后一个字/词元已起头、仅缺末音节尾部字母」。
fn is_last_syllable_prefix_match(
    norm_q: &str,
    rec_norm: &str,
    text: &str,
    fuzzy: &crate::pinyin::FuzzyPinyinConfig,
) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || norm_q.len() >= rec_norm.len() {
        return false;
    }
    if trimmed.is_ascii() {
        return true;
    }
    if trimmed.chars().all(is_han) {
        return han_tail_syllable_boundary_matches(norm_q, rec_norm, trimmed.chars().count(), fuzzy);
    }
    // 中英混输词条（如 `趁现在 AI` / `AI 选词`）：按最后一个词元边界对齐，严禁在末词元尚未起头时提前触发
    if trimmed.chars().any(is_han) && trimmed.chars().any(|c| c.is_ascii_alphanumeric()) {
        if let Some(last_ch) = trimmed.chars().last() {
            if last_ch.is_ascii_alphanumeric() {
                let trail_len = trimmed
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .count();
                return rec_norm.len() > trail_len
                    && rec_norm.len() - trail_len < norm_q.len();
            }
            if is_han(last_ch) {
                let lead_ascii: String = trimmed
                    .chars()
                    .take_while(|c| c.is_ascii())
                    .filter(|c| c.is_ascii_alphanumeric())
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                let rem_text = trimmed.trim_start_matches(|c: char| c.is_ascii());
                if !lead_ascii.is_empty() && !rem_text.is_empty() && rem_text.chars().all(is_han) {
                    if let (Some(rem_rec), Some(rem_q)) = (
                        rec_norm.strip_prefix(&lead_ascii),
                        norm_q.strip_prefix(&lead_ascii),
                    ) {
                        return han_tail_syllable_boundary_matches(
                            rem_q,
                            rem_rec,
                            rem_text.chars().count(),
                            fuzzy,
                        );
                    }
                }
            }
        }
    }
    false
}

fn han_tail_syllable_boundary_matches(
    norm_q: &str,
    rec_norm: &str,
    char_count: usize,
    fuzzy: &crate::pinyin::FuzzyPinyinConfig,
) -> bool {
    if char_count == 0 || norm_q.len() >= rec_norm.len() {
        return false;
    }
    if char_count == 1 {
        return crate::pinyin::is_valid_or_alias_syllable(rec_norm)
            || !fuzzy.expand_fuzzy(rec_norm).is_empty();
    }
    let Some(cuts) = crate::pinyin::split_pinyin_into_k_cuts(rec_norm, char_count, false)
        .or_else(|| crate::pinyin::split_pinyin_into_k_cuts(rec_norm, char_count, true))
    else {
        return false;
    };
    let Some(&last_len) = cuts.last() else {
        return false;
    };
    let last_start = rec_norm.len().saturating_sub(last_len);
    let last_syl = &rec_norm[last_start..];
    last_start < norm_q.len()
        && last_syl.len() >= 2
        && (crate::pinyin::is_valid_or_alias_syllable(last_syl)
            || !fuzzy.expand_fuzzy(last_syl).is_empty())
}

fn can_segment_as_full_syllables(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    let max_len = s.len().min(6);
    for len in (2..=max_len).rev() {
        if crate::pinyin::is_valid_syllable(&s[..len]) && can_segment_as_full_syllables(&s[len..]) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_explicit_choices_are_counted_separately() {
        let mut udict = UserDict::new();
        let t0 = 1_700_000_000;
        // 空格接受首选：只记上屏次数
        udict.record_commit_at_ex("shiyan", "实验", None, t0, false);
        udict.record_commit_at_ex("shiyan", "实验", None, t0 + 1, false);
        assert_eq!(udict.explicit_choice_count("shiyan", "实验"), 0);
        // 主动改选
        udict.record_commit_at_ex("shiyan", "誓言", None, t0 + 2, true);
        udict.record_commit_at_ex("shi'yan", "誓言", None, t0 + 3, true);
        assert_eq!(udict.explicit_choice_count("shiyan", "誓言"), 2, "编码按规范化之后的键计");
        assert_eq!(udict.records["shiyan\t誓言"].commit_count, 2);
        assert_eq!(udict.explicit_choice_count("shiyan", "食盐"), 0);
        assert_eq!(UserDict::new().explicit_choice_count("shiyan", "誓言"), 0);

        // 旧版本的词库文件没有 explicit_count：按 0 读入，其余照旧
        let json = serde_json::to_string(&udict).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        for record in value["records"].as_object_mut().unwrap().values_mut() {
            record.as_object_mut().unwrap().remove("explicit_count");
        }
        let old: UserDict = serde_json::from_value(value).unwrap();
        assert_eq!(old.explicit_choice_count("shiyan", "誓言"), 0);
        assert_eq!(old.records["shiyan\t誓言"].commit_count, 2);
        let reloaded: UserDict = serde_json::from_str(&json).unwrap();
        assert_eq!(reloaded.explicit_choice_count("shiyan", "誓言"), 2);
    }

    /// 每个测试一个独立的临时目录，结束时删掉
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("ime-core-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn test_each_save_uses_its_own_temporary_file() {
        let a = unique_tmp_path(Path::new("/some/dir/user_dict.json"));
        let b = unique_tmp_path(Path::new("/some/dir/user_dict.json"));
        assert_ne!(a, b);
        assert_eq!(a.parent(), Some(Path::new("/some/dir")));
        let name = a.file_name().unwrap().to_str().unwrap();
        let pid = std::process::id().to_string();
        assert!(name.starts_with(&format!("user_dict.json.{pid}.")), "{name}");
        assert!(name.ends_with(".tmp"), "{name}");

        // 存完之后目录里只有词库文件本身；返回的修改时间与长度就是文件现在的样子
        let dir = TempDir::new("tmpname");
        let path = dir.0.join("user_dict.json");
        let mut udict = UserDict::new();
        udict.record_commit_at("shiyan", "誓言", None, 1_700_000_000);
        let stamp = write_file_atomically(&path, &udict.to_json_bytes().unwrap()).unwrap();
        assert_eq!(FileStamp::probe(&path).unwrap(), Some(stamp));
        assert_eq!(file_names(&dir.0), ["user_dict.json"]);
        assert_eq!(FileStamp::probe(&dir.0.join("missing.json")).unwrap(), None);

        // 写不进去（上级目录不存在）时报错，也不留下临时文件
        let nowhere = dir.0.join("no-such-dir").join("user_dict.json");
        assert!(udict.save_to_file(&nowhere).is_err());
        assert_eq!(file_names(&dir.0), ["user_dict.json"]);
    }

    #[test]
    fn test_concurrent_saves_to_one_file_never_fail_or_corrupt_it() {
        // 以前所有写入方共用 user_dict.json.tmp：一方改名之后另一方的改名就找不到文件，
        // 或者把对方写了一半的内容改名成正式文件
        let dir = TempDir::new("concurrent");
        let path = dir.0.join("user_dict.json");
        let writers: Vec<_> = (0..8usize)
            .map(|w| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let mut udict = UserDict::new();
                    // 各个写入方的内容长短不一
                    for i in 0..(w + 1) * 40 {
                        udict.record_commit_at(&format!("ci{w}x{i}"), "词", None, 1_700_000_000);
                    }
                    for _ in 0..40 {
                        udict.save_to_file(&path).expect("save");
                        let loaded = UserDict::load_from_file(&path).expect("file is always complete");
                        assert!(loaded.records.len() % 40 == 0 && !loaded.records.is_empty());
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().expect("writer thread");
        }
        assert_eq!(file_names(&dir.0), ["user_dict.json"]);
    }

    #[test]
    fn test_stale_temporary_files_are_removed_but_fresh_and_foreign_ones_are_kept() {
        let dir = TempDir::new("stale");
        let path = dir.0.join("user_dict.json");
        for name in [
            "user_dict.json",
            "user_dict.json.123.4.tmp",
            "user_dict.json.tmp",
            "user_dict.json.abc.1.tmp",
            "other.json.123.4.tmp",
        ] {
            std::fs::write(dir.0.join(name), b"{}").unwrap();
        }
        // 刚写的不删：可能是别的进程正在写的
        assert_eq!(remove_stale_tmp_files(&path, Duration::from_secs(600)), 0);
        assert_eq!(file_names(&dir.0).len(), 5);
        // 够旧的只删符合 `<文件名>.<进程号>.<计数>.tmp` 的
        assert_eq!(remove_stale_tmp_files(&path, Duration::ZERO), 1);
        assert_eq!(
            file_names(&dir.0),
            ["other.json.123.4.tmp", "user_dict.json", "user_dict.json.abc.1.tmp", "user_dict.json.tmp"]
        );
    }

    #[test]
    fn test_context_choice_key_uses_the_last_three_characters() {
        // 末尾 3 个字符 + 规范化后的编码
        assert_eq!(
            UserDict::context_choice_key("野外露营要先", "shenghuo").as_deref(),
            Some("营要先\tshenghuo")
        );
        // 上文只有 2 个字符也可以；1 个或没有就不够区分语境
        assert_eq!(UserDict::context_choice_key("各位", "tongzhi").as_deref(), Some("各位\ttongzhi"));
        assert_eq!(UserDict::context_choice_key("我", "shiyan"), None);
        assert_eq!(UserDict::context_choice_key("", "shiyan"), None);
        // 末尾的空白与标点不算
        assert_eq!(
            UserDict::context_choice_key("理想很美好， ", "xianshi"),
            UserDict::context_choice_key("理想很美好", "xianshi")
        );
        assert_eq!(UserDict::context_choice_key("，。", "xianshi"), None);
        // 编码按个人词库的规则规范化（大小写、分隔符）
        assert_eq!(
            UserDict::context_choice_key("本周的", "Gong'Shi"),
            UserDict::context_choice_key("本周的", "gongshi")
        );
        assert_eq!(UserDict::context_choice_key("本周的", ""), None);
    }

    #[test]
    fn test_context_choice_is_scoped_to_context_and_code() {
        let mut udict = UserDict::new();
        assert_eq!(udict.context_choice("野外露营要先", "shenghuo"), None);
        udict.record_context_choice("野外露营要先", "shenghuo", "生火");
        assert_eq!(udict.context_choice("野外露营要先", "shenghuo"), Some("生火"));
        // 末尾 3 个字符相同就算同样的上文
        assert_eq!(udict.context_choice("明天去露营要先", "shenghuo"), Some("生火"));
        // 换了上文、换了编码都不生效
        assert_eq!(udict.context_choice("这就是我想要的", "shenghuo"), None);
        assert_eq!(udict.context_choice("野外露营要先", "shenghuo2"), None);
        // 不影响上文无关的个人词频
        assert_eq!(udict.user_boost("shenghuo", "生火"), 0.0);
        assert!(udict.records.is_empty());
        // 同一上文再次改选：覆盖
        udict.record_context_choice("野外露营要先", "shenghuo", "生活");
        assert_eq!(udict.context_choice("野外露营要先", "shenghuo"), Some("生活"));
        assert_eq!(udict.context_choices.len(), 1);
        // 上文太短：不记
        udict.record_context_choice("我", "shiyan", "誓言");
        assert_eq!(udict.context_choices.len(), 1);
    }

    #[test]
    fn test_context_choices_are_bounded_and_keep_the_newest() {
        // 每条的上文末尾 3 个字符都不同（把序号写成三位「百进制」汉字）
        let context = |i: usize| -> String {
            [i / 10_000 % 100, i / 100 % 100, i % 100]
                .iter()
                .map(|d| char::from_u32(0x4E00 + *d as u32).unwrap())
                .collect()
        };
        let mut udict = UserDict::new();
        let total = UserDict::MAX_CONTEXT_CHOICES + 10;
        for i in 0..total {
            udict.record_context_choice(&context(i), "shiyan", "誓言");
        }
        assert!(udict.context_choices.len() <= UserDict::MAX_CONTEXT_CHOICES);
        assert!(udict.context_choices.len() >= UserDict::MAX_CONTEXT_CHOICES / 2);
        // 最新的还在，最旧的被丢掉
        assert_eq!(udict.context_choice(&context(total - 1), "shiyan"), Some("誓言"));
        assert_eq!(udict.context_choice(&context(0), "shiyan"), None);
    }

    #[test]
    fn test_context_choices_survive_a_json_round_trip_and_old_files_still_load() {
        let mut udict = UserDict::new();
        udict.record_commit_at("shiyan", "实验", None, 1_700_000_000);
        udict.record_context_choice("我对天发誓这是我的", "shiyan", "誓言");
        let json = serde_json::to_string(&udict).unwrap();
        let loaded: UserDict = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.context_choice("我对天发誓这是我的", "shiyan"), Some("誓言"));
        assert_eq!(loaded.records.len(), 1);

        // 旧版本写出的文件里没有 context_choices 字段
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        value.as_object_mut().unwrap().remove("context_choices");
        let old: UserDict = serde_json::from_value(value).unwrap();
        assert!(old.context_choices.is_empty());
        assert_eq!(old.records.len(), 1);
    }

    #[test]
    fn test_sentence_choice_ignores_context_and_can_be_pieced_together_again() {
        let mut udict = UserDict::new();
        let keys = "womenxiacizaijian";
        udict.record_sentence_choice(keys, "我们下次再见", vec![(0, 5, 2), (5, 10, 2), (10, 17, 2)]);
        // 和主动改选过一次的词一样重
        udict.record_commit_ex("xiaci", "下次", None, true);
        let choice = udict.sentence_choice(keys).unwrap();
        assert_eq!((choice.text.as_str(), choice.count), ("我们下次再见", 1));
        assert!((choice.boost() - udict.user_boost("xiaci", "下次")).abs() < 0.01);
        let mut pins: Vec<_> = choice.pins().unwrap().into_iter().collect();
        pins.sort();
        let pin = |start, end, text: &str| (start, (end, text.to_string()));
        assert_eq!(pins, [pin(0, 5, "我们"), pin(5, 10, "下次"), pin(10, 17, "再见")]);
        // 不进词表：不参与联想、简拼和语音词表
        assert_eq!(udict.records.len(), 1);
        assert_eq!(udict.sentence_choice("womenxiacizai"), None);

        // 又改成这一句：更牢，但有上限；改成别的：覆盖，从头算
        for _ in 0..3 {
            udict.record_sentence_choice(keys, "我们下次再见", vec![(0, 17, 6)]);
        }
        let choice = udict.sentence_choice(keys).unwrap();
        assert_eq!((choice.count, choice.boost()), (4, 12.0));
        udict.record_sentence_choice(keys, "我们下次在建", vec![(0, 17, 6)]);
        assert_eq!(udict.sentence_choice(keys).unwrap().count, 1);
        assert_eq!(udict.sentence_choices.len(), 1);
    }

    #[test]
    fn test_sentence_choice_keeps_only_whole_sentences() {
        let mut udict = UserDict::new();
        udict.record_sentence_choice("wenzhaiji", "文摘集", vec![(0, 9, 3)]);
        udict.record_sentence_choice("goodmorning", "good morning", vec![(0, 11, 11)]);
        udict.record_sentence_choice("keyiyouhuadedif", "可以优化的地 f", vec![(0, 15, 7)]);
        assert!(udict.sentence_choices.is_empty());
        // 九宫格按数字记；中英混排的空格不算字数
        udict.record_sentence_choice("9426426648", "这个 APP 好用", vec![(0, 4, 2), (4, 7, 3), (7, 10, 2)]);
        let pins = udict.sentence_choice("9426426648").unwrap().pins().unwrap();
        assert_eq!(pins[&4], (7, "APP".to_string()));
        assert_eq!(pins[&7], (10, "好用".to_string()));

        // 分段和文字对不上（文件被改坏）：不拼
        let broken = |segments| SentenceChoice { text: "我们下次再见".into(), segments, count: 1, seq: 1 };
        assert_eq!(broken(vec![(0, 5, 2)]).pins(), None);
        assert_eq!(broken(vec![(0, 5, 2), (5, 17, 9)]).pins(), None);
        assert_eq!(broken(vec![(5, 5, 6)]).pins(), None);
        assert_eq!(broken(vec![]).pins(), None);
    }

    #[test]
    fn test_sentence_choices_are_bounded_and_survive_a_json_round_trip() {
        let mut udict = UserDict::new();
        let total = UserDict::MAX_SENTENCE_CHOICES + 10;
        for i in 0..total {
            udict.record_sentence_choice(&format!("9426{i:06}"), "我们下次再见", vec![(0, 10, 6)]);
        }
        assert!(udict.sentence_choices.len() <= UserDict::MAX_SENTENCE_CHOICES);
        assert!(udict.sentence_choices.len() >= UserDict::MAX_SENTENCE_CHOICES / 2);
        assert!(udict.sentence_choice(&format!("9426{:06}", total - 1)).is_some());
        assert!(udict.sentence_choice("9426000000").is_none());

        let json = serde_json::to_string(&udict).unwrap();
        let loaded: UserDict = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.sentence_choices, udict.sentence_choices);
        // 旧版本写出的文件里没有这个字段
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        value.as_object_mut().unwrap().remove("sentence_choices");
        let old: UserDict = serde_json::from_value(value).unwrap();
        assert!(old.sentence_choices.is_empty());
    }

    #[test]
    fn test_jianpin_matches_keep_every_record_of_a_word() {
        let mut udict = UserDict::new();
        // 全拼下主动改选一次，简拼下空格上屏三次：两条记录推导出的简拼都是 wzj
        udict.record_commit_ex("wenzhaiji", "文摘集", None, true);
        for _ in 0..3 {
            udict.record_commit_ex("wzj", "文摘集", None, false);
        }
        // 简拼 wzjh 以查询 wzj 开头：前缀匹配
        udict.record_commit_ex("wenzhaijihe", "文摘集合", None, false);
        // 推导不出 wzj 的不算
        udict.record_commit_ex("shiyan", "实验", None, false);

        let found: Vec<(String, String, f32, u32)> = udict
            .jianpin_matches("wzj")
            .into_iter()
            .map(|r| (r.code_key, r.text, r.dynamic_score, r.explicit_count))
            .collect();
        let keys: Vec<(&str, &str)> = found.iter().map(|(c, t, _, _)| (c.as_str(), t.as_str())).collect();
        assert_eq!(
            keys,
            [("wzj", "文摘集"), ("wenzhaiji", "文摘集"), ("wenzhaijihe", "文摘集合")],
            "同一个词的两条都在；精确匹配在前，再按记忆强度"
        );
        let close = |a: f32, b: f32| (a - b).abs() < 0.01;
        assert!(close(found[0].2, 8.4) && found[0].3 == 0, "{found:?}");
        assert!(close(found[1].2, 6.5) && found[1].3 == 1, "主动改选次数原样保留: {found:?}");
        assert!(close(found[2].2, 2.8 * 0.85), "前缀匹配乘 0.85: {found:?}");

        // top_jianpin_records 是同一份结果，每个词只留排在最前的那条
        let top: Vec<(String, String)> = udict
            .top_jianpin_records("wzj")
            .into_iter()
            .map(|r| (r.code_key, r.text))
            .collect();
        assert_eq!(
            top,
            [("wzj".to_string(), "文摘集".to_string()), ("wenzhaijihe".to_string(), "文摘集合".to_string())]
        );

        // 全拼查询、太短的查询：没有结果
        assert!(udict.jianpin_matches("wenzhaiji").is_empty());
        assert!(udict.jianpin_matches("w").is_empty());
    }

    #[test]
    fn test_time_decay_user_dict() {
        let mut udict = UserDict::new();
        let t0 = 1_700_000_000;
        udict.record_commit_at("jishu", "级数", Some("傅里叶"), t0);

        let boost_immediate = udict.user_boost_at("jishu", "级数", t0);
        assert!(boost_immediate >= 2.5);

        // 30 天后权重应显著衰减
        let t_later = t0 + 30 * 86400;
        let boost_later = udict.user_boost_at("jishu", "级数", t_later);
        assert!(boost_later < boost_immediate * 0.15);
    }

    #[test]
    fn test_prefix_matches_enforces_last_syllable_boundary_and_sanitize_purges_mismatched_entries() {
        let mut udict = UserDict::new();
        udict.record_commit_ex("xionghan", "凶悍", None, false);
        udict.record_commit_ex("wuzengji", "武增吉", None, true);
        udict.record_commit_ex("shishenme", "是什么", None, false);
        udict.record_commit_ex("shishenmeyz", "是什么印章", None, true);
        udict.record_commit_ex("shishenmyz", "是什么印章", None, true);
        udict.record_commit_ex("shishenmeyzh", "是什么印章", None, true);
        udict.record_commit_ex("shishenmeyinz", "是什么印章", None, true);
        udict.record_commit_ex("shishenmeyinzhang", "是什么印章", None, true);
        udict.record_commit_ex("shishenmede", "是什么的", None, true);
        udict.record_commit_ex("nihaoma", "你好吗", None, true);
        udict.record_commit_ex("tongbudaogithub", "同步到 GitHub", None, true);

        // 合法末音节未完前缀：最后一个字已经起头、仅缺尾字母
        let pm_xh: Vec<String> = udict.top_prefix_records("xiongh").into_iter().map(|r| r.text).collect();
        assert_eq!(pm_xh, vec!["凶悍"]);
        let pm_wzj: Vec<String> = udict.top_prefix_records("wuzengj").into_iter().map(|r| r.text).collect();
        assert_eq!(pm_wzj, vec!["武增吉"]);
        let pm_ssm: Vec<String> = udict.top_prefix_records("shishenm").into_iter().map(|r| r.text).collect();
        assert_eq!(pm_ssm, vec!["是什么"], "shishenm 只能匹配 3 字「是什么」，绝不能跨字数拉起「是什么印章」或「是什么的」");
        let pm_yz: Vec<String> = udict.top_prefix_records("shishenmeyinzh").into_iter().map(|r| r.text).collect();
        assert_eq!(pm_yz, vec!["是什么印章"], "敲到第 5 字末音节半截时可正常补全");

        // 尚未敲到末字的前缀不得提前劫持更长词条
        assert!(udict.prefix_matches("shish").is_empty(), "shish 不得提前拉起 shishenme -> 是什么");
        assert!(udict.prefix_matches("nih").is_empty(), "nih 不得提前拉起 nihaoma -> 你好吗");
        assert!(udict.prefix_matches("tongbud").is_empty(), "tongbud 不得在 GitHub 未起头时拉起 同步到 GitHub");
        let pm_gh: Vec<String> = udict.top_prefix_records("tongbudaogith").into_iter().map(|r| r.text).collect();
        assert_eq!(pm_gh, vec!["同步到 GitHub"]);

        // 音系错配防污染与历史 user_dict.json 自动自洁
        assert!(UserDict::is_polluted_entry("shishenm", "是什么印章"));
        assert!(UserDict::is_polluted_entry("ssm", "是什么印章"));
        assert!(UserDict::is_polluted_entry("wzj", "文摘集合"));
        assert!(UserDict::is_polluted_entry("nih", "你好吗"));

        // 合法全拼、混简拼、末音节未完、易错音、邻键错拼、中英混输绝不误杀
        for (k, v) in [
            ("shishenmeyz", "是什么印章"),
            ("shishenmyz", "是什么印章"),
            ("shishenmeyzh", "是什么印章"),
            ("shishenm", "是什么"),
            ("xiongh", "凶悍"),
            ("wuzengj", "武增吉"),
            ("wzj", "文摘集"),
            ("keyiyouhuadedif", "可以优化的地方"),
            ("hundun", "馄饨"),
            ("renfuomeishi", "人多没事"),
            ("chenxianzaiai", "趁现在 AI"),
            ("github", "GitHub"),
            ("ci0x0", "词"),
        ] {
            assert!(!UserDict::is_polluted_entry(k, v), "legitimate entry ({k}, {v}) must not be flagged");
        }

        // 模拟旧版本已写入磁盘的污染条目 ("shishenm", "是什么印章")：load_from_file 必须自动清理
        let dir = TempDir::new("sanitize-mismatched");
        let path = dir.0.join("user_dict.json");
        let mut dirty = UserDict::new();
        dirty.record_commit_ex("shishenmeyz", "是什么印章", None, true);
        dirty.records.insert(
            "shishenm\t是什么印章".to_string(),
            UserWordRecord {
                text: "是什么印章".to_string(),
                code_key: "shishenm".to_string(),
                dynamic_score: 6.5,
                last_updated_secs: 1_700_000_000,
                commit_count: 2,
                last_seq: 99,
                explicit_count: 1,
                syllable_code: None,
                typed_word: false,
            },
        );
        dirty
            .custom_words
            .insert("shishenm".to_string(), vec!["是什么印章".to_string()]);
        dirty.save_to_file(&path).unwrap();

        let cleaned = UserDict::load_from_file(&path).unwrap();
        assert!(!cleaned.records.contains_key("shishenm\t是什么印章"));
        assert!(cleaned.top_user_records("shishenm").is_empty());
        assert!(cleaned.records.contains_key("shishenmeyz\t是什么印章"));
    }

    #[test]
    fn typed_english_words_survive_saving_but_raw_letters_do_not() {
        let dir = TempDir::new("typed-words");
        let path = dir.0.join("user_dict.json");
        let mut dict = UserDict::new();
        dict.record_typed_word("apple", None, true);
        dict.record_commit_ex("apple", "AppleWatch", None, true);
        // 没查过词库的照敲字母照旧不收，旧版本写进文件里的读入时清掉
        dict.record_commit_ex("youxuandesh", "youxuandesh", None, true);
        assert_eq!(dict.commit_count("youxuandesh", "youxuandesh"), 0);
        let mut stale = dict.records["apple\tapple"].clone();
        (stale.text, stale.code_key, stale.typed_word) = ("p".into(), "p".into(), false);
        dict.records.insert("p\tp".to_string(), stale);
        dict.custom_words.insert("p".to_string(), vec!["p".to_string()]);
        dict.save_to_file(&path).unwrap();

        let loaded = UserDict::load_from_file(&path).unwrap();
        assert!(!loaded.records.contains_key("p\tp") && !loaded.custom_words.contains_key("p"));
        let words: Vec<String> = loaded.top_user_records("apple").into_iter().map(|r| r.text).collect();
        assert_eq!(words, ["AppleWatch", "apple"]);
        assert!(loaded.user_boost("apple", "apple") > 6.0);
        // 只管敲全的那串字母
        assert!(loaded.prefix_matches("appl").iter().all(|r| r.text != "apple"));
        // 别的记录不多写这个字段
        let json = std::fs::read_to_string(&path).unwrap();
        assert_eq!(json.matches("typed_word").count(), 1);
    }

    #[test]
    fn test_context_choice_key_respects_newline_boundary() {
        assert_eq!(UserDict::context_choice_key("野外露营要先\n", "shenghuo"), None);
        assert_eq!(UserDict::context_choice_key("野外露营要先\r\n   ", "shenghuo"), None);
        assert_eq!(
            UserDict::context_choice_key("野外露营要先\n这里", "shenghuo").as_deref(),
            Some("这里\tshenghuo")
        );
    }
}
