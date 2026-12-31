//! 语音识别个人词库偏置与同音词纠错：
//! 1. `voice_vocabulary`：从个人词库中按「个人罕用词优先 + 衰减记忆分」提取偏置词表，交给系统端侧听写器；
//! 2. `correct_voice_transcript`：识别器不认识用户的人名、专有名词时会写成同音字（`王方` 写成 `王芳`、`晓彤` 写成 `小彤`），
//!    这里把它们换回用户的写法。换不换由一次比较决定（见 [`EVIDENCE_FLOOR`]）：这句话照识别器写的有多通顺，
//!    与「这个位置说的是用户的这个词」有多可能，后者明显占优才换。常用词、跨词边界的字串、长词里的一截都由这个比较排除，
//!    不另设规则。

use crate::decoder::split_raw_pinyin_to_char_spans;
use crate::pinyin::{canonical_syllable, is_valid_or_alias_syllable, VALID_PINYIN_SYLLABLES};
use crate::shuangpin::is_only_begun;
use crate::trigram_decoder::TRIGRAM_OOV_SCORE;
use crate::user_dict::{UserDict, UserWordRecord};
use crate::ImeCoreEngine;
use ime_lexicon::{CompiledLexicon, TrigramLm};
use std::collections::{HashMap, HashSet};

const MIN_COMMITS: u32 = 3;
const MIN_EXPLICIT: u32 = 1;
const RARE_MARGIN: f32 = 2.5;
const CONFLICT_COMMITS: u32 = 2;
const VOCAB_PRESELECT_LIMIT: usize = 400;

/// 证据低于这个数才换。证据 = 原句的分 −（同一句把这几个字换成 [`NAME_SLOT_WORDS`] 的分，扣掉这些词自身的词频）
/// + 声调不合的罚分，都是 `log10` 概率，和三元模型同一刻度。减完剩下的就是「识别器写的这几个字自身有多常见、
/// 和前后文有多搭」，拿来和用户说这个词的先验概率比。这个数约等于每说两百万个词才提到一次；教过的名字实际说得多得多，
/// 差额是安全余量，因为把对的改错比漏改一个名字更糟
const EVIDENCE_FLOOR: f32 = -6.3;
/// 每个字声调和用户的词不合，证据加这么多：识别器写错字时声调大多还是对的（合成语音实测约 95%），
/// 声调不合多半是真的在说另一个词（礼花 / 李华）。只罚不禁，因为口音和连读会变调
const TONE_MISMATCH: f32 = 1.2;
/// 三个字以上的名字，姓常和虚词、动词同音：「我和欣怡去吃饭」里的「和欣怡」听起来就是「何欣怡」，说的却是「和」加一个名字。
/// 识别器写的第一个字能带名字的，按「这个字 + 名字」也算一遍；名字恰好是写出来的那几个字，打千分之一的折扣
///（折扣再小，句首的「从晓宇那边」也不会改成「丛晓宇那边」，但「汪、余、汤」写成同音的常见姓「王、于、唐」时漏改更多，不划算）
const BARE_NAME: f32 = 3.0;
/// 一个字单独成词、后面跟一个名字，低于这个数就不算能带名字：和、从、问、陪、催都在 -4.6 以上，
/// 吴、郭、姚这样的姓在 -5 上下（写成「吴增吉」的「武增吉」照样要改）
const TAKES_A_NAME: f32 = -4.65;
/// 「这个位置适合放一个人、一样东西或一家单位的名字」用这几个词代表：它们在三元模型里的搭配最全，
/// 真实的名字各自只有零星几条，看不出一个位置适不适合放名字
const NAME_SLOT_WORDS: [&str; 6] = ["他", "她", "我", "你", "它", "公司"];
/// 比较时往两边各看这么多字，遇到标点为止
const CONTEXT_CHARS: usize = 10;
/// 最长的音节（zhuang）
const MAX_SYLLABLE_LETTERS: usize = 6;
/// 三元模型的词最长 6 字
const MAX_WORD_CHARS: usize = 6;
/// 这么久没打过，先验减半
const PRIOR_FADE_DAYS: f32 = 30.0;

/// 带调音节 → 字，每个常用字一个读音
static TONE_TABLE: &str = include_str!("../../../data/tones/han_tones.tsv");

#[inline]
fn is_han(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c)
}

#[inline]
fn is_all_han(s: &str) -> bool {
    !s.is_empty() && s.chars().all(is_han)
}

/// 将个人词条的 `(code_key, text)` 拆成逐字规范化全拼音节列表（如 `["wang", "fang"]`）；
/// 简拼或无法按字数对齐的记录返回 `None`。
fn syllables_for_record(code_key: &str, text: &str) -> Option<Vec<String>> {
    let norm = UserDict::normalize_key(code_key);
    if norm.is_empty() || !is_all_han(text) {
        return None;
    }
    let spans = split_raw_pinyin_to_char_spans((&norm).into(), 0, norm.len(), text)?;
    if spans.iter().any(|sp| !is_valid_or_alias_syllable(&sp.code_key)) {
        return None;
    }
    Some(
        spans
            .into_iter()
            .map(|sp| canonical_syllable(&sp.code_key).to_string())
            .collect(),
    )
}

