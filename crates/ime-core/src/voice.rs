//! 语音识别个人词库偏置与同音词纠错：
//! 1. `voice_vocabulary`：从个人词库中按「个人罕用词优先 + 衰减记忆分」提取偏置词表，交给系统端侧听写器；
//! 2. `correct_voice_transcript`：针对用户主动改选过的个人罕用词（人名、专有名词等），结合逐字音节对齐、常用词保护与跨词边界检测，
//!    既纠正词库内低频同音词（`王芳 -> 王方`），也纠正未登录多字人名的单字同音拼接（`小彤 -> 晓彤`、`伍增及 -> 武增吉`），且不误伤跨词组合（`希[望方]法`、`学[校通]知`）。

use crate::decoder::split_raw_pinyin_to_char_spans;
use crate::pinyin::{canonical_syllable, is_valid_or_alias_syllable, VALID_PINYIN_SYLLABLES};
use crate::user_dict::{UserDict, UserWordRecord};
use crate::ImeCoreEngine;
use ime_lexicon::CompiledLexicon;
use std::collections::{HashMap, HashSet};

const MIN_COMMITS: u32 = 3;
const MIN_EXPLICIT: u32 = 1;
const MIN_DECAYED: f32 = 2.0;
const RARE_MARGIN: f32 = 2.5;
const COMMON_FLOOR: f32 = 11.0;
const CONFLICT_COMMITS: u32 = 2;
const VOCAB_PRESELECT_LIMIT: usize = 400;
/// 单侧邻字与候选首/尾字构成高频双字词（如 `希望=8.55`、`学校=8.51`）时的强边界保护阈值
const STRONG_BOUNDARY_WORD_FLOOR: f32 = 10.2;
/// 两侧邻字同时与候选首、尾字构成双字词（如 `老王=10.95` + `方才=10.8`）时的联合边界保护阈值
const DUAL_BOUNDARY_WORD_FLOOR: f32 = 11.5;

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

/// 判断 `(syl_key, text)` 是否为相对系统词库的「个人罕用词」，同时返回词库中该词的静态代价（若存在）。
fn classify_rare_word(lexicon: &CompiledLexicon, syl_key: &str, text: &str) -> (bool, Option<f32>) {
    let ids = lexicon.syllable_trie().exact_lookup(syl_key);
    let mut min_cost = f32::INFINITY;
    let mut word_cost: Option<f32> = None;

    for id in ids.iter() {
        let entry = lexicon.entry(id);
        let cost = entry.cost();
        if cost < min_cost {
            min_cost = cost;
        }
        if entry.text() == text {
            word_cost = Some(word_cost.map_or(cost, |prev| prev.min(cost)));
        }
    }

    match word_cost {
        None => (true, None),
        Some(wc) => (min_cost.is_finite() && wc >= min_cost + RARE_MARGIN, Some(wc)),
    }
}

/// 查询单个音节下所有单字及其最低静态代价
fn single_char_costs_for_syllable(lexicon: &CompiledLexicon, syl: &str) -> HashMap<char, f32> {
    let mut out = HashMap::new();
    for id in lexicon.syllable_trie().exact_lookup(syl).iter() {
        let entry = lexicon.entry(id);
        let txt = entry.text();
        let mut chars = txt.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            let c = entry.cost();
            out.entry(ch)
                .and_modify(|prev| {
                    if c < *prev {
                        *prev = c;
                    }
                })
                .or_insert(c);
        }
    }
    out
}

/// 反查单个汉字在词库中的所有合法读音音节（仅在命中罕用词音节窗口时按需调用并缓存）
fn syllables_of_han_char<'a>(
    lexicon: &CompiledLexicon,
    ch: char,
    cache: &'a mut HashMap<char, Vec<&'static str>>,
) -> &'a [&'static str] {
    cache.entry(ch).or_insert_with(|| {
        let mut buf = [0u8; 4];
        let target = ch.encode_utf8(&mut buf);
        let trie = lexicon.syllable_trie();
        let mut syls = Vec::new();
        for &syl in VALID_PINYIN_SYLLABLES {
            for id in trie.exact_lookup(syl).iter() {
                if lexicon.entry(id).text() == target {
                    syls.push(syl);
                    break;
                }
            }
        }
        syls
    })
}

