//! 语音识别个人词库偏置与同音词纠错：
//! 1. `voice_vocabulary`：从个人词库中按「个人罕用词优先 + 衰减记忆分」提取偏置词表，交给系统端侧听写器；
//! 2. `correct_voice_transcript`：针对用户主动改选过的个人罕用词（人名、专有名词等），在不误伤常用词的前提下替换其低频同音词。

use crate::decoder::split_raw_pinyin_to_char_spans;
use crate::user_dict::{UserDict, UserWordRecord};
use crate::ImeCoreEngine;
use ime_lexicon::CompiledLexicon;
use std::collections::{HashMap, HashSet};

const MIN_COMMITS: u32 = 3;
const MIN_EXPLICIT: u32 = 1;
const MIN_DECAYED: f32 = 2.0;
const RARE_MARGIN: f32 = 2.5;
const COMMON_FLOOR: f32 = 11.0;
const MAX_FROM_PER_WORD: usize = 3;
const CONFLICT_COMMITS: u32 = 2;
const VOCAB_PRESELECT_LIMIT: usize = 400;

#[inline]
fn is_han(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c)
}

#[inline]
fn is_all_han(s: &str) -> bool {
    !s.is_empty() && s.chars().all(is_han)
}

/// 将个人词条的 `(code_key, text)` 拆成带 `'` 分隔符的全拼音节键（如 `"wang'fang"`）；
/// 简拼或无法按字数对齐的记录返回 `None`。
fn syllable_key_for_record(code_key: &str, text: &str) -> Option<String> {
    let norm = UserDict::normalize_key(code_key);
    if norm.is_empty() || !is_all_han(text) {
        return None;
    }
    let spans = split_raw_pinyin_to_char_spans(&norm, 0, norm.len(), text)?;
    if spans
        .iter()
        .any(|sp| !crate::pinyin::is_valid_or_alias_syllable(&sp.code_key))
    {
        return None;
    }
    Some(
        spans
            .iter()
            .map(|sp| sp.code_key.as_str())
            .collect::<Vec<_>>()
            .join("'"),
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

impl ImeCoreEngine {
    /// 提取用于端侧语音识别偏置（`AnalysisContext.contextualStrings`）的个人词表。
    ///
    /// 个人罕用词（未收录于词库或代价显著高于同音首选）排在最前，其余按衰减记忆分与提交次数降序去重。
    pub fn voice_vocabulary(&self, max_words: usize) -> Vec<String> {
        if max_words == 0 || self.user_dict.records.is_empty() {
            return Vec::new();
        }

        let mut preselected: Vec<(&UserWordRecord, &str, f32, bool)> = self
            .user_dict
            .records
            .values()
            .filter_map(|rec| {
                if rec.commit_count < 2 || UserDict::is_polluted_entry(&rec.code_key, &rec.text) {
                    return None;
                }
                let trimmed = rec.text.trim();
                let char_cnt = trimmed.chars().count();
                let has_han = trimmed.chars().any(is_han);
                let valid = if has_han {
                    (2..=12).contains(&char_cnt)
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
                    syllable_key_for_record(&rec.code_key, trimmed)
                        .is_some_and(|key| classify_rare_word(&self.lexicon, &key, trimmed).0)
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
    /// 仅把「非高频词（cost >= COMMON_FLOOR）」替换为同音节下用户主动改选并高频使用过的个人罕用词。
    pub fn correct_voice_transcript(&self, text: &str) -> String {
        if text.is_empty() || self.user_dict.records.is_empty() {
            return text.to_string();
        }

        // 每个全拼音节键仅保留衰减记忆分最高的一条个人罕用词记录
        struct Winner {
            text: String,
            char_len: usize,
            decayed: f32,
            word_cost: Option<f32>,
        }
        let mut winners: HashMap<String, Winner> = HashMap::new();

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
            let Some(syl_key) = syllable_key_for_record(&rec.code_key, trimmed) else {
                continue;
            };
            let (is_rare, word_cost) = classify_rare_word(&self.lexicon, &syl_key, trimmed);
            if !is_rare {
                continue;
            }
            let replace = match winners.get(&syl_key) {
                None => true,
                Some(prev) => decayed > prev.decayed,
            };
            if replace {
                winners.insert(
                    syl_key,
                    Winner {
                        text: trimmed.to_string(),
                        char_len,
                        decayed,
                        word_cost,
                    },
                );
            }
        }

        if winners.is_empty() {
            return text.to_string();
        }

        struct Rule {
            from: String,
            from_chars: usize,
            to: String,
            priority: f32,
        }

        let mut raw_rules: Vec<Rule> = Vec::new();
        for (syl_key, winner) in winners {
            let norm_key = UserDict::normalize_key(&syl_key);
            let ids = self.lexicon.syllable_trie().exact_lookup(&syl_key);
            let mut homophones: Vec<(f32, &str)> = Vec::new();

            for id in ids.iter() {
                let entry = self.lexicon.entry(id);
                let h_text = entry.text();
                if h_text == winner.text
                    || !is_all_han(h_text)
                    || h_text.chars().count() != winner.char_len
                {
                    continue;
                }
                let h_cost = entry.cost();
                if h_cost < COMMON_FLOOR {
                    continue;
                }
                if let Some(w_cost) = winner.word_cost {
                    if h_cost >= w_cost {
                        continue;
                    }
                }
                let user_h_commits = self
                    .user_dict
                    .records
                    .get(&format!("{norm_key}\t{h_text}"))
                    .map_or(0, |r| r.commit_count);
                if user_h_commits >= CONFLICT_COMMITS {
                    continue;
                }
                homophones.push((h_cost, h_text));
            }

            homophones.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            let mut seen_h = HashSet::new();
            let mut added = 0usize;
            for (_, h_text) in homophones {
                if !seen_h.insert(h_text) {
                    continue;
                }
                raw_rules.push(Rule {
                    from: h_text.to_string(),
                    from_chars: winner.char_len,
                    to: winner.text.clone(),
                    priority: winner.decayed,
                });
                added += 1;
                if added >= MAX_FROM_PER_WORD {
                    break;
                }
            }
        }

        if raw_rules.is_empty() {
            return text.to_string();
        }

        raw_rules.sort_by(|a, b| {
            b.from_chars
                .cmp(&a.from_chars)
                .then_with(|| b.priority.partial_cmp(&a.priority).unwrap_or(std::cmp::Ordering::Equal))
                .then_with(|| a.from.cmp(&b.from))
        });

        let mut seen_from = HashSet::with_capacity(raw_rules.len());
        let rules: Vec<Rule> = raw_rules
            .into_iter()
            .filter(|r| seen_from.insert(r.from.clone()))
            .collect();

        let mut out = String::with_capacity(text.len());
        let mut idx = 0usize;
        while idx < text.len() {
            let rest = &text[idx..];
            if let Some(rule) = rules.iter().find(|r| rest.starts_with(&r.from)) {
                out.push_str(&rule.to);
                idx += rule.from.len();
            } else {
                let ch = rest.chars().next().unwrap();
                out.push(ch);
                idx += ch.len_utf8();
            }
        }
        out
    }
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
    fn test_voice_corrects_oov_personal_name_xiaotong() {
        let mut engine = load_engine();
        engine.user_dict.record_commit_ex("xiaotong", "晓彤", None, true);
        engine.user_dict.record_commit_ex("xiaotong", "晓彤", None, false);
        engine.user_dict.record_commit_ex("xiaotong", "晓彤", None, false);

        assert_eq!(engine.correct_voice_transcript("小童明天来"), "晓彤明天来");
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
    fn test_voice_vocabulary_prioritizes_rare_words_and_filters_noise() {
        let mut engine = load_engine();
        // 普通常用词（即使次数更多，也应排在个人罕用词之后）
        for _ in 0..5 {
            engine.user_dict.record_commit_ex("nihao", "你好", None, false);
            engine.user_dict.record_commit_ex("shiyan", "实验", None, false);
        }
        // 个人罕用词
        for _ in 0..2 {
            engine.user_dict.record_commit_ex("wangfang", "王方", None, true);
            engine.user_dict.record_commit_ex("xiaotong", "晓彤", None, true);
        }
        // 单字与污染词（不应出现）
        for _ in 0..5 {
            engine.user_dict.record_commit_ex("wo", "我", None, true);
            engine.user_dict.record_commit_ex("p", "p", None, true);
            engine.user_dict.record_commit_ex("keyidef", "可以的 f", None, true);
        }
        // 合法含大写英文词
        for _ in 0..2 {
            engine.user_dict.record_commit_ex("github", "GitHub", None, true);
        }

        let vocab = engine.voice_vocabulary(10);
        assert!(vocab.len() <= 10);
        assert!(vocab.contains(&"王方".to_string()));
        assert!(vocab.contains(&"晓彤".to_string()));
        assert!(vocab.contains(&"GitHub".to_string()));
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