/// 判断 `(syl_key, text)` 是否为相对系统词库的「个人罕用词」：词库里没有，或者明显不如同音的首选常用
fn classify_rare_word(lexicon: &CompiledLexicon, syl_key: &str, text: &str) -> bool {
    let mut min_cost = f32::INFINITY;
    let mut word_cost = f32::INFINITY;
    for id in lexicon.syllable_trie().exact_lookup(syl_key).iter() {
        let entry = lexicon.entry(id);
        min_cost = min_cost.min(entry.cost());
        if entry.text() == text {
            word_cost = word_cost.min(entry.cost());
        }
    }
    word_cost.is_infinite() || word_cost >= min_cost + RARE_MARGIN
}

/// 汉字 → 词库里的所有读音
type Readings = HashMap<char, Vec<&'static str>>;

/// 一段文字里每个汉字的所有读音：把各音节下的单字过一遍，只留文字里有的
fn readings_of(lexicon: &CompiledLexicon, text: &[char]) -> Readings {
    let mut readings: Readings = text.iter().filter(|&&ch| is_han(ch)).map(|&ch| (ch, Vec::new())).collect();
    let trie = lexicon.syllable_trie();
    for &syl in VALID_PINYIN_SYLLABLES {
        for id in trie.exact_lookup(syl).iter() {
            let mut chars = lexicon.entry(id).text().chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                if let Some(syls) = readings.get_mut(&ch) {
                    if syls.last() != Some(&syl) {
                        syls.push(syl);
                    }
                }
            }
        }
    }
    readings
}

/// 文字里相邻两个字所有可能的拼音（不带分隔）。个人词的编码不以其中之一开头，就不可能在这段文字里有同音字串：
/// 个人词库可能有上万条，这样不用逐条切音节
fn pair_codes(text: &[char], readings: &Readings) -> HashSet<String> {
    let spelled = |ch: &char| {
        let syls = readings.get(ch).map_or(&[][..], Vec::as_slice);
        // 编码里的 lve、nve 也可能是照敲的 lue、nue
        syls.iter().flat_map(|&syl| match syl {
            "lve" => vec!["lve", "lue"],
            "nve" => vec!["nve", "nue"],
            _ => vec![syl],
        })
    };
    text.windows(2)
        .flat_map(|pair| spelled(&pair[0]).flat_map(|first| spelled(&pair[1]).map(move |second| format!("{first}{second}"))))
        .collect()
}

/// 读作 `syl` 时的声调（1~4，5 是轻声）；多音字的次要读音、表里没有的字返回 `None`
fn tone_of(ch: char, syl: &str) -> Option<u8> {
    TONE_TABLE.lines().find_map(|line| {
        let (toned, chars) = line.strip_prefix(syl)?.split_once('\t')?;
        let tone = toned.parse().ok()?;
        chars.contains(ch).then_some(tone)
    })
}

/// 两种写法有几个字声调不同（声调不明的不算）
fn tone_mismatches(a: &[char], b: &[char], syls: &[String]) -> usize {
    a.iter()
        .zip(b)
        .zip(syls)
        .filter(|((x, y), syl)| {
            x != y
                && matches!((tone_of(**x, syl), tone_of(**y, syl)), (Some(tx), Some(ty)) if tx != ty)
        })
        .count()
}

/// 一段文字切词时的一条边：到 `end` 为止是一个词
struct WordEdge {
    end: usize,
    /// 三元模型里的词号；没有三元模型时不用
    id: u32,
    /// 不经三元模型的那部分分数：生字的罚分，或者没有三元模型时整个词的词频
    base: f32,
}

/// 给一句话打分：最好的一种切词方式的 `log10` 概率。有三元模型时看前后词的搭配，
/// 没有（词库还没下载完）时只看词库里的词频，这样只有不成词的字串才会被换
struct SentenceScorer<'a> {
    lexicon: &'a CompiledLexicon,
    lm: Option<&'a TrigramLm>,
    readings: &'a Readings,
}

