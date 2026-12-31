//! 索引查出来的必须和逐条扫一遍的完全相同。这里留着逐条扫的写法作对照

use super::*;

mod scan {
    use super::*;
    use crate::pinyin::{can_segment_as_clean_full_syllables, is_valid_or_alias_syllable, split_pinyin_into_k_cuts, FuzzyPinyinConfig};

    fn decayed(dict: &UserDict, rec: &UserWordRecord, now: u64) -> f32 {
        rec.dynamic_score * (-dict.decay_lambda * (now.saturating_sub(rec.last_updated_secs) as f32)).exp()
    }

    pub fn jianpin(dict: &UserDict, query: &str, now: u64) -> Vec<UserWordRecord> {
        let query = UserDict::normalize_key(query);
        if query.len() < 2 || !query.bytes().all(|b| b.is_ascii_lowercase()) || can_segment_as_full_syllables(&query) {
            return Vec::new();
        }
        let mut matches: Vec<(f32, bool, UserWordRecord)> = Vec::new();
        for rec in dict.records.values() {
            let Some(jp) = UserDict::derive_jianpin_key(&rec.code_key, &rec.text) else { continue };
            let is_exact = jp == query;
            let is_prefix = !is_exact && query.len() >= 3 && jp.starts_with(&query) && jp.len() <= query.len() + 2;
            if is_exact || is_prefix {
                let score = decayed(dict, rec, now) * if is_exact { 1.0 } else { 0.85 };
                matches.push((score, is_exact, UserWordRecord { dynamic_score: score, ..rec.clone() }));
            }
        }
        matches.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.0.partial_cmp(&a.0).unwrap())
                .then_with(|| b.2.commit_count.cmp(&a.2.commit_count))
                .then_with(|| b.2.last_seq.cmp(&a.2.last_seq))
        });
        matches.into_iter().map(|(_, _, r)| r).collect()
    }

    pub fn prefix(dict: &UserDict, query: &str, now: u64) -> Vec<UserWordRecord> {
        let query = UserDict::normalize_key(query);
        if query.len() < 3
            || !query.bytes().all(|b| b.is_ascii_lowercase())
            || can_segment_as_clean_full_syllables(&query)
        {
            return Vec::new();
        }
        let mut matches: Vec<(f32, UserWordRecord)> = Vec::new();
        for rec in dict.records.values() {
            if rec.typed_word || UserDict::is_polluted_entry(&rec.code_key, &rec.text) {
                continue;
            }
            let code = UserDict::normalize_key(&rec.code_key);
            if code.len() <= query.len()
                || code.len() > query.len() + 5
                || !code.starts_with(&query)
                || !last_syllable_has_begun(&query, &code, &rec.text)
            {
                continue;
            }
            let score = decayed(dict, rec, now) * 0.90;
            if score > 0.0 {
                matches.push((score, UserWordRecord { dynamic_score: score, ..rec.clone() }));
            }
        }
        matches.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap()
                .then_with(|| b.1.commit_count.cmp(&a.1.commit_count))
                .then_with(|| b.1.last_seq.cmp(&a.1.last_seq))
        });
        matches.into_iter().map(|(_, r)| r).collect()
    }

    fn last_syllable_has_begun(query: &str, code: &str, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() || query.len() >= code.len() {
            return false;
        }
        if text.is_ascii() {
            return true;
        }
        if text.chars().all(is_han) {
            return han_tail_has_begun(query, code, text.chars().count());
        }
        if text.chars().any(is_han) && text.chars().any(|c| c.is_ascii_alphanumeric()) {
            let last = text.chars().last().unwrap();
            if last.is_ascii_alphanumeric() {
                let trail = text.chars().rev().take_while(|c| c.is_ascii_alphanumeric()).count();
                return code.len() > trail && code.len() - trail < query.len();
            }
            if is_han(last) {
                let lead: String = text
                    .chars()
                    .take_while(|c| c.is_ascii())
                    .filter(|c| c.is_ascii_alphanumeric())
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                let rest = text.trim_start_matches(|c: char| c.is_ascii());
                if !lead.is_empty() && !rest.is_empty() && rest.chars().all(is_han) {
                    if let (Some(code), Some(query)) = (code.strip_prefix(&lead), query.strip_prefix(&lead)) {
                        return han_tail_has_begun(query, code, rest.chars().count());
                    }
                }
            }
        }
        false
    }

    fn han_tail_has_begun(query: &str, code: &str, char_count: usize) -> bool {
        let fuzzy = FuzzyPinyinConfig::default();
        if char_count == 0 || query.len() >= code.len() {
            return false;
        }
        if char_count == 1 {
            return is_valid_or_alias_syllable(code) || !fuzzy.expand_fuzzy(code).is_empty();
        }
        let Some(cuts) = split_pinyin_into_k_cuts(code, char_count, false)
            .or_else(|| split_pinyin_into_k_cuts(code, char_count, true))
        else {
            return false;
        };
        let last_start = code.len() - cuts.last().unwrap();
        let last = &code[last_start..];
        last_start < query.len()
            && last.len() >= 2
            && (is_valid_or_alias_syllable(last) || !fuzzy.expand_fuzzy(last).is_empty())
    }

    pub fn t9(dict: &UserDict, digits: &str) -> Vec<String> {
        let mut keys: Vec<String> = dict
            .records
            .values()
            .filter(|r| !digits.is_empty() && !r.text.is_ascii() && !r.code_key.is_empty())
            .filter(|r| crate::t9::t9_code_of_pinyin(&r.code_key) == digits)
            .map(|r| format!("{}\t{}", r.code_key, r.text))
            .collect();
        keys.sort();
        keys
    }

    pub fn record<'a>(dict: &'a UserDict, code_key: &str, text: &str) -> Option<&'a UserWordRecord> {
        dict.records.get(&format!("{}\t{text}", UserDict::normalize_key(code_key)))
    }

    pub fn followers<'a>(dict: &'a UserDict, prev: &str) -> Vec<(&'a str, f32)> {
        let prefix = format!("{prev}\t");
        let mut out: Vec<(&str, f32)> = dict
            .user_bigrams
            .iter()
            .filter_map(|(k, &score)| {
                let next = k.strip_prefix(&prefix)?;
                (!prev.is_empty() && !next.is_empty() && score > 0.0).then_some((next, score))
            })
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        out
    }
}