/// 查询两个相邻汉字 `(left_ch, right_ch)` 在已知其中一侧音节时构成的预组双字词最低代价
fn pair_word_min_cost_with_right_syl(
    lexicon: &CompiledLexicon,
    left_ch: char,
    right_ch: char,
    right_syl: &str,
    char_syl_cache: &mut HashMap<char, Vec<&'static str>>,
) -> f32 {
    let left_syls = syllables_of_han_char(lexicon, left_ch, char_syl_cache).to_vec();
    if left_syls.is_empty() {
        return f32::INFINITY;
    }
    let want = format!("{left_ch}{right_ch}");
    let trie = lexicon.syllable_trie();
    let mut best = f32::INFINITY;
    for ls in left_syls {
        let key = format!("{ls}'{right_syl}");
        for id in trie.exact_lookup(&key).iter() {
            let entry = lexicon.entry(id);
            if entry.text() == want {
                best = best.min(entry.cost());
            }
        }
    }
    best
}

fn pair_word_min_cost_with_left_syl(
    lexicon: &CompiledLexicon,
    left_ch: char,
    left_syl: &str,
    right_ch: char,
    char_syl_cache: &mut HashMap<char, Vec<&'static str>>,
) -> f32 {
    let right_syls = syllables_of_han_char(lexicon, right_ch, char_syl_cache).to_vec();
    if right_syls.is_empty() {
        return f32::INFINITY;
    }
    let want = format!("{left_ch}{right_ch}");
    let trie = lexicon.syllable_trie();
    let mut best = f32::INFINITY;
    for rs in right_syls {
        let key = format!("{left_syl}'{rs}");
        for id in trie.exact_lookup(&key).iter() {
            let entry = lexicon.entry(id);
            if entry.text() == want {
                best = best.min(entry.cost());
            }
        }
    }
    best
}