impl SentenceScorer<'_> {
    /// 从每个字开始的所有词
    fn word_edges(&self, chars: &[char]) -> Vec<Vec<WordEdge>> {
        (0..chars.len()).map(|i| self.words_from(chars, i)).collect()
    }

    fn words_from(&self, chars: &[char], start: usize) -> Vec<WordEdge> {
        let limit = (start + MAX_WORD_CHARS).min(chars.len());
        let mut edges = Vec::new();
        let mut text = String::with_capacity(MAX_WORD_CHARS * 3);
        if let Some(lm) = self.lm {
            for end in start + 1..=limit {
                text.push(chars[end - 1]);
                match lm.word_id(&text) {
                    Some(id) => edges.push(WordEdge { end, id, base: 0.0 }),
                    None if end == start + 1 => {
                        let unk = lm.unk_id();
                        edges.push(WordEdge { end, id: unk, base: TRIGRAM_OOV_SCORE - lm.unigram(unk).0 });
                    }
                    None => {}
                }
            }
            return edges;
        }

        let trie = self.lexicon.syllable_trie();
        // 沿着每个字的各种读音往下走
        let mut nodes = vec![0u32];
        for end in start + 1..=limit {
            let ch = chars[end - 1];
            text.push(ch);
            let syls = self.readings.get(&ch).map_or(&[][..], Vec::as_slice);
            nodes = nodes
                .iter()
                .filter_map(|&node| if end == start + 1 { Some(node) } else { trie.advance_node(node, "'") })
                .flat_map(|node| syls.iter().filter_map(move |syl| trie.advance_node(node, syl)))
                .collect();
            let cost = nodes
                .iter()
                .flat_map(|&node| trie.exact_entries(node).iter())
                .map(|id| self.lexicon.entry(id))
                .filter(|entry| entry.text() == text)
                .map(|entry| entry.cost())
                .fold(f32::INFINITY, f32::min);
            if cost.is_finite() {
                edges.push(WordEdge { end, id: 0, base: -cost / std::f32::consts::LN_10 });
            } else if end == start + 1 {
                edges.push(WordEdge { end, id: 0, base: TRIGRAM_OOV_SCORE });
            }
            if nodes.is_empty() {
                break;
            }
        }
        edges
    }

    /// 整段的分。`slot = (from, to, 词号)`：这几个字当成一个指定的词，它自身的词频不算，只算它和前后文的搭配
    fn score(&self, edges: &[Vec<WordEdge>], at_start: bool, slot: Option<(usize, usize, u32)>) -> f32 {
        let n = edges.len();
        let first = self.lm.map_or(0, |lm| if at_start { lm.bos_id() } else { lm.unk_id() });
        // 每个位置、每种末词长度留最好的一条：(分数, 前一个词, 末词)
        let mut states: Vec<Vec<(f32, u32, u32)>> = vec![Vec::new(); n + 1];
        states[0].push((0.0, first, first));
        for start in 0..n {
            let from = std::mem::take(&mut states[start]);
            if from.is_empty() {
                continue;
            }
            let mut extend = |end: usize, id: u32, base: f32| {
                let best = from
                    .iter()
                    .map(|&(s, a, b)| (s + base + self.lm.map_or(0.0, |lm| lm.score(a, b, id)), b, id))
                    .max_by(|x, y| x.0.total_cmp(&y.0));
                states[end].extend(best);
            };
            match slot {
                Some((s, e, id)) if start == s => {
                    extend(e, id, self.lm.map_or(0.0, |lm| -lm.unigram(id).0));
                }
                _ => {
                    for edge in &edges[start] {
                        if slot.is_none_or(|(s, _, _)| start > s || edge.end <= s) {
                            extend(edge.end, edge.id, edge.base);
                        }
                    }
                }
            }
        }
        states[n].iter().map(|state| state.0).fold(f32::NEG_INFINITY, f32::max)
    }

    /// `chars[from..to]` 是识别器写的字，`name` 是用户的词。返回证据（见 [`EVIDENCE_FLOOR`]，不含声调）：
    /// 越低，这几个字越不像是真的说了的词
    fn evidence(&self, chars: &[char], from: usize, to: usize, name: &[char]) -> f32 {
        // 往两边走到标点为止，标点本身也算上文
        let mut left = from;
        while left > 0 && from - left < CONTEXT_CHARS && (left == from || is_han(chars[left])) {
            left -= 1;
        }
        let mut right = to;
        while right < chars.len() && right - to < CONTEXT_CHARS && (right == to || is_han(chars[right - 1])) {
            right += 1;
        }
        let edges = self.word_edges(&chars[left..right]);
        let at_start = left == 0;
        let mut written = self.score(&edges, at_start, None);
        if to - from >= 3 && chars[from] != name[0] {
            let alone = self.word_edges(&chars[from..to]);
            if self.score_as_name(&alone, false, 1, to - from, None) >= TAKES_A_NAME {
                let bare = self.score_as_name(&edges, at_start, from + 1 - left, to - left, None);
                written = written.max(bare - BARE_NAME);
            }
        }
        written - self.score_as_name(&edges, at_start, from - left, to - left, Some(name))
    }

    /// 同一段话，`from..to` 这几个字当成一个名字：代表词取平均，名字自身有多常见不算在内。
    /// 给了 `name`、它自己也在模型里的话，它自己的搭配另算一份
    fn score_as_name(&self, edges: &[Vec<WordEdge>], at_start: bool, from: usize, to: usize, name: Option<&[char]>) -> f32 {
        let Some(lm) = self.lm else {
            return self.score(edges, at_start, Some((from, to, 0)));
        };
        let own = name.and_then(|name| lm.word_id(&name.iter().collect::<String>()));
        let slots: Vec<f32> = NAME_SLOT_WORDS
            .iter()
            .filter_map(|word| lm.word_id(word))
            .chain(own)
            .map(|id| self.score(edges, at_start, Some((from, to, id))))
            .collect();
        let best = slots.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let sum: f32 = slots.iter().map(|score| 10f32.powf(score - best)).sum();
        best + (sum / NAME_SLOT_WORDS.len() as f32).log10()
    }
}

/// 用户说这个词的先验随用得少、隔得久而下降（`log10`，至多 0）：刚打过 [`MIN_COMMITS`] 次就算满，再多也不加。
/// 常用的名字几个月没打也还认，只打过几次的慢慢要更强的证据
fn prior_fade(commits: u32, days: f32) -> f32 {
    let rate = commits as f32 / MIN_COMMITS as f32 * PRIOR_FADE_DAYS / (PRIOR_FADE_DAYS + days);
    rate.log10().min(0.0)
}