/// 固定种子的随机数，失败时可以重现
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

/// 有意多放两可的切法、零声母和容易混的平翘舌
const SYLLABLES: &[&str] = &[
    "xi", "an", "xian", "fang", "fan", "gan", "ang", "zh", "zhang", "zhan", "zhong", "shi", "si", "sheng", "sh", "wo", "women",
    "lue", "lve", "nue", "e", "a", "o", "er", "ji", "jie", "tian", "ti", "de", "ne", "geng", "gen", "hou", "z", "w", "hao",
    "zhuang", "zuan", "yi", "yin", "ying", "renm", "ig", "v",
];
const HAN: &[&str] = &["先", "安", "方", "案", "张", "中", "是", "我", "们", "略", "饿", "一", "的", "呢", "㐂"];
const MIXED: &[&str] = &["AI", "GitHub", "UI ", "f", "APP", "，", " "];

fn random_entry(rng: &mut Rng) -> (String, String) {
    let longest = if rng.below(8) == 0 { 13 } else { 4 };
    let count = 1 + rng.below(longest);
    let mut code = String::new();
    let mut text = String::new();
    for i in 0..count {
        if i > 0 && rng.below(6) == 0 {
            code.push('\'');
        }
        if rng.below(12) == 0 {
            let word = rng.pick(MIXED);
            code.push_str(&word.trim().to_ascii_lowercase());
            text.push_str(word);
        } else {
            code.push_str(rng.pick(SYLLABLES));
            text.push_str(rng.pick(HAN));
        }
    }
    // 字数和音节数对不上的、大写的、带数字的
    match rng.below(20) {
        0 => text.push_str(rng.pick(HAN)),
        1 => code.make_ascii_uppercase(),
        2 => code.push('2'),
        3 => text = "Apple".to_string(),
        _ => {}
    }
    (code, text)
}

fn learn_at_random(dict: &mut UserDict, rng: &mut Rng, times: usize) {
    let t0 = UserDict::now_secs() - 10_000_000;
    for _ in 0..times {
        let known = dict.records.values().next().map(|r| (r.code_key.clone(), r.text.clone()));
        let (code, text) = known.filter(|_| rng.below(5) == 0).unwrap_or_else(|| random_entry(rng));
        let prev = (rng.below(3) == 0).then(|| rng.pick(HAN));
        match rng.below(15) {
            0 => dict.record_typed_word(&UserDict::normalize_key(&code), prev, true),
            _ => dict.record_commit_at_ex(&code, &text, prev, t0 + rng.below(10_000_000) as u64, rng.below(2) == 0),
        }
    }
}