fn exact_word_cost(lexicon: &CompiledLexicon, syl_key: &str, text: &str) -> Option<f32> {
    let mut best: Option<f32> = None;
    for id in lexicon.syllable_trie().exact_lookup(syl_key).iter() {
        let entry = lexicon.entry(id);
        if entry.text() == text {
            let c = entry.cost();
            best = Some(best.map_or(c, |p| p.min(c)));
        }
    }
    best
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

    /// 对端侧语音识别输出的中文文本做保守同音词纠错：
    /// 结合逐字音节对齐、常用词保护（`cost < COMMON_FLOOR`）与邻字跨词边界检测，
    /// 安全纠正词库低频同音词（如 `王芳 -> 王方`）及未登录多字人名的单字同音序列（如 `小彤 -> 晓彤`、`伍增及 -> 武增吉`）。
    pub fn correct_voice_transcript(&self, text: &str) -> String {
        if text.is_empty() || self.user_dict.records.is_empty() {
            return text.to_string();
        }

        struct Winner {
            text: String,
            syls: Vec<String>,
            syl_key: String,
            norm_key: String,
            char_len: usize,
            decayed: f32,
            word_cost: Option<f32>,
        }
        let mut winners_map: HashMap<String, Winner> = HashMap::new();

        for rec in self.user_dict.records.values() {
            if rec.commit_count < MIN_COMMITS
                || rec.explicit_count < MIN_EXPLICIT
                || UserDict::is_polluted_entry(&rec.code_key, &rec.text)
            {
                continue;
            }
            let trimmed = rec.text.trim();
            let char_len = trimmed.chars().count();
            if !(2..=6).contains(&char_len) || !is_all_han(trimmed) {
                continue;
            }
            let decayed = self.user_dict.user_boost(&rec.code_key, &rec.text);
            if decayed < MIN_DECAYED {
                continue;
            }
            let Some(syls) = syllables_for_record(&rec.code_key, trimmed) else {
                continue;
            };
            let syl_key = syls.join("'");
            let (is_rare, word_cost) = classify_rare_word(&self.lexicon, &syl_key, trimmed);
            if !is_rare {
                continue;
            }
            let replace = match winners_map.get(&syl_key) {
                None => true,
                Some(prev) => decayed > prev.decayed,
            };
            if replace {
                let norm_key = UserDict::normalize_key(&syl_key);
                winners_map.insert(
                    syl_key.clone(),
                    Winner {
                        text: trimmed.to_string(),
                        syls,
                        syl_key,
                        norm_key,
                        char_len,
                        decayed,
                        word_cost,
                    },
                );
            }
        }

        if winners_map.is_empty() {
            return text.to_string();
        }

        // 长词优先、同长度高记忆权重优先
        let mut winners: Vec<Winner> = winners_map.into_values().collect();
        winners.sort_by(|a, b| {
            b.char_len
                .cmp(&a.char_len)
                .then_with(|| b.decayed.partial_cmp(&a.decayed).unwrap_or(std::cmp::Ordering::Equal))
                .then_with(|| a.text.cmp(&b.text))
        });

        // 预先构建个人罕用词涉及到的少量音节 -> 单字代价映射
        let mut syl_char_map: HashMap<String, HashMap<char, f32>> = HashMap::new();
        for w in &winners {
            for s in &w.syls {
                if !syl_char_map.contains_key(s) {
                    syl_char_map.insert(s.clone(), single_char_costs_for_syllable(&self.lexicon, s));
                }
            }
        }

        let chars: Vec<char> = text.chars().collect();
        let n = chars.len();
        let mut char_syl_cache: HashMap<char, Vec<&'static str>> = HashMap::new();
        let mut out = String::with_capacity(text.len());
        let mut i = 0usize;

        while i < n {
            if !is_han(chars[i]) {
                out.push(chars[i]);
                i += 1;
                continue;
            }

            let mut matched_replacement: Option<(&str, usize)> = None;
            'winner_loop: for w in &winners {
                let k = w.char_len;
                if i + k > n {
                    continue;
                }
                let slice_chars = &chars[i..i + k];
                let mut char_costs = [0.0f32; 6];
                for ( offset, &ch ) in slice_chars.iter().enumerate() {
                    let Some(&c_cost) = syl_char_map.get(&w.syls[offset]).and_then(|m| m.get(&ch)) else {
                        continue 'winner_loop;
                    };
                    char_costs[offset] = c_cost;
                }

                let candidate_str: String = slice_chars.iter().collect();
                if candidate_str == w.text {
                    // 已经是目标词本身：直接原样保留并跳过该词长度，避免内部子串被短词误改
                    matched_replacement = Some((w.text.as_str(), k));
                    break;
                }

                // 1) 用户自身也曾用同一编码多次上屏过该同音词：尊重双词并存，不替换
                let user_h_commits = self
                    .user_dict
                    .records
                    .get(&format!("{}\t{candidate_str}", w.norm_key))
                    .map_or(0, |r| r.commit_count);
                if user_h_commits >= CONFLICT_COMMITS {
                    continue;
                }

                // 2) 检查该片段在词库中的整词代价（常用词绝不替换）
                if let Some(h_cost) = exact_word_cost(&self.lexicon, &w.syl_key, &candidate_str) {
                    if h_cost < COMMON_FLOOR {
                        continue;
                    }
                    if let Some(w_cost) = w.word_cost {
                        if h_cost >= w_cost {
                            continue;
                        }
                    }
                } else {
                    // 未登录单字拼接序列（如 `小+彤`、`伍+增+及`）：
                    // - 若目标词自身在词库中，仅在其本身也是极低频词（>= 14.5）或未登录词时允许纠正单字序列；
                    if w.word_cost.is_some_and(|wc| wc < 14.5) {
                        continue;
                    }
                    if k == 2 {
                        let c0 = slice_chars[0].to_string();
                        let c1 = slice_chars[1].to_string();
                        if self.lexicon.bigram_bonus(&c0, &c1) >= 1.0 {
                            continue;
                        }
                        let sum_cost = char_costs[0] + char_costs[1];
                        let max_cost = char_costs[0].max(char_costs[1]);
                        if sum_cost < 18.0 && max_cost < 10.5 {
                            continue;
                        }
                    } else {
                        // k >= 3 时排除由两个高频词自然拼成的合法短语（如 2+1 / 1+2 / 2+2 常见词组合）
                        if self.is_composed_of_common_subwords(slice_chars, &w.syls) {
                            continue;
                        }
                    }
                }

                // 3) 跨词边界保护：防止跨越前后常见双字词词界误替换（如 `希[望方]法`、`学[校通]知`、`老[王方]才`）
                let left_cost = if i > 0 && is_han(chars[i - 1]) {
                    pair_word_min_cost_with_right_syl(
                        &self.lexicon,
                        chars[i - 1],
                        slice_chars[0],
                        &w.syls[0],
                        &mut char_syl_cache,
                    )
                } else {
                    f32::INFINITY
                };
                let right_cost = if i + k < n && is_han(chars[i + k]) {
                    pair_word_min_cost_with_left_syl(
                        &self.lexicon,
                        slice_chars[k - 1],
                        &w.syls[k - 1],
                        chars[i + k],
                        &mut char_syl_cache,
                    )
                } else {
                    f32::INFINITY
                };
                if left_cost < STRONG_BOUNDARY_WORD_FLOOR
                    || right_cost < STRONG_BOUNDARY_WORD_FLOOR
                    || (left_cost < DUAL_BOUNDARY_WORD_FLOOR && right_cost < DUAL_BOUNDARY_WORD_FLOOR)
                {
                    continue;
                }

                matched_replacement = Some((w.text.as_str(), k));
                break;
            }

            if let Some((rep, step)) = matched_replacement {
                out.push_str(rep);
                i += step;
            } else {
                out.push(chars[i]);
                i += 1;
            }
        }

        out
    }

    /// 检查 `k >= 3` 的同音字序列是否本身就是由词库中的高频子词自然构成的短语
    fn is_composed_of_common_subwords(&self, chars: &[char], syls: &[String]) -> bool {
        let k = chars.len();
        if k == 3 {
            let w01: String = chars[0..2].iter().collect();
            let k01 = format!("{}'{}", syls[0], syls[1]);
            if exact_word_cost(&self.lexicon, &k01, &w01).is_some_and(|c| c < 10.2) {
                return true;
            }
            let w12: String = chars[1..3].iter().collect();
            let k12 = format!("{}'{}", syls[1], syls[2]);
            if exact_word_cost(&self.lexicon, &k12, &w12).is_some_and(|c| c < 10.2) {
                return true;
            }
        } else if k == 4 {
            let w01: String = chars[0..2].iter().collect();
            let k01 = format!("{}'{}", syls[0], syls[1]);
            let w23: String = chars[2..4].iter().collect();
            let k23 = format!("{}'{}", syls[2], syls[3]);
            if exact_word_cost(&self.lexicon, &k01, &w01).is_some_and(|c| c < 11.0)
                && exact_word_cost(&self.lexicon, &k23, &w23).is_some_and(|c| c < 11.0)
            {
                return true;
            }
        }
        false
    }
}

fn syllable_for_vocab(lexicon: &CompiledLexicon, code_key: &str, trimmed: &str) -> bool {
    syllables_for_record(code_key, trimmed)
        .is_some_and(|syls| classify_rare_word(lexicon, &syls.join("'"), trimmed).0)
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
        let lexicon = CompiledLexicon::load_or_build_default(root).expect("load lexicon");
        ImeCoreEngine::new(lexicon)
    }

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
        // 而真实独立的「小王芳」仍能正常纠正为「小王方」
        assert_eq!(engine.correct_voice_transcript("叫小王芳过来"), "叫小王方过来");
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