impl ImeCoreEngine {
    /// 提取用于端侧语音识别偏置（`AnalysisContext.contextualStrings`）的个人词表。
    ///
    /// 聚焦 2~6 字中文词组/人名与含大写的英文专名：
    /// - 主动改选过 1 次（`explicit_count >= 1`）或累计上屏 >= 2 次即可入选；
    /// - 个人罕用词排在最前，其余按衰减记忆分与提交次数降序去重。
    pub fn voice_vocabulary(&self, max_words: usize) -> Vec<String> {
        if max_words == 0 || self.user_dict.records.is_empty() {
            return Vec::new();
        }

        let mut preselected: Vec<(&UserWordRecord, &str, f32, bool)> = self
            .user_dict
            .records
            .values()
            .filter_map(|rec| {
                if (rec.commit_count < 2 && rec.explicit_count == 0)
                    || rec.typed_word
                    || UserDict::is_polluted_entry(&rec.code_key, &rec.text)
                {
                    return None;
                }
                let trimmed = rec.text.trim();
                let char_cnt = trimmed.chars().count();
                let has_han = trimmed.chars().any(is_han);
                let valid = if has_han {
                    (2..=6).contains(&char_cnt)
                } else {
                    trimmed.is_ascii()
                        && (2..=20).contains(&trimmed.len())
                        && trimmed.bytes().any(|b| b.is_ascii_uppercase())
                };
                if !valid {
                    return None;
                }
                let decayed = self.user_dict.user_boost(&rec.code_key, &rec.text);
                if decayed <= 0.0 {
                    return None;
                }
                Some((rec, trimmed, decayed, has_han))
            })
            .collect();

        preselected.sort_by(|a, b| {
            b.2.partial_cmp(&a.2)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.0.commit_count.cmp(&a.0.commit_count))
                .then_with(|| a.1.cmp(b.1))
        });
        preselected.truncate(VOCAB_PRESELECT_LIMIT);

        let mut ranked: Vec<(bool, f32, u32, &str)> = preselected
            .into_iter()
            .map(|(rec, trimmed, decayed, has_han)| {
                let is_rare = if has_han {
                    syllable_for_vocab(&self.lexicon, &rec.code_key, trimmed)
                } else {
                    true
                };
                (is_rare, decayed, rec.commit_count, trimmed)
            })
            .collect();

        ranked.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.3.cmp(b.3))
        });

        let mut seen = HashSet::with_capacity(max_words.min(ranked.len()));
        let mut out = Vec::with_capacity(max_words.min(ranked.len()));
        for (_, _, _, word) in ranked {
            if seen.insert(word) {
                out.push(word.to_string());
                if out.len() >= max_words {
                    break;
                }
            }
        }
        out
    }

    /// 把识别器写成同音字的个人罕用词（人名、专有名词）换回用户的写法，如 `王芳 -> 王方`、`伍增及 -> 武增吉`。
    /// 用户主动改选过、又不是词库里的首选的词才参加；逐个同音窗口比较证据，见 [`EVIDENCE_FLOOR`]
    pub fn correct_voice_transcript(&self, text: &str) -> String {
        if text.is_empty() || self.user_dict.records.is_empty() {
            return text.to_string();
        }

        struct Winner {
            text: Vec<char>,
            syls: Vec<String>,
            norm_key: String,
            decayed: f32,
            /// 证据低于这个数才换
            floor: f32,
        }
        let chars: Vec<char> = text.chars().collect();
        let readings = readings_of(&self.lexicon, &chars);
        let codes = pair_codes(&chars, &readings);
        let mut winners_map: HashMap<String, Winner> = HashMap::new();
        let now = UserDict::now_secs();

        for rec in self.user_dict.records.values() {
            if rec.commit_count < MIN_COMMITS
                || rec.explicit_count < MIN_EXPLICIT
                || !(2..=MAX_SYLLABLE_LETTERS * 2)
                    .any(|len| rec.code_key.get(..len).is_some_and(|code| codes.contains(code)))
                || UserDict::is_polluted_entry(&rec.code_key, &rec.text)
            {
                continue;
            }
            let trimmed = rec.text.trim();
            if !(2..=MAX_WORD_CHARS).contains(&trimmed.chars().count()) || !is_all_han(trimmed) {
                continue;
            }
            let Some(syls) = syllables_for_record(&rec.code_key, trimmed) else {
                continue;
            };
            // 没敲完时记下的（单敲 `a` 选的「安」）不是读音，拿去对读音会改错字
            if syls.iter().zip(trimmed.chars()).any(|(syl, ch)| is_only_begun(syl, ch, &self.lexicon)) {
                continue;
            }
            let syl_key = syls.join("'");
            if !classify_rare_word(&self.lexicon, &syl_key, trimmed) {
                continue;
            }
            let decayed = self.user_dict.user_boost_at(&rec.code_key, &rec.text, now);
            let better = winners_map.get(&syl_key).is_none_or(|prev| {
                decayed > prev.decayed || (decayed == prev.decayed && trimmed.chars().lt(prev.text.iter().copied()))
            });
            if better {
                let days = now.saturating_sub(rec.last_updated_secs) as f32 / 86_400.0;
                let winner = Winner {
                    text: trimmed.chars().collect(),
                    norm_key: UserDict::normalize_key(&syl_key),
                    syls,
                    decayed,
                    floor: EVIDENCE_FLOOR + prior_fade(rec.commit_count, days),
                };
                winners_map.insert(syl_key, winner);
            }
        }

        if winners_map.is_empty() {
            return text.to_string();
        }

        // 长词优先、同长度高记忆权重优先
        let mut winners: Vec<Winner> = winners_map.into_values().collect();
        winners.sort_by(|a, b| {
            (b.text.len().cmp(&a.text.len()))
                .then_with(|| b.decayed.total_cmp(&a.decayed))
                .then_with(|| a.text.cmp(&b.text))
        });

        let scorer = SentenceScorer { lexicon: &self.lexicon, lm: self.trigram_lm.as_ref(), readings: &readings };
        // 识别器写对了的个人词，不许别的词跨在它上面改掉一半（和[嘉欣] 不是 何佳欣）
        let known: Vec<(usize, usize)> = winners
            .iter()
            .flat_map(|w| {
                let k = w.text.len();
                chars.windows(k).enumerate().filter(move |(_, part)| *part == w.text).map(move |(at, _)| (at, at + k))
            })
            .collect();
        let mut out = String::with_capacity(text.len());
        let mut i = 0usize;

        while i < chars.len() {
            let replacement = winners.iter().find(|w| {
                let k = w.text.len();
                let Some(written) = chars.get(i..i + k) else {
                    return false;
                };
                // 已经是目标词本身：原样保留并跳过
                if written == w.text {
                    return true;
                }
                if known.iter().any(|&(from, to)| from < i + k && i < to && (from < i || to > i + k)) {
                    return false;
                }
                if !written.iter().zip(&w.syls).all(|(ch, syl)| readings.get(ch).is_some_and(|syls| syls.contains(&syl.as_str()))) {
                    return false;
                }
                // 用户自己也用同一编码多次打过这个写法：两个词并存，不替换
                let written_text: String = written.iter().collect();
                let own_commits = self
                    .user_dict
                    .records
                    .get(&format!("{}\t{written_text}", w.norm_key))
                    .map_or(0, |r| r.commit_count);
                if own_commits >= CONFLICT_COMMITS {
                    return false;
                }
                let evidence = scorer.evidence(&chars, i, i + k, &w.text);
                let mismatches = tone_mismatches(written, &w.text, &w.syls) as f32;
                evidence + TONE_MISMATCH * mismatches < w.floor
            });
            match replacement {
                Some(w) => {
                    out.extend(&w.text);
                    i += w.text.len();
                }
                None => {
                    out.push(chars[i]);
                    i += 1;
                }
            }
        }

        out
    }
}