fn assert_same_as_scanning(dict: &UserDict, query: &str) {
    // 两边各取一次现在的时间：正好跨秒就重来
    let (now, jianpin, prefix, jianpin_scan, prefix_scan) = loop {
        let now = UserDict::now_secs();
        let all = (now, dict.jianpin_matches(query), dict.prefix_matches(query), scan::jianpin(dict, query, now), scan::prefix(dict, query, now));
        if UserDict::now_secs() == now {
            break all;
        }
    };
    let brief = |records: Vec<UserWordRecord>| -> Vec<_> {
        records.into_iter().map(|r| (r.code_key, r.text, r.dynamic_score.to_bits(), r.last_seq, r.explicit_count)).collect()
    };
    assert_eq!(brief(jianpin), brief(jianpin_scan), "简拼 {query}（{now}）");
    assert_eq!(brief(prefix), brief(prefix_scan), "没敲完 {query}（{now}）");
    let digits = crate::t9::t9_code_of_pinyin(query);
    let found = dict.t9_matching_records(&digits, usize::MAX);
    let mut keys: Vec<String> = found.into_iter().map(|r| format!("{}\t{}", r.code_key, r.text)).collect();
    keys.sort();
    assert_eq!(keys, scan::t9(dict, &digits), "九宫格 {digits}");
}

/// 每条记录的编码、它的各种开头和声母，再加随机的字母
fn assert_same_everywhere(dict: &UserDict, rng: &mut Rng, sample: usize) {
    let records: Vec<&UserWordRecord> = dict.records.values().collect();
    for _ in 0..sample.min(records.len() * 2) {
        let rec = records[rng.below(records.len())];
        assert_same_as_scanning(dict, &rec.code_key);
        let code = UserDict::normalize_key(&rec.code_key);
        for back in 1..=7.min(code.len()) {
            assert_same_as_scanning(dict, &code[..code.len() - back]);
        }
        if let Some(initials) = UserDict::derive_jianpin_key(&rec.code_key, &rec.text) {
            for len in 1..=initials.len() {
                assert_same_as_scanning(dict, &initials[..len]);
            }
            assert_same_as_scanning(dict, &format!("{initials}z"));
        }
        // 逐个候选问有没有记录：有的、编码写法不同的、没有的
        let other = records[rng.below(records.len())];
        for (code, text) in [(&*rec.code_key, &*rec.text), (&*format!("{}'", rec.code_key.to_uppercase()), &*rec.text), (&*rec.code_key, &*other.text)] {
            let found = scan::record(dict, code, text);
            assert_eq!(dict.commit_count(code, text), found.map_or(0, |r| r.commit_count), "{code} {text}");
            assert_eq!(dict.explicit_choice_count(code, text), found.map_or(0, |r| r.explicit_count));
            let counts = found.is_some_and(|r| r.typed_word || !UserDict::is_polluted_entry(code, text));
            assert_eq!(dict.user_boost(code, text) > 0.0, counts, "{code} {text}");
        }
        let random: String = (0..1 + rng.below(15)).map(|_| rng.pick(SYLLABLES)).map(|s| &s[..1]).collect();
        assert_same_as_scanning(dict, &random);
        assert_same_as_scanning(dict, &random_entry(rng).0);
    }
    for query in ["", "'", "s", "sh", "zhong2", "NIH", "zh'o", "wzjwzjwzjwzjw"] {
        assert_same_as_scanning(dict, query);
    }
    for prev in HAN.iter().copied().chain(["", "没有"]) {
        assert_eq!(dict.bigram_followers(prev, usize::MAX), scan::followers(dict, prev), "{prev} 之后");
        for next in HAN {
            let score = if prev.is_empty() { 0.0 } else { dict.user_bigrams.get(&format!("{prev}\t{next}")).copied().unwrap_or(0.0) };
            assert_eq!(dict.bigram_boost(prev, next), score);
        }
        assert_eq!(dict.bigram_followers(prev, 2), scan::followers(dict, prev).into_iter().take(2).collect::<Vec<_>>());
    }
}

#[test]
fn index_finds_exactly_what_scanning_finds_while_the_dictionary_changes() {
    for seed in 1..=6u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut dict = UserDict::new();
        assert_same_everywhere(&dict, &mut rng, 1);
        for round in 0..5 {
            learn_at_random(&mut dict, &mut rng, 60);
            assert_same_everywhere(&dict, &mut rng, 25);
            match round {
                // 落盘再读入：读入时清理残片并重建
                0 => dict = UserDict::from_json_bytes(&dict.to_json_bytes().unwrap()).unwrap().0,
                // 克隆出来的没有带索引，要用时自己建
                1 => dict = dict.clone(),
                // 绕过读入函数直接反序列化的也一样
                2 => dict = serde_json::from_slice(&dict.to_json_bytes().unwrap()).unwrap(),
                // 直接改了正文再重建：编码带分隔符、大写的，残片，英文词
                3 => {
                    for _ in 0..40 {
                        let (code, text) = random_entry(&mut rng);
                        let mut rec = dict.records.values().next().unwrap().clone();
                        dict.next_seq += 1;
                        (rec.typed_word, rec.last_seq) = (rng.below(5) == 0, dict.next_seq);
                        (rec.code_key, rec.text) = (code.clone(), text.clone());
                        dict.records.insert(format!("{code}\t{text}"), rec);
                    }
                    dict.rebuild_derived_indexes();
                }
                _ => {}
            }
            assert_same_everywhere(&dict, &mut rng, 25);
        }
    }
}

#[test]
fn index_follows_pruning() {
    let mut rng = Rng(7);
    let mut dict = UserDict::new();
    learn_at_random(&mut dict, &mut rng, 300);
    let template = dict.records.values().next().unwrap().clone();
    while dict.records.len() < UserDict::MAX_RECORDS {
        let code = format!("{}{}{}", rng.pick(SYLLABLES), rng.pick(SYLLABLES), rng.pick(SYLLABLES));
        let text = format!("{}{}{}", rng.pick(HAN), rng.pick(HAN), rng.pick(HAN));
        dict.next_seq += 1;
        let rec = UserWordRecord {
            code_key: code.clone(),
            text: text.clone(),
            dynamic_score: rng.below(1000) as f32 / 100.0,
            last_seq: dict.next_seq,
            typed_word: false,
            ..template.clone()
        };
        dict.records.insert(format!("{code}\t{text}"), rec);
    }
    dict.rebuild_derived_indexes();
    learn_at_random(&mut dict, &mut rng, 200);
    assert!(dict.records.len() < UserDict::MAX_RECORDS, "淘汰过");
    // 两万条逐条扫太慢，和从头建的索引比（克隆出来的不带索引）
    let rebuilt = dict.clone();
    let keys = |records: Vec<UserWordRecord>| -> Vec<_> { records.into_iter().map(|r| (r.code_key, r.text)).collect() };
    let mut found = 0;
    for rec in dict.records.values().take(200) {
        let code = &rec.code_key;
        for query in [&code[..code.len() - 1], &code[..code.len() * 2 / 3]] {
            assert_eq!(keys(dict.prefix_matches(query)), keys(rebuilt.prefix_matches(query)), "{query}");
            found += dict.prefix_matches(query).len();
        }
        if let Some(initials) = UserDict::derive_jianpin_key(code, &rec.text) {
            assert_eq!(keys(dict.jianpin_matches(&initials)), keys(rebuilt.jianpin_matches(&initials)), "{initials}");
        }
        assert!(dict.t9_matching_records(&crate::t9::t9_code_of_pinyin(code), usize::MAX).iter().any(|r| r.text == rec.text) || rec.text.is_ascii());
    }
    assert!(found > 0);
}

/// 环境变量 `IME_USER_DICT_JSON` 给出一份词库文件（只读）时，在它上面核对
#[test]
fn index_agrees_with_scanning_on_a_given_dictionary() {
    let Some(path) = std::env::var_os("IME_USER_DICT_JSON") else {
        return;
    };
    let mut dict = UserDict::from_json_bytes(&std::fs::read(path).unwrap()).unwrap().0;
    let mut rng = Rng(11);
    assert_same_everywhere(&dict, &mut rng, 150);
    learn_at_random(&mut dict, &mut rng, 200);
    assert_same_everywhere(&dict, &mut rng, 50);
}

#[test]
fn snapshots_for_saving_do_not_carry_the_index() {
    let mut dict = UserDict::new();
    dict.record_commit("wenzhaiji", "文摘集", Some("我的"));
    assert_eq!(dict.jianpin_matches("wzj").len(), 1);
    assert_eq!(dict.bigram_followers("我的", 5).len(), 1);
    assert!(dict.record_index.built().is_some() && dict.bigram_index.built().is_some());
    let mut snapshot = dict.clone();
    assert!(snapshot.record_index.built().is_none() && snapshot.bigram_index.built().is_none());
    assert_eq!(snapshot.to_json_bytes().unwrap(), dict.to_json_bytes().unwrap());
}

#[test]
fn a_long_run_of_ambiguous_syllables_does_not_hang() {
    // 40 个 xian 有 2 的 40 次方种切法，逐种去试等不到结果。空词库也要能立刻回答
    let typed = "xian".repeat(40) + "x";
    let mut dict = UserDict::new();
    assert!(dict.jianpin_matches(&typed).is_empty() && dict.prefix_matches(&typed).is_empty());
    dict.record_commit("xianxian", "先贤", None);
    assert!(dict.jianpin_matches(&typed).is_empty() && dict.prefix_matches(&typed).is_empty());
}