fn syllable_for_vocab(lexicon: &CompiledLexicon, code_key: &str, trimmed: &str) -> bool {
    syllables_for_record(code_key, trimmed)
        .is_some_and(|syls| classify_rare_word(lexicon, &syls.join("'"), trimmed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn load_engine() -> ImeCoreEngine {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let trigram_lm =
            ImeCoreEngine::load_adjacent_trigram_lm(&root.join("data/compiled/merged_lexicon.bin"));
        let lexicon = CompiledLexicon::load_or_build_default(root).expect("load lexicon");
        let mut engine = ImeCoreEngine::new(lexicon);
        engine.set_trigram_lm(trigram_lm);
        engine
    }

    /// 完整词库加三元模型（和手机上下载的相同）；本机没有这两个文件就返回 `None`
    fn full_engine() -> Option<ImeCoreEngine> {
        let engine = load_engine();
        (engine.trigram_lm.is_some() && engine.lexicon.entry_count() > 500_000).then_some(engine)
    }

    /// 像打字那样教会：第一次在候选里改选，之后都是首选
    fn teach(engine: &mut ImeCoreEngine, words: &[(&str, &str)]) {
        for (code, word) in words {
            for picked in [true, false, false] {
                engine.user_dict.record_commit_ex(code, word, None, picked);
            }
        }
    }

    const NAMES: [(&str, &str); 14] = [
        ("lihua", "李华"),
        ("jingyi", "静怡"),
        ("shiyu", "诗雨"),
        ("shijie", "世杰"),
        ("jiayi", "佳怡"),
        ("hanmei", "韩梅"),
        ("chenchen", "晨晨"),
        ("liwei", "李伟"),
        ("xixi", "希希"),
        ("zhangli", "张丽"),
        ("liqi", "李琪"),
        ("zhuyi", "朱怡"),
        ("xinyi", "欣怡"),
        ("wudi", "吴迪"),
    ];

    #[test]
    fn test_voice_corrects_rare_personal_name_wangfang() {
        let mut engine = load_engine();
        engine.user_dict.record_commit_ex("wangfang", "王方", None, true);
        engine.user_dict.record_commit_ex("wangfang", "王方", None, false);
        engine.user_dict.record_commit_ex("wangfang", "王方", None, false);

        assert_eq!(engine.correct_voice_transcript("我跟王芳说了"), "我跟王方说了");
    }

    #[test]
    fn test_voice_does_not_replace_when_not_rare_shiyan() {
        let mut engine = load_engine();
        for _ in 0..3 {
            engine.user_dict.record_commit_ex("shiyan", "誓言", None, true);
        }

        assert_eq!(engine.correct_voice_transcript("这个实验很重要"), "这个实验很重要");
    }

    #[test]
    fn test_voice_never_replaces_common_word_below_floor_luodi() {
        let mut engine = load_engine();
        for _ in 0..3 {
            engine.user_dict.record_commit_ex("luodi", "罗迪", None, true);
        }

        assert_eq!(engine.correct_voice_transcript("落地机柜"), "落地机柜");
    }

    #[test]
    fn test_voice_corrects_oov_personal_names_including_uncomposed_chars_and_3char_names() {
        let mut engine = load_engine();
        engine.user_dict.record_commit_ex("xiaotong", "晓彤", None, true);
        engine.user_dict.record_commit_ex("xiaotong", "晓彤", None, false);
        engine.user_dict.record_commit_ex("xiaotong", "晓彤", None, false);

        engine.user_dict.record_commit_ex("wuzengji", "武增吉", None, true);
        engine.user_dict.record_commit_ex("wuzengji", "武增吉", None, false);
        engine.user_dict.record_commit_ex("wuzengji", "武增吉", None, false);

        // 既能纠词库词「小童」，也能纠 SpeechTranscriber 实际产出的单字拼接「小彤」与三字未登录名「伍增及 / 吴增吉」
        assert_eq!(engine.correct_voice_transcript("小童明天来"), "晓彤明天来");
        assert_eq!(
            engine.correct_voice_transcript("我跟小彤和伍增及明天下午来公司签合同"),
            "我跟晓彤和武增吉明天下午来公司签合同"
        );
        assert_eq!(
            engine.correct_voice_transcript("找吴增吉签字"),
            "找武增吉签字"
        );
    }

    #[test]
    fn test_voice_never_corrupts_cross_word_boundaries() {
        let mut engine = load_engine();
        for _ in 0..3 {
            engine.user_dict.record_commit_ex("wangfang", "王方", None, true);
            engine.user_dict.record_commit_ex("xiaotong", "晓彤", None, true);
        }

        // 跨词边界保护：希望+方法、学校+通知、老王+方才 绝不能被拆坏
        assert_eq!(engine.correct_voice_transcript("希望方法有效"), "希望方法有效");
        assert_eq!(engine.correct_voice_transcript("学校通知我们了"), "学校通知我们了");
        assert_eq!(engine.correct_voice_transcript("老王方才说了"), "老王方才说了");
        // 而真实独立的「王芳」仍能正常纠正为「王方」
        assert_eq!(engine.correct_voice_transcript("叫王芳过来"), "叫王方过来");
    }

    /// 「恋爱」是双拼没敲完（`lma`）时选的，记成 lian'a；「脸啊」读 lian'a，不能改成「恋爱」
    #[test]
    fn voice_ignores_the_code_of_an_unfinished_syllable() {
        let mut engine = load_engine();
        for _ in 0..3 {
            engine.user_dict.record_commit_ex("lian'a", "恋爱", None, true);
        }
        assert_eq!(engine.correct_voice_transcript("你的脸啊"), "你的脸啊");
    }

    #[test]
    fn test_voice_ignores_single_commit_word() {
        let mut engine = load_engine();
        engine.user_dict.record_commit_ex("wangfang", "王方", None, true);

        assert_eq!(engine.correct_voice_transcript("我跟王芳说了"), "我跟王芳说了");
    }

    #[test]
    fn test_voice_skips_rule_when_homophone_also_used_by_user() {
        let mut engine = load_engine();
        engine.user_dict.record_commit_ex("wangfang", "王方", None, true);
        engine.user_dict.record_commit_ex("wangfang", "王方", None, false);
        engine.user_dict.record_commit_ex("wangfang", "王方", None, false);
        engine.user_dict.record_commit_ex("wangfang", "王芳", None, false);
        engine.user_dict.record_commit_ex("wangfang", "王芳", None, false);

        assert_eq!(engine.correct_voice_transcript("我跟王芳说了"), "我跟王芳说了");
    }

    /// 识别对了的普通词和名字同音（不分声调），照原样留着：和前后文搭配的词、本身常用的词、
    /// 长词里的一截、跨词边界的字串都一样
    #[test]
    fn test_voice_keeps_ordinary_words_that_sound_like_names() {
        let Some(mut engine) = full_engine() else { return };
        teach(&mut engine, &NAMES);
        for text in [
            "过年放礼花很热闹",
            "院子里的梨花开了",
            "让人感到惊异",
            "他得了失语症",
            "他是外交使节",
            "对问题加以说明",
            "甲乙双方签字",
            "寒梅傲雪",
            "沉沉地睡着了",
            "天色沉沉",
            "李维斯牛仔裤",
            "洗洗睡吧",
            "这根弹簧的张力太大了",
            "他浑身都是戾气",
            "他是个完美主义者",
            "公司给每个人发了一套新衣",
            "他打篮球几乎无敌",
            "一加一等于几",
        ] {
            assert_eq!(engine.correct_voice_transcript(text), text);
        }
    }

    /// 只有名字说得通的地方，写成普通词、别的名字或者不成词的同音字，都换回用户的写法
    #[test]
    fn test_voice_corrects_names_where_only_a_name_fits() {
        let Some(mut engine) = full_engine() else { return };
        teach(&mut engine, &NAMES);
        for (written, meant) in [
            ("我跟李花说了", "我跟李华说了"),
            ("他给李花打电话了", "他给李华打电话了"),
            ("诗语说她不来了", "诗雨说她不来了"),
            ("请把文件发给世杰和诗语", "请把文件发给世杰和诗雨"),
            ("找晨辰签字", "找晨晨签字"),
            ("心怡最近身体怎么样？", "欣怡最近身体怎么样？"),
            ("李奇不喜欢吃辣。", "李琪不喜欢吃辣。"),
        ] {
            assert_eq!(engine.correct_voice_transcript(written), meant);
        }
    }

    /// 识别器写对了的个人词不会被另一个跨在上面的个人词改掉一半；整个包在里面的长词照样能换
    #[test]
    fn test_voice_keeps_names_already_written_right() {
        let Some(mut engine) = full_engine() else { return };
        teach(&mut engine, &[("jiaxin", "嘉欣"), ("hejia", "何佳")]);
        assert_eq!(engine.correct_voice_transcript("晚点我和嘉欣去看房子"), "晚点我和嘉欣去看房子");
        teach(&mut engine, &[("zhoujiaxin", "周嘉欣")]);
        assert_eq!(engine.correct_voice_transcript("我刚看见邹嘉欣了"), "我刚看见邹嘉欣了");
        assert_eq!(engine.correct_voice_transcript("你去问州嘉欣"), "你去问周嘉欣");
    }

    /// 没有三元模型时（词库还没下载完）看不出上下文：成词的一律不动，不成词的字串照样能换
    #[test]
    fn test_voice_without_language_model_replaces_only_non_words() {
        let Some(mut engine) = full_engine() else { return };
        engine.set_trigram_lm(None);
        teach(&mut engine, &NAMES);
        teach(&mut engine, &[("wuzengji", "武增吉"), ("wangfang", "王方")]);
        for text in ["过年放礼花很热闹", "寒梅傲雪", "我跟王芳说了", "希望方法有效", "李维斯牛仔裤"] {
            assert_eq!(engine.correct_voice_transcript(text), text);
        }
        assert_eq!(engine.correct_voice_transcript("找伍增及签字"), "找武增吉签字");
        assert_eq!(engine.correct_voice_transcript("我跟李花说了"), "我跟李华说了");
    }

    /// 名字几个月没用键盘打过也还认；只打过几次的要的证据更强，普通词在任何时候都不动
    #[test]
    fn test_voice_still_corrects_names_not_typed_for_months() {
        for days in [0u64, 14, 30, 90, 365] {
            let Some(mut engine) = full_engine() else { return };
            teach(&mut engine, &NAMES);
            for rec in engine.user_dict.records.values_mut() {
                rec.last_updated_secs -= days * 86_400;
            }
            assert_eq!(engine.correct_voice_transcript("我跟李花说了"), "我跟李华说了", "{days} 天");
            assert_eq!(engine.correct_voice_transcript("过年放礼花很热闹"), "过年放礼花很热闹", "{days} 天");
        }
    }

    #[test]
    fn test_voice_prior_fades_with_age_and_recovers_with_use() {
        assert_eq!(prior_fade(3, 0.0), 0.0);
        assert_eq!(prior_fade(300, 0.0), 0.0, "打得再多也不放宽");
        assert!((prior_fade(3, 30.0) + 2f32.log10()).abs() < 1e-5);
        assert_eq!(prior_fade(30, 90.0), 0.0);
        assert!(prior_fade(3, 365.0) < prior_fade(3, 90.0));
    }

    /// 三个字的名字，姓和虚词、动词同音：「我和欣怡」说的是「和」加一个名字，不是「何欣怡」。
    /// 单独的名也教过、三元模型还没下载完，都一样
    #[test]
    fn test_voice_keeps_a_function_word_before_a_given_name() {
        let Some(mut engine) = full_engine() else { return };
        teach(
            &mut engine,
            &[
                ("hexinyi", "何欣怡"),
                ("yaoxiaoming", "姚晓明"),
                ("congxiaoyu", "丛晓宇"),
                ("youyutong", "尤雨桐"),
                ("wenxiaoli", "文晓丽"),
                ("peijiayi", "裴佳怡"),
                ("cuizihan", "崔子涵"),
                ("wuzengji", "武增吉"),
            ],
        );
        for given_names_known in [false, true] {
            if given_names_known {
                teach(&mut engine, &[("xinyi", "欣怡"), ("xiaoming", "晓明"), ("xiaoyu", "晓宇")]);
            }
            for text in [
                "我和欣怡去吃饭",
                "昨天老师和欣怡说好了",
                "我要晓明陪我",
                "我从晓宇那里拿的",
                "只有雨桐知道这件事",
                "你去问晓丽",
                "周末陪佳怡去公园",
                "我催子涵快点",
            ] {
                assert_eq!(engine.correct_voice_transcript(text), text);
            }
            // 前面已经有「跟」，不会再说「和」；吴不是能带名字的词，是写错的姓
            for (heard, meant) in [
                ("我跟和欣怡说好了", "我跟何欣怡说好了"),
                ("我跟从晓宇说过了", "我跟丛晓宇说过了"),
                ("这是何心怡写的", "这是何欣怡写的"),
                ("找吴增吉签字", "找武增吉签字"),
            ] {
                assert_eq!(engine.correct_voice_transcript(heard), meant);
            }
        }
        engine.set_trigram_lm(None);
        for text in ["我和欣怡去吃饭", "昨天老师和欣怡说好了", "我要晓明陪我", "我从晓宇那里拿的", "只有雨桐知道这件事"] {
            assert_eq!(engine.correct_voice_transcript(text), text);
        }
        assert_eq!(engine.correct_voice_transcript("找伍增及签字"), "找武增吉签字");
    }

    /// 「任」当姓读 rén，和「仁」没有不同：两种声调都有的字，不拿声调判断
    #[test]
    fn test_voice_corrects_surnames_with_two_tones() {
        let Some(mut engine) = full_engine() else { return };
        teach(&mut engine, &[("renjie", "任杰"), ("zhangxing", "张兴")]);
        assert_eq!(engine.correct_voice_transcript("仁杰今天加班"), "任杰今天加班");
        assert_eq!(engine.correct_voice_transcript("我给张星打电话了"), "我给张兴打电话了");
        for ch in ["任", "葛", "兴"] {
            assert!(!TONE_TABLE.lines().skip(2).any(|line| line.contains(ch)), "{ch}");
        }
    }

    #[test]
    fn test_tone_mismatches_ignore_unknown_readings() {
        let count = |a: &str, b: &str, syls: [&str; 2]| {
            let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
            tone_mismatches(&a, &b, &syls.map(String::from))
        };
        assert_eq!(count("王芳", "王方", ["wang", "fang"]), 0);
        assert_eq!(count("礼花", "李华", ["li", "hua"]), 1);
        assert_eq!(count("惊异", "静怡", ["jing", "yi"]), 2);
        // 表里「长」只有 zhǎng：读 cháng 时不知道声调，不算不合
        assert_eq!(tone_of('长', "zhang"), Some(3));
        assert_eq!(count("长青", "常青", ["chang", "qing"]), 0);
        assert_eq!(tone_of('略', "lve"), Some(4));
    }

    /// 按编码开头预筛个人词，不能漏掉照敲的 lue、nue
    #[test]
    fn test_voice_corrects_names_typed_with_ue_spelling() {
        let Some(mut engine) = full_engine() else { return };
        teach(&mut engine, &[("lvlue", "吕略"), ("luechen", "略辰")]);
        assert_eq!(engine.correct_voice_transcript("我跟吕掠说了"), "我跟吕略说了");
        assert_eq!(engine.correct_voice_transcript("我跟掠晨说了"), "我跟略辰说了");
    }

    /// 空白、标点、英文和一个字的结果原样返回
    #[test]
    fn test_voice_handles_text_without_candidates() {
        let mut engine = load_engine();
        teach(&mut engine, &NAMES);
        for text in ["", " ", "。", "李", "OK, see you 3 点", "\u{20000}李"] {
            assert_eq!(engine.correct_voice_transcript(text), text);
        }
    }

    #[test]
    fn test_voice_vocabulary_prioritizes_rare_words_and_accepts_first_explicit_teach() {
        let mut engine = load_engine();
        for _ in 0..5 {
            engine.user_dict.record_commit_ex("nihao", "你好", None, false);
            engine.user_dict.record_commit_ex("shiyan", "实验", None, false);
            engine
                .user_dict
                .record_commit_ex("mingtianxiawusandiankaihui", "明天下午三点开会", None, true);
        }
        // 主动改选 1 次的新人名即刻进入第 1 层语音偏置词表
        engine.user_dict.record_commit_ex("wuzengji", "武增吉", None, true);
        for _ in 0..2 {
            engine.user_dict.record_commit_ex("wangfang", "王方", None, true);
            engine.user_dict.record_commit_ex("xiaotong", "晓彤", None, true);
        }
        for _ in 0..5 {
            engine.user_dict.record_commit_ex("wo", "我", None, true);
            engine.user_dict.record_commit_ex("p", "p", None, true);
            engine.user_dict.record_commit_ex("keyidef", "可以的 f", None, true);
        }
        for _ in 0..2 {
            engine.user_dict.record_commit_ex("github", "GitHub", None, true);
        }

        let vocab = engine.voice_vocabulary(10);
        assert!(vocab.len() <= 10);
        assert!(vocab.contains(&"武增吉".to_string()));
        assert!(vocab.contains(&"王方".to_string()));
        assert!(vocab.contains(&"晓彤".to_string()));
        assert!(vocab.contains(&"GitHub".to_string()));
        assert!(!vocab.contains(&"明天下午三点开会".to_string()), "超长整句不应挤占词汇偏置槽位");
        assert!(!vocab.contains(&"我".to_string()));
        assert!(!vocab.contains(&"p".to_string()));
        assert!(!vocab.contains(&"可以的 f".to_string()));

        let pos_wangfang = vocab.iter().position(|w| w == "王方").unwrap();
        let pos_xiaotong = vocab.iter().position(|w| w == "晓彤").unwrap();
        let pos_nihao = vocab.iter().position(|w| w == "你好").unwrap();
        let pos_shiyan = vocab.iter().position(|w| w == "实验").unwrap();
        assert!(pos_wangfang < pos_nihao && pos_wangfang < pos_shiyan);
        assert!(pos_xiaotong < pos_nihao && pos_xiaotong < pos_shiyan);

        assert_eq!(engine.voice_vocabulary(2).len(), 2);
    }
}
