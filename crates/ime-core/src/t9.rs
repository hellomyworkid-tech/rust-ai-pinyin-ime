//! `t9`: 九宫格（T9 2–9 数字键）拼音切分、音节筛选与空闲上下文联想
//!
//! 直接复用现有 `AIMELX03` 词库（零格式变更、零重下载），将标准 412 个现代汉语拼音音节
//! 映射到 ITU E.161 九宫格数字键位（2=abc, 3=def, 4=ghi, 5=jkl, 6=mno, 7=pqrs, 8=tuv, 9=wxyz），
//! 生成与全拼一致的 `SyllableSpan` 送入统一晶格图与 Beam Search / Bigram / 个人词库 / AI 选词管线。

use crate::pinyin::{
    canonical_syllable, is_valid_or_alias_syllable, FuzzyPinyinConfig, SpanOrigin, SyllableSpan,
    VALID_PINYIN_SYLLABLES,
};
use crate::user_dict::UserDict;
use ime_lexicon::CompiledLexicon;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// 九宫格左侧音节筛选栏中的一个候选音节
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct T9SyllableOption {
    /// 合法拼音音节（或单键首字母），如 `"ni"` / `"mi"` / `"hao"`
    pub syllable: String,
    /// 在当前 T9 输入串中的起始字节偏移
    pub start: usize,
    /// 在当前 T9 输入串中的结束字节偏移
    pub end: usize,
    /// 用户是否已在筛选栏中点选锁定了该音节
    pub is_locked: bool,
}

/// 九宫格数字键位对应的 ASCII 字母列表（`v` 代表 `ü`）
#[inline]
pub fn t9_letters_for_digit(d: u8) -> &'static [u8] {
    match d {
        b'2' => b"abc",
        b'3' => b"def",
        b'4' => b"ghi",
        b'5' => b"jkl",
        b'6' => b"mno",
        b'7' => b"pqrs",
        b'8' => b"tuv",
        b'9' => b"wxyz",
        _ => b"",
    }
}

/// 单个小写 ASCII 字母对应的九宫格数字字节 (`b'2'..=b'9'`)
#[inline]
pub fn t9_digit_for_char(b: u8) -> Option<u8> {
    match b.to_ascii_lowercase() {
        b'a' | b'b' | b'c' => Some(b'2'),
        b'd' | b'e' | b'f' => Some(b'3'),
        b'g' | b'h' | b'i' => Some(b'4'),
        b'j' | b'k' | b'l' => Some(b'5'),
        b'm' | b'n' | b'o' => Some(b'6'),
        b'p' | b'q' | b'r' | b's' => Some(b'7'),
        b't' | b'u' | b'v' => Some(b'8'),
        b'w' | b'x' | b'y' | b'z' => Some(b'9'),
        _ => None,
    }
}

#[inline]
pub fn is_t9_digit(b: u8) -> bool {
    matches!(b, b'2'..=b'9')
}

/// 九宫格 3×3 物理布局的正交邻键（上下左右，用于错键容忍与边缘落点纠偏）：
/// ```text
/// [1/@#] [2/ABC] [3/DEF]
/// [4/GHI][5/JKL] [6/MNO]
/// [7/PQRS][8/TUV][9/WXYZ]
/// ```
#[inline]
pub fn t9_orthogonal_neighbors(d: u8) -> &'static [u8] {
    match d {
        b'2' => b"35",
        b'3' => b"26",
        b'4' => b"57",
        b'5' => b"2468",
        b'6' => b"359",
        b'7' => b"48",
        b'8' => b"579",
        b'9' => b"68",
        _ => b"",
    }
}

/// 判断输入串是否为九宫格数字输入（至少包含 1 个 `'2'..='9'`，且其余字符仅为 `'2'..='9'` 或隔音符 `'\''`）
#[inline]
pub fn is_t9_input(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.iter().any(|&b| is_t9_digit(b))
        && bytes.iter().all(|&b| is_t9_digit(b) || b == b'\'')
}

/// 将标准拼音串（忽略 `'` 与非字母）转为对应的九宫格数字串（如 `"ni'hao"` -> `"64426"`）
pub fn t9_code_of_pinyin(pinyin: &str) -> String {
    let mut out = String::with_capacity(pinyin.len());
    for b in pinyin.bytes() {
        if let Some(d) = t9_digit_for_char(b) {
            out.push(d as char);
        }
    }
    out
}

/// 判断某个拼音音节（或其零代价别名 `lue`/`nue`）是否与九宫格数字切片完全匹配
#[inline]
pub fn syllable_matches_t9(syl: &str, digits: &str) -> bool {
    if syl.len() != digits.len() {
        return false;
    }
    if syl.bytes().zip(digits.bytes()).all(|(c, d)| t9_digit_for_char(c) == Some(d)) {
        return true;
    }
    // `lve`/`nve` 在九宫格上与 `lue`/`nue` 同为 `583`/`683`（u 与 v 同在 8 键），上面的逐字节映射已天然覆盖
    false
}

struct T9Tables {
    /// 精确数字串 -> 全部匹配的合法拼音音节（按字典序稳定去重）
    exact: HashMap<String, Vec<&'static str>>,
    /// 严格前缀数字串（长度 1..=5）-> 以该前缀开头的合法完整拼音音节
    prefix: HashMap<String, Vec<&'static str>>,
}

fn tables() -> &'static T9Tables {
    static TABLES: OnceLock<T9Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut exact: HashMap<String, Vec<&'static str>> = HashMap::with_capacity(320);
        let mut prefix: HashMap<String, Vec<&'static str>> = HashMap::with_capacity(512);
        for &syl in VALID_PINYIN_SYLLABLES {
            let code = t9_code_of_pinyin(syl);
            exact.entry(code.clone()).or_default().push(syl);
            for len in 1..code.len() {
                let list = prefix.entry(code[..len].to_string()).or_default();
                if !list.contains(&syl) {
                    list.push(syl);
                }
            }
        }
        // `lue`/`nue` 归一化到 `lve`/`nve`，两者 T9 码相同（583 / 683），确保不重复
        for list in exact.values_mut() {
            list.sort_unstable();
            list.dedup();
        }
        for list in prefix.values_mut() {
            list.sort_unstable();
            list.dedup();
        }
        T9Tables { exact, prefix }
    })
}

/// 返回精确匹配九宫格数字串 `digits` 的全部合法拼音音节（如 `"64"` -> `["mi", "ni"]`）
#[inline]
pub fn exact_syllables_for_digits(digits: &str) -> &'static [&'static str] {
    tables()
        .exact
        .get(digits)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// 返回以九宫格数字串 `digits` 为严格前缀的合法拼音音节（如 `"9466"` -> `["zhong"]`）
#[inline]
pub fn prefix_syllables_for_digits(digits: &str) -> &'static [&'static str] {
    tables()
        .prefix
        .get(digits)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// 判断一个音节锁字符串是否为声母前缀锁（如 `"w"` / `"s"` / `"n"` / `"zh"` / `"ch"` / `"sh"`），
/// 而非可独立成字的完整合法拼音音节（如 `"ni"` / `"hao"` / `"a"` / `"e"` / `"o"`）。
#[inline]
pub fn is_t9_initial_prefix_lock(syl: &str) -> bool {
    !syl.is_empty() && !is_valid_or_alias_syllable(syl)
}

/// 判断九宫格数字串 `s` 是否能完全切分为 1 个或多个合法完整拼音音节（尊重显式隔音符 `'`）。
///
/// 采用 O(N) 自底向上动态规划，避免长句后缀重复递归搜索。
pub fn can_segment_t9_as_clean_syllables(s: &str) -> bool {
    let bytes = s.as_bytes();
    let n = bytes.len();
    if n == 0 {
        return false;
    }
    let mut dp = vec![false; n + 1];
    // 尾部连续隔音符视作已到达末尾
    let mut i = n;
    dp[n] = true;
    while i > 0 && bytes[i - 1] == b'\'' {
        i -= 1;
        dp[i] = true;
    }
    let mut has_digit = false;
    for pos in (0..n).rev() {
        let b = bytes[pos];
        if b == b'\'' {
            dp[pos] = dp[pos + 1];
            continue;
        }
        if !is_t9_digit(b) {
            dp[pos] = false;
            continue;
        }
        has_digit = true;
        let max_len = (n - pos).min(6);
        let mut ok = false;
        for len in 1..=max_len {
            let end = pos + len;
            if bytes[end - 1] == b'\'' {
                break;
            }
            if !dp[end] {
                continue;
            }
            if !exact_syllables_for_digits(&s[pos..end]).is_empty() {
                ok = true;
                break;
            }
        }
        dp[pos] = ok;
    }
    has_digit && dp[0]
}

/// 若去掉末尾 1～5 个数字后，前面能切分为合法完整音节，且末尾片段本身是某个合法音节的前缀，
/// 说明用户大概率还没敲完最后一个音节，此时不应急着把半截输入当作错键强纠。
fn last_syllable_may_be_unfinished(s: &str) -> bool {
    let n = s.len();
    (1..=n.min(5)).any(|k| {
        let (head, tail) = s.split_at(n - k);
        !tail.contains('\'')
            && !prefix_syllables_for_digits(tail).is_empty()
            && (head.is_empty() || can_segment_t9_as_clean_syllables(head))
    })
}

/// 提取九宫格输入串的全部合法/模糊音节跨度（遵循用户已在音节筛选栏中锁定的音节与 `'` 隔音符）。
///
/// - 完整音节锁（如 `"ni"` / `"hao"` / `"a"`）：精确固定 `[ls, le)` 为该音节，过滤同区间其他重码；
/// - 声母前缀锁（如 `"w"` / `"s"` / `"n"` / `"zh"`）：约束从 `ls` 出发的音节必须以该声母开头并允许向后延伸成完整音节（如 `9` 锁 `w` 后按 `6` 产出 `wo`）。
///
/// 不应用任何 QWERTY 物理邻键或顺序手误纠错（九宫格键位布局完全不同）。
pub fn extract_t9_syllable_spans(
    input: &str,
    fuzzy: &FuzzyPinyinConfig,
    locked_syllables: &HashMap<usize, (usize, String)>,
) -> Vec<SyllableSpan> {
    let empty_hints = HashMap::new();
    extract_t9_syllable_spans_with_hints(input, fuzzy, locked_syllables, &empty_hints)
}

/// 提取九宫格输入串的全部合法/模糊/邻键容错音节跨度（支持手指边缘落点提示 `touch_hints: pos -> (alt_digit, penalty)`）。
///
/// - `touch_hints` 非空且开启 `fuzzy.typo_correction` 时：允许将落在键帽边缘的单个按键替换为邻键 `alt_digit` 并附加落点罚分；
/// - 即使没有触摸坐标，只要 `fuzzy.typo_correction` 开启且整串无法切分为合法拼音音节（如误把 `nihao(64426)` 敲成 `64429`），
///   也会对无法匹配合法音节的局部窗口尝试 1 处九宫格物理正交邻键替换，以 `SpanOrigin::AdjacentInvalid` 捞回正确词。
pub fn extract_t9_syllable_spans_with_hints(
    input: &str,
    fuzzy: &FuzzyPinyinConfig,
    locked_syllables: &HashMap<usize, (usize, String)>,
    touch_hints: &HashMap<usize, (u8, f32)>,
) -> Vec<SyllableSpan> {
    let n = input.len();
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let any_fuzzy = fuzzy.z_zh
        || fuzzy.c_ch
        || fuzzy.s_sh
        || fuzzy.n_l
        || fuzzy.f_h
        || fuzzy.in_ing
        || fuzzy.en_eng
        || fuzzy.an_ang;
    let need_blind_typo = fuzzy.typo_correction && n >= 2 && !can_segment_t9_as_clean_syllables(input);
    // 末尾音节疑似尚未打完时抬高盲纠错罚分（2.15 → 3.15），显著减少打到一半首选乱跳，同时保留完整错键召回
    let blind_penalty = if need_blind_typo && last_syllable_may_be_unfinished(input) {
        3.15
    } else {
        2.15
    };
    let has_touch_hints = fuzzy.typo_correction && !touch_hints.is_empty();

    let overlaps_other_lock = |origin: usize, start: usize, end: usize| -> bool {
        locked_syllables.iter().any(|(&ls, &(le, _))| {
            if ls == origin {
                return false;
            }
            start < le && end > ls
        })
    };

    for start in 0..n {
        if !is_t9_digit(bytes[start]) {
            continue;
        }
        let mut required_initial: Option<(&str, usize)> = None;
        if let Some(&(lock_end, ref lock_syl)) = locked_syllables.get(&start) {
            let end = lock_end.min(n);
            if end > start {
                let canon = canonical_syllable(lock_syl);
                if is_t9_initial_prefix_lock(canon) {
                    // 声母前缀锁：不发非法单字母完整音节，而是放行所有从 start 出发且以该声母开头的完整音节
                    required_initial = Some((canon, end));
                } else {
                    out.push(SyllableSpan {
                        start,
                        end,
                        syllable: canon.to_string(),
                        fuzzy_penalty: 0.0,
                        is_abbrev: false,
                        origin: SpanOrigin::Exact,
                    });
                    continue;
                }
            }
        }
        // 起点落入某个锁定区间内部（含完整音节锁内部或双字母声母锁 `zh`/`ch`/`sh` 的第 2 字节）：跳过
        if overlaps_other_lock(start, start, start + 1) {
            continue;
        }

        // 先按长度由长到短发射精确音节，再补充模糊音音节（避免同一 (start, end, syl) 重复）
        let mut seen: HashMap<(usize, String), usize> = HashMap::new();
        let max_len = (n - start).min(6);
        let mut fuzzy_added = 0usize;
        const MAX_FUZZY_PER_START: usize = 10;

        for len in (1..=max_len).rev() {
            let end = start + len;
            if let Some((_, min_end)) = required_initial {
                if end < min_end {
                    continue;
                }
            }
            if bytes[start..end].contains(&b'\'') || overlaps_other_lock(start, start, end) {
                continue;
            }
            let slice = &input[start..end];
            let exacts = exact_syllables_for_digits(slice);
            for &syl in exacts {
                if let Some((prefix, _)) = required_initial {
                    if !syl.starts_with(prefix) {
                        continue;
                    }
                }
                let key = (end, syl.to_string());
                if !seen.contains_key(&key) {
                    let idx = out.len();
                    out.push(SyllableSpan {
                        start,
                        end,
                        syllable: syl.to_string(),
                        fuzzy_penalty: 0.0,
                        is_abbrev: false,
                        origin: SpanOrigin::Exact,
                    });
                    seen.insert(key, idx);
                }
            }
            if any_fuzzy && len >= 2 && fuzzy_added < MAX_FUZZY_PER_START {
                for &syl in exacts {
                    if let Some((prefix, _)) = required_initial {
                        if !syl.starts_with(prefix) {
                            continue;
                        }
                    }
                    for (fsyl, penalty) in fuzzy.expand_fuzzy(syl) {
                        if penalty <= 0.0 {
                            continue;
                        }
                        if let Some((prefix, _)) = required_initial {
                            if !fsyl.starts_with(prefix) {
                                continue;
                            }
                        }
                        if fuzzy_added >= MAX_FUZZY_PER_START {
                            break;
                        }
                        let key = (end, fsyl.clone());
                        if let Some(&existing_idx) = seen.get(&key) {
                            if penalty < out[existing_idx].fuzzy_penalty {
                                out[existing_idx].fuzzy_penalty = penalty;
                            }
                        } else {
                            let idx = out.len();
                            out.push(SyllableSpan {
                                start,
                                end,
                                syllable: fsyl,
                                fuzzy_penalty: penalty,
                                is_abbrev: false,
                                origin: SpanOrigin::PhoneticFuzzy,
                            });
                            seen.insert(key, idx);
                            fuzzy_added += 1;
                        }
                    }
                }
            }
        }

        // 九宫格物理邻键错键容忍（依赖 `fuzzy.typo_correction`）：
        // 1) 若收到触屏边缘落点提示（`touch_hints`），即使原串合法也允许替换落点偏向的邻键；
        // 2) 若整串无法切分为合法拼音音节（明显误触），对无精确匹配的 2~6 键窗口尝试单键正交邻键替换。
        if need_blind_typo || has_touch_hints {
            let mut typo_added = 0usize;
            const MAX_TYPO_PER_START: usize = 8;
            let mut buf = [0u8; 6];
            for len in (2..=max_len).rev() {
                if typo_added >= MAX_TYPO_PER_START {
                    break;
                }
                let end = start + len;
                if let Some((_, min_end)) = required_initial {
                    if end < min_end {
                        continue;
                    }
                }
                if bytes[start..end].contains(&b'\'') || overlaps_other_lock(start, start, end) {
                    continue;
                }
                let slice = &input[start..end];
                let slice_has_exact = !exact_syllables_for_digits(slice).is_empty();
                let mut try_substitute = |offset: usize, alt_d: u8, penalty: f32| {
                    if typo_added >= MAX_TYPO_PER_START || !is_t9_digit(alt_d) {
                        return;
                    }
                    buf[..len].copy_from_slice(&bytes[start..end]);
                    if buf[offset] == alt_d {
                        return;
                    }
                    buf[offset] = alt_d;
                    let Ok(mutated) = std::str::from_utf8(&buf[..len]) else {
                        return;
                    };
                    for &syl in exact_syllables_for_digits(mutated) {
                        if let Some((prefix, _)) = required_initial {
                            if !syl.starts_with(prefix) {
                                continue;
                            }
                        }
                        if typo_added >= MAX_TYPO_PER_START {
                            break;
                        }
                        let key = (end, syl.to_string());
                        if let Some(&existing_idx) = seen.get(&key) {
                            if penalty < out[existing_idx].fuzzy_penalty {
                                out[existing_idx].fuzzy_penalty = penalty;
                            }
                        } else {
                            let idx = out.len();
                            out.push(SyllableSpan {
                                start,
                                end,
                                syllable: syl.to_string(),
                                fuzzy_penalty: penalty,
                                is_abbrev: false,
                                origin: SpanOrigin::AdjacentInvalid,
                            });
                            seen.insert(key, idx);
                            typo_added += 1;
                        }
                    }
                };

                // 优先处理带手指落点偏移的键位
                if has_touch_hints {
                    for offset in 0..len {
                        let abs_pos = start + offset;
                        if let Some(&(alt_d, raw_pen)) = touch_hints.get(&abs_pos) {
                            let pen = if slice_has_exact {
                                raw_pen.clamp(1.25, 2.25)
                            } else {
                                (raw_pen * 0.85).clamp(1.05, 2.0)
                            };
                            try_substitute(offset, alt_d, pen);
                        }
                    }
                }
                // 无落点提示但整串切分失败：对非法窗口尝试正交邻键替换
                if need_blind_typo && !slice_has_exact {
                    for offset in 0..len {
                        let orig_d = bytes[start + offset];
                        for &nb in t9_orthogonal_neighbors(orig_d) {
                            try_substitute(offset, nb, blind_penalty);
                        }
                    }
                }
            }
        }
    }
    out
}

/// 判断完整拼音音节 `canon_syl` 在当前词库与九宫格输入 `input[start..]` 下是否存在可用汉字路径：
/// 1) 词库 `syllable_trie` 中存在该单音节汉字；或
/// 2) `end` 之后仍有剩余数字，且以 `canon_syl'` 开头在词库中存在可匹配后续数字的多音节词条（如基础词库中的 `lve'you -> 略有`）。
///
/// 用于防止侧栏提供并锁定当前词库下无任何对应汉字的空音节（如 `nun`、基础词库单输 `lve`/`nve`/`rua`）导致回退提交原始数字。
pub fn t9_complete_syllable_has_lexicon_path(
    input: &str,
    _start: usize,
    end: usize,
    canon_syl: &str,
    lexicon: &CompiledLexicon,
) -> bool {
    let syl_trie = lexicon.syllable_trie();
    if !syl_trie.exact_lookup(canon_syl).is_empty() {
        return true;
    }
    let bytes = input.as_bytes();
    let n = bytes.len();
    let mut next_pos = end;
    while next_pos < n && bytes[next_pos] == b'\'' {
        next_pos += 1;
    }
    if next_pos >= n || !is_t9_digit(bytes[next_pos]) {
        return false;
    }
    let Some(nd1) = syl_trie.advance_node(0, canon_syl) else {
        return false;
    };
    let Some(sep_nd) = syl_trie.advance_node(nd1, "'") else {
        return false;
    };
    fn dfs_multi(
        pos: usize,
        node: u32,
        depth: usize,
        input: &str,
        bytes: &[u8],
        syl_trie: &ime_lexicon::TrieView<'_>,
    ) -> bool {
        let n = bytes.len();
        let mut p = pos;
        while p < n && bytes[p] == b'\'' {
            p += 1;
        }
        if p >= n || !is_t9_digit(bytes[p]) || depth >= 3 {
            return false;
        }
        let max_len = (n - p).min(6);
        for len in 1..=max_len {
            let end = p + len;
            if bytes[end - 1] == b'\'' || !is_t9_digit(bytes[end - 1]) {
                break;
            }
            for &syl in exact_syllables_for_digits(&input[p..end]) {
                let Some(next_nd) = syl_trie.advance_node(node, syl) else {
                    continue;
                };
                if !syl_trie.exact_entries(next_nd).is_empty() {
                    return true;
                }
                if let Some(next_sep) = syl_trie.advance_node(next_nd, "'") {
                    if dfs_multi(end, next_sep, depth + 1, input, bytes, syl_trie) {
                        return true;
                    }
                }
            }
        }
        false
    }
    dfs_multi(next_pos, sep_nd, 0, input, bytes, &syl_trie)
}

/// 为九宫格音节筛选栏计算从 `focus_pos` 出发的候选音节列表（按当前解码首选音节优先、词频与续接可行性排序）。
///
/// 例如输入 `"64426"`（`focus_pos = 0`）时，返回 `["ni", "mi", ...]`；
/// 用户点选 `"ni"` 锁定 `0..2` 后，`focus_pos` 自动推进到 `2`，返回 `["hao", "han", "gao", "gan", "ha", "ga", "he", "ge"]`。
pub fn t9_candidate_syllables(
    input: &str,
    focus_pos: usize,
    preferred_syllable: Option<&str>,
    lexicon: &CompiledLexicon,
    locked_syllables: &HashMap<usize, (usize, String)>,
) -> Vec<T9SyllableOption> {
    let n = input.len();
    let bytes = input.as_bytes();
    let mut pos = focus_pos.min(n);
    while pos < n && bytes[pos] == b'\'' {
        pos += 1;
    }
    if pos >= n || !is_t9_digit(bytes[pos]) {
        return Vec::new();
    }

    // 找到从 pos 起至下一个隔音符或下一个锁定音节之间的连续数字段上界
    let mut seg_limit = n;
    for i in pos..n {
        if !is_t9_digit(bytes[i]) {
            seg_limit = i;
            break;
        }
    }
    for (&ls, _) in locked_syllables {
        if ls > pos && ls < seg_limit {
            seg_limit = ls;
        }
    }

    let locked_here = locked_syllables.get(&pos);
    let locked_initial_prefix = locked_here.and_then(|(le, ls)| {
        let canon = canonical_syllable(ls);
        is_t9_initial_prefix_lock(canon).then_some((*le, canon))
    });
    let max_len = (seg_limit - pos).min(6);
    let mut scored: Vec<(f32, T9SyllableOption)> = Vec::new();
    let mut seen: HashSet<(String, usize)> = HashSet::new();

    // 1. 枚举所有精确匹配的合法拼音音节（长度 1..=max_len）；先跳过无精确音节的长度再查后缀可达性
    for len in (1..=max_len).rev() {
        let end = pos + len;
        let slice = &input[pos..end];
        let exacts = exact_syllables_for_digits(slice);
        if exacts.is_empty() {
            continue;
        }
        let rest_ok = end == n
            || bytes[end] == b'\''
            || locked_syllables.contains_key(&end)
            || can_segment_t9_as_clean_syllables(&input[end..]);
        for &syl in exacts {
            if let Some((min_end, prefix)) = locked_initial_prefix {
                if end < min_end || !syl.starts_with(prefix) {
                    continue;
                }
            }
            if !seen.insert((syl.to_string(), end)) {
                continue;
            }
            let is_locked = locked_here
                .is_some_and(|(le, ls)| *le == end && canonical_syllable(ls) == syl);
            let exact_hits = lexicon.syllable_trie().exact_lookup(syl);
            if !is_locked
                && exact_hits.is_empty()
                && !t9_complete_syllable_has_lexicon_path(input, pos, end, syl, lexicon)
            {
                continue;
            }
            let best_char_cost = exact_hits
                .first()
                .map(|id| lexicon.entry(id).cost())
                .unwrap_or(14.0);
            let is_preferred = preferred_syllable.is_some_and(|p| canonical_syllable(p) == syl);

            // 评分越小越靠前：锁定项/当前首选最优先，其次能顺畅切完剩余数字串的更长音节，再按单字最高频排序
            let mut rank = best_char_cost;
            if is_locked {
                rank -= 100.0;
            } else if is_preferred {
                rank -= 50.0;
            }
            if rest_ok {
                rank -= 8.0;
            }
            if len >= 2 {
                rank -= (len as f32) * 1.4;
            } else {
                // 单字母零声母音节（a / e / o）仅在剩余也能切完或单键输入时靠前，否则让位给双字母音节
                rank += if max_len > 1 { 4.5 } else { 0.0 };
            }
            scored.push((
                rank,
                T9SyllableOption {
                    syllable: syl.to_string(),
                    start: pos,
                    end,
                    is_locked,
                },
            ));
        }
    }

    // 1.5 若当前位置存在声母前缀锁（如先按 `9` 锁定 `w`，随后又续输了 `6` 变成 `96`），
    //     始终把已锁定的声母置顶展示以便用户随时点按解锁，下方紧跟该声母展开出的完整音节（如 `wo`）。
    if let Some((lock_end, prefix)) = locked_initial_prefix {
        let end = lock_end.min(seg_limit);
        if end > pos && seen.insert((prefix.to_string(), end)) {
            scored.push((
                -100.0,
                T9SyllableOption {
                    syllable: prefix.to_string(),
                    start: pos,
                    end,
                    is_locked: true,
                },
            ));
        }
    }

    // 2. 若仅输入 1 个数字、无完整音节覆盖当前位，或当前焦点位于简拼单字母声母（如在 `256` 中点选中间的 `k`、在 `976` 中点选 `s`），
    //    补充合法声母选项（如 `9` -> `w, y, z, x`，`5` -> `k, j, l`），并确认在词库中存在对应汉字
    let preferred_is_initial =
        preferred_syllable.is_some_and(|p| is_t9_initial_prefix_lock(canonical_syllable(p)));
    if max_len == 1
        || scored.is_empty()
        || preferred_is_initial
        || (locked_initial_prefix.is_some() && scored.len() <= 1)
    {
        if max_len >= 2 {
            let pair = &input[pos..pos + 2];
            for cand in ["zh", "ch", "sh"] {
                if syllable_matches_t9(cand, pair) && seen.insert((cand.to_string(), pos + 2)) {
                    let is_locked = locked_here.is_some_and(|(le, ls)| *le == pos + 2 && ls == cand);
                    let is_preferred = preferred_syllable.is_some_and(|p| canonical_syllable(p) == cand);
                    let rank = if is_locked {
                        -100.0
                    } else if is_preferred {
                        -50.0
                    } else {
                        22.0
                    };
                    scored.push((
                        rank,
                        T9SyllableOption {
                            syllable: cand.to_string(),
                            start: pos,
                            end: pos + 2,
                            is_locked,
                        },
                    ));
                }
            }
        }
        for &b in t9_letters_for_digit(bytes[pos]) {
            let s = (b as char).to_string();
            if s == "i" || s == "u" || s == "v" {
                continue;
            }
            if seen.insert((s.clone(), pos + 1)) {
                let abbrev_hits = lexicon.abbrev_trie().exact_lookup(&s);
                let syl_hits = lexicon.syllable_trie().exact_lookup(&s);
                if abbrev_hits.is_empty() && syl_hits.is_empty() {
                    continue;
                }
                let best_cost = abbrev_hits
                    .first()
                    .or_else(|| syl_hits.first())
                    .map(|id| lexicon.entry(id).cost())
                    .unwrap_or(18.0);
                let is_locked = locked_here.is_some_and(|(le, ls)| *le == pos + 1 && ls == &s);
                let is_preferred = preferred_syllable.is_some_and(|p| canonical_syllable(p) == s);
                let rank = if is_locked {
                    -100.0
                } else if is_preferred {
                    -50.0
                } else if preferred_is_initial {
                    best_cost - 2.0
                } else {
                    25.0 + best_cost
                };
                scored.push((
                    rank,
                    T9SyllableOption {
                        syllable: s.clone(),
                        start: pos,
                        end: pos + 1,
                        is_locked,
                    },
                ));
            }
        }
    }

    scored.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| b.1.end.cmp(&a.1.end))
            .then_with(|| a.1.syllable.cmp(&b.1.syllable))
    });
    scored.into_iter().take(16).map(|(_, opt)| opt).collect()
}

/// 空白输入框或句末标点后的高频起手词表（供折叠屏九宫格空闲态左侧面板直接点选）
const STARTER_WORDS: &[&str] = &[
    "我", "你", "是", "好", "有",
    "可以", "在", "哈哈", "不", "没",
    "现在", "今天", "明天", "我们", "这个",
    "怎么", "什么", "觉得", "好的", "谢谢",
    "已经", "就是", "一下", "还是", "但是",
    "因为", "所以", "知道", "嗯", "啊",
];

#[inline]
fn is_cjk_char(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF)
}

/// 日常高频自然接续候选池（供高扇出前词如「你/我/是/的/我们」直接用 O(1) Bigram 精确打分，
/// 避免纯 PMI Top-K 被古语/低频专名/生僻搭配垄断首屏；排序完全仍由词库真实 Bigram 概率与活跃度决定）
const COMMON_FOLLOWERS: &[&str] = &[
    "好", "是", "在", "有", "不", "没", "去", "来", "看", "说", "想", "要", "能", "会", "也",
    "都", "就", "还", "又", "再", "先", "才", "很", "太", "真", "更", "最", "把", "被", "让",
    "给", "跟", "和", "对", "到", "从", "比", "们", "的", "了", "吗", "呢", "吧", "啊",
    "可以", "觉得", "知道", "喜欢", "怎么", "什么", "为什么", "时候", "地方", "东西", "问题",
    "事情", "意思", "时间", "朋友", "感觉", "工作", "生活", "大家", "自己", "这里", "那里",
    "人", "想法", "意见", "建议", "办法", "机会", "小时", "消息", "电话", "手机", "电脑",
    "现在", "今天", "明天", "昨天", "刚才", "刚刚", "以前", "以后", "之后", "之前", "最近",
    "已经", "正在", "一直", "总是", "经常", "偶尔", "还是", "就是", "只是", "都是", "不是",
    "也是", "没有", "还没", "不要", "不用", "不会", "不想", "不能", "应该", "需要", "准备",
    "开始", "继续", "完成", "解决", "确认", "检查", "研究", "看看", "试试", "一起", "一下",
    "一点", "一样", "一个", "这个", "那个", "这样", "那样", "真的", "确实", "其实", "可能",
    "肯定", "一定", "大概", "好像", "希望", "打算", "决定", "发现", "看到", "收到", "找到",
    "明白", "理解", "同意", "方便", "麻烦", "正常", "重要", "简单", "清楚", "合适", "直接",
    "尽快", "马上", "比较", "非常", "特别", "挺好", "不错", "厉害", "开心", "高兴", "放心",
    "因为", "所以", "但是", "如果", "虽然", "不过", "而且", "或者", "然后", "接着",
];

/// 主动联想展示过滤（仅过滤空闲面板未经用户拼写即主动推送的粗俗/侮辱/令人不适短语，绝不影响用户主动输入拼音检索）
fn is_blocked_proactive_prediction(prev: &str, word: &str) -> bool {
    const EXACT_BLOCKED: &[&str] = &[
        "丫", "丫的", "侬", "操", "艹", "草泥马", "妈的", "他妈", "他妈的", "她妈", "她妈的",
        "你妈", "你妈的", "卧槽", "我操", "我靠", "泥马", "尼玛", "傻逼", "沙雕", "智障",
        "白痴", "蠢货", "废物", "滚蛋", "去死", "混蛋", "王八蛋", "狗日", "狗日的", "狗娘",
        "逼", "装逼", "牛逼", "撕逼", "傻叉", "二逼", "贱人", "婊子", "妈逼", "鸡巴", "屌",
        "屁眼", "脑残", "弱智", "死妈", "杂种", "畜生", "狗屎", "放屁", "闭嘴", "死定",
        "蛋疼", "扯淡", "滚", "找死", "该死",
        // 排泄/血腥/丧葬/自伤等不适合无提示主动弹出的词（仍可通过正常打拼音输入）
        "屎", "尿", "屁", "粪", "拉屎", "撒尿", "人肉", "狗肉", "死讯", "尸体", "尸",
        "上坟", "自杀", "棺材", "冥币", "火葬", "自残", "跳楼", "凶杀", "分尸", "奸杀",
        "强奸", "嫖娼", "色情", "淫秽", "阳痿", "早泄",
    ];
    if EXACT_BLOCKED.contains(&word) {
        return true;
    }
    // 组合型粗俗/冒犯短语（如「你妹」「你全家」「你大爷」「我靠」）
    if prev.ends_with('你') && matches!(word, "妹" | "大爷" | "全家" | "丫" | "妈" | "爹" | "滚") {
        return true;
    }
    if prev.ends_with('我') && matches!(word, "靠" | "擦" | "草" | "晕" | "呸") {
        return true;
    }
    const SUBSTR_BLOCKED: &[&str] = &[
        "他妈", "她妈", "你妈", "妈逼", "傻逼", "装逼", "牛逼", "二逼", "操你", "草泥马",
        "卧槽", "狗日", "王八蛋", "鸡巴", "贱人", "婊子", "脑残", "死妈",
        "人肉", "狗肉", "尸体", "自杀", "死讯", "上坟", "拉屎", "撒尿", "放屁",
        "分尸", "奸杀", "强奸", "嫖娼",
    ];
    SUBSTR_BLOCKED.iter().any(|&p| word.contains(p))
}

fn is_transparent_bridge_char(c: char) -> bool {
    matches!(c, '的' | '地' | '得' | '了' | '着' | '过' | '个')
}

fn is_cn_numeral_char(c: char) -> bool {
    matches!(
        c,
        '一' | '两' | '二' | '三' | '四' | '五' | '六' | '七' | '八' | '九' | '十' | '百' | '千' | '几' | '每' | '多' | '半'
    )
}

fn is_weak_single_head_char(c: char) -> bool {
    matches!(
        c,
        '我' | '你' | '他' | '她' | '它' | '们' | '这' | '那' | '哪' | '的' | '地' | '得'
            | '了' | '着' | '过' | '个' | '里' | '中' | '上' | '下' | '内' | '外' | '在' | '是'
            | '有' | '不' | '很' | '太' | '最' | '更' | '都' | '也' | '就' | '还' | '又' | '把'
            | '被' | '和' | '与' | '跟' | '对' | '向' | '从' | '到' | '为' | '大' | '小'
    )
}

fn is_invalid_after_bridge(bridge: char, next: &str) -> bool {
    match bridge {
        '的' => matches!(
            next,
            "的" | "地" | "得" | "了" | "着" | "过" | "吗" | "呢" | "吧" | "啊" | "把" | "被"
                | "在" | "和" | "与" | "或" | "而" | "但" | "却" | "就" | "也" | "都" | "还"
                | "又" | "很" | "太" | "非常" | "比较" | "十分" | "极其" | "并" | "并且" | "以及"
        ),
        '地' | '得' => matches!(next, "的" | "地" | "得" | "了" | "吗" | "呢" | "吧"),
        '了' | '着' | '过' => matches!(next, "了" | "着" | "过" | "的" | "地" | "得"),
        '个' => matches!(next, "个" | "的" | "地" | "得" | "了" | "着" | "过"),
        _ => false,
    }
}

/// 结合光标前上文、词库 100 万条 Bigram 及个人习惯搭配，预测空闲态下一词联想列表。
///
/// - 光标前为空或以标点/空白结尾时，返回高频起手词；
/// - 光标前以透明虚词/量词桥接结尾（如 `...的`、`...了`、`...一个`、`...两个`）时，穿透虚词回溯前驱实词中心语
///   （如「猛烈的 → 猛烈 → 攻势」「发动了 → 发动 → 攻击」「做了一个 → 做 → 实验」），并结合虚词自身的语法兼容分排序，
///   彻底避免落入单字 `bg("的", *)` / `bg("了", *)` / `bg("个", *)` 的低质量固定清单；
/// - 对 2 字及以上实词前驱适当压制高扇出单字虚词的常用度偏置，让固定搭配与 2~3 字实词稳定进入前 5；
/// - 过滤粗俗/侮辱/令人不适的主动推送词；最后用高频起手词补足至 `limit` 条。
pub fn predict_next_words(
    lexicon: &CompiledLexicon,
    user_dict: &UserDict,
    context: &str,
    limit: usize,
) -> Vec<String> {
    predict_next_words_with_trigram(lexicon, None, user_dict, context, limit)
}

/// 纯单字高频虚词集合：在三元真实概率预测的前 5 个位置中最多放 2 个，避免前排全被「的/了/是/在/有」占满，
/// 同时保留真实高概率虚词与 2 字及以上真实高概率实词的平衡（见整体优化方案 4.8）。
#[inline]
fn is_high_freq_single_function_word(w: &str) -> bool {
    matches!(
        w,
        "的" | "了" | "是" | "在" | "有" | "也" | "就" | "都" | "和" | "与" | "或" | "而"
            | "这" | "那" | "一" | "个" | "着" | "过" | "地" | "得" | "不" | "我" | "你"
            | "他" | "她" | "它" | "们" | "把" | "被" | "给" | "到" | "对" | "为" | "从"
    )
}

/// 结合零拷贝三元语言模型真实回退概率（若已加载）、个人历史搭配与主词库 Bigram，预测空闲态下一词联想列表。
pub fn predict_next_words_with_trigram(
    lexicon: &CompiledLexicon,
    trigram_lm: Option<&ime_lexicon::TrigramLm>,
    user_dict: &UserDict,
    context: &str,
    limit: usize,
) -> Vec<String> {
    if limit == 0 {
        return Vec::new();
    }
    let mut results: Vec<String> = Vec::with_capacity(limit);
    let mut seen: HashSet<String> = HashSet::new();

    let active_ctx = crate::decoder::active_line_before_cursor(context);
    let last_char = active_ctx.chars().next_back();
    if let Some(lm) = trigram_lm {
        if last_char.is_some_and(is_cjk_char) {
            let cjk_tail: Vec<char> = active_ctx
                .chars()
                .rev()
                .take_while(|&c| is_cjk_char(c))
                .take(8)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let tail_len = cjk_tail.len();
            let tail_ch = cjk_tail[tail_len - 1];
            let bridge_tail = is_transparent_bridge_char(tail_ch).then_some(tail_ch);

            // 1) 优先个人历史搭配（直接后缀 4..=1，含跨虚词桥接）
            let mut user_scored: HashMap<String, f32> = HashMap::new();
            for w_len in (1..=tail_len.min(4)).rev() {
                let suffix: String = cjk_tail[tail_len - w_len..].iter().collect();
                let len_bonus = (w_len.saturating_sub(1) as f32) * 1.2;
                for (next, bonus) in user_dict.bigram_followers(&suffix, 16) {
                    if !next.is_empty()
                        && next.chars().all(is_cjk_char)
                        && next.chars().count() <= 4
                        && !is_blocked_proactive_prediction(&suffix, next)
                    {
                        let s = bonus + len_bonus;
                        user_scored
                            .entry(next.to_string())
                            .and_modify(|cur| {
                                if s > *cur {
                                    *cur = s;
                                }
                            })
                            .or_insert(s);
                    }
                }
            }
            if let Some(bch) = bridge_tail {
                if tail_len >= 2 {
                    let head = &cjk_tail[..tail_len - 1];
                    for w_len in (1..=head.len().min(4)).rev() {
                        if w_len == 1 && is_weak_single_head_char(head[head.len() - 1]) {
                            continue;
                        }
                        let anchor: String = head[head.len() - w_len..].iter().collect();
                        let len_bonus = (w_len.saturating_sub(1) as f32) * 1.0;
                        for (next, bonus) in user_dict.bigram_followers(&anchor, 12) {
                            if !next.is_empty()
                                && next.chars().all(is_cjk_char)
                                && next.chars().count() <= 4
                                && !is_invalid_after_bridge(bch, next)
                                && !is_blocked_proactive_prediction(&anchor, next)
                            {
                                let s = bonus + len_bonus - 0.3;
                                user_scored
                                    .entry(next.to_string())
                                    .and_modify(|cur| {
                                        if s > *cur {
                                            *cur = s;
                                        }
                                    })
                                    .or_insert(s);
                            }
                        }
                    }
                }
            }
            let mut user_ranked: Vec<(String, f32)> = user_scored.into_iter().collect();
            user_ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            for (w, _) in user_ranked {
                if results.len() >= limit {
                    return results;
                }
                if seen.insert(w.clone()) {
                    results.push(w);
                }
            }

            // 2) 零拷贝三元语言模型真实回退概率 `P(c | a, b)`
            let (ctx_a, ctx_b) = crate::trigram_decoder::context_tail_ids(lm, active_ctx);
            if ctx_b != lm.bos_id() && ctx_b != lm.unk_id() {
                let prev_word = lm.word_str(ctx_b).unwrap_or("");
                let a_opt = (ctx_a != lm.bos_id() && ctx_a != lm.unk_id()).then_some(ctx_a);
                let raw_followers = lm.top_followers(a_opt, ctx_b, (limit * 4).max(48));
                let mut deferred_func: Vec<String> = Vec::new();
                let mut top5_func_count = results
                    .iter()
                    .take(5)
                    .filter(|w| is_high_freq_single_function_word(w))
                    .count();
                for (w, _score) in raw_followers {
                    if results.len() >= limit {
                        break;
                    }
                    if w.is_empty()
                        || !w.chars().all(is_cjk_char)
                        || w.chars().count() > 4
                        || seen.contains(w)
                        || is_blocked_proactive_prediction(prev_word, w)
                    {
                        continue;
                    }
                    if let Some(bch) = bridge_tail {
                        if is_invalid_after_bridge(bch, w) {
                            continue;
                        }
                    }
                    if results.len() < 5 && is_high_freq_single_function_word(w) {
                        if top5_func_count >= 2 {
                            deferred_func.push(w.to_string());
                            continue;
                        }
                        top5_func_count += 1;
                    }
                    seen.insert(w.to_string());
                    results.push(w.to_string());
                }
                for w in deferred_func {
                    if results.len() >= limit {
                        break;
                    }
                    if seen.insert(w.clone()) {
                        results.push(w);
                    }
                }
                if results.len() >= limit {
                    return results;
                }
            }
        }
    }

    if last_char.is_some_and(is_cjk_char) {
        // 提取末尾连续中文片段，最多取最后 10 字（支撑穿透虚词/代词回溯前驱实词主题）
        let cjk_tail: Vec<char> = active_ctx
            .chars()
            .rev()
            .take_while(|&c| is_cjk_char(c))
            .take(10)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let len = cjk_tail.len();
        let mut scored: HashMap<String, f32> = HashMap::new();

        // 1) 若末尾落在透明虚词/量词桥接（的/地/得/了/着/过/数词+个）上，先穿透桥接检索前驱实词中心语
        let tail_ch = cjk_tail[len - 1];
        let mut penetrated_hits = 0usize;
        let bridge_head_end: Option<(char, usize)> = if matches!(tail_ch, '的' | '地' | '得' | '了' | '着' | '过') {
            (len >= 2).then_some((tail_ch, len - 1))
        } else if tail_ch == '个' && len >= 2 && !matches!(cjk_tail[len - 2], '这' | '那' | '哪') {
            let mut pos = len - 1;
            let mut stripped_num = 0usize;
            while pos > 0 && stripped_num < 3 && is_cn_numeral_char(cjk_tail[pos - 1]) {
                pos -= 1;
                stripped_num += 1;
            }
            if pos > 0 && matches!(cjk_tail[pos - 1], '了' | '着' | '过') {
                pos -= 1;
            }
            (pos >= 1).then_some(('个', pos))
        } else {
            None
        };

        if let Some((bridge_ch, head_end)) = bridge_head_end {
            let bridge_str = bridge_ch.to_string();
            let head = &cjk_tail[..head_end];
            // 构造待检索的前驱实词锚点列表：(anchor_text, weight_offset)
            let mut anchors: Vec<(String, f32)> = Vec::new();
            let max_w = head.len().min(4);
            for w_len in (1..=max_w).rev() {
                if w_len == 1 && is_weak_single_head_char(head[head.len() - 1]) {
                    continue;
                }
                let s: String = head[head.len() - w_len..].iter().collect();
                if lexicon.bigram_follower_count(&s) > 0 || !user_dict.bigram_followers(&s, 1).is_empty() {
                    let bonus = (w_len.saturating_sub(1) as f32) * 1.6;
                    anchors.push((s, bonus));
                }
            }
            // 若紧邻桥接的前驱是代词/方位词（如「发到我的」「数学里的」「手中 的」「做了一个」）或直接中心语未命中，
            // 向前再回溯 1~5 字寻找最近的 2 字实词主题/谓词，按距离温和衰减
            let head_ends_weak = head.last().copied().is_some_and(is_weak_single_head_char);
            if head_ends_weak || anchors.is_empty() {
                let mut added_back = 0usize;
                for dist in 1..=head.len().saturating_sub(1).min(5) {
                    let end_i = head.len() - dist;
                    if end_i >= 2 {
                        let s2: String = head[end_i - 2..end_i].iter().collect();
                        if lexicon.bigram_follower_count(&s2) > 0 && !anchors.iter().any(|(a, _)| a == &s2) {
                            let decay = 0.55 * (dist as f32);
                            anchors.push((s2, 1.2 - decay));
                            added_back += 1;
                            if added_back >= 2 {
                                break;
                            }
                        }
                    }
                }
                // 对「我等了你两个」「飞机晚点了三个」这类 `数词+个` 且前驱未提供具体量词单位时，保留前驱实动词 1 字回退
                if bridge_ch == '个' && anchors.is_empty() && head_end >= 1 {
                    let last_h = head[head_end - 1];
                    if !is_weak_single_head_char(last_h) {
                        let s1 = last_h.to_string();
                        if lexicon.bigram_follower_count(&s1) > 0 {
                            anchors.push((s1, -0.4));
                        }
                    }
                }
            }

            for (anchor, anchor_offset) in &anchors {
                for (next, bonus) in user_dict.bigram_followers(anchor, 16) {
                    if !next.is_empty()
                        && next.chars().all(is_cjk_char)
                        && next.chars().count() <= 4
                        && !is_invalid_after_bridge(bridge_ch, next)
                        && !is_blocked_proactive_prediction(anchor, next)
                    {
                        let score = bonus + anchor_offset + 3.6;
                        scored
                            .entry(next.to_string())
                            .and_modify(|s| {
                                if score > *s {
                                    *s = score;
                                }
                            })
                            .or_insert(score);
                        penetrated_hits += 1;
                    }
                }
                let fanout = lexicon.bigram_follower_count(anchor);
                if fanout == 0 {
                    continue;
                }
                let fetch = if fanout <= 256 {
                    fanout
                } else {
                    limit.saturating_mul(6).clamp(96, 160)
                };
                for (next, bonus) in lexicon.bigram_followers(anchor, fetch) {
                    if next.is_empty()
                        || !next.chars().all(is_cjk_char)
                        || next.chars().count() > 4
                        || is_invalid_after_bridge(bridge_ch, next)
                        || is_blocked_proactive_prediction(anchor, next)
                    {
                        continue;
                    }
                    let followers = lexicon.bigram_follower_count(next);
                    let commonness = if followers == 0 {
                        -1.6
                    } else {
                        ((followers as f32 + 1.0).ln() * 0.58).min(4.6)
                    };
                    let bridge_compat = (lexicon.bigram_bonus(&bridge_str, next) * 0.38).min(2.4);
                    let single_pen = if next.chars().count() == 1 { 1.9 } else { 0.0 };
                    let score = bonus + anchor_offset + commonness + bridge_compat - single_pen;
                    scored
                        .entry(next.to_string())
                        .and_modify(|s| {
                            if score > *s {
                                *s = score;
                            }
                        })
                        .or_insert(score);
                    penetrated_hits += 1;
                }
            }
        }

        // 2) 直接后缀 Bigram（w_len = 4..=1；对透明单字虚词的原始回退在已穿透命中时大幅衰减，防「显卡/好几/日夜」霸榜）
        let direct_max = len.min(4);
        for w_len in (1..=direct_max).rev() {
            let suffix: String = cjk_tail[len - w_len..].iter().collect();
            let is_bare_bridge = w_len == 1 && is_transparent_bridge_char(cjk_tail[len - 1]);
            let bridge_attenuation = if is_bare_bridge && penetrated_hits >= 3 {
                -5.2
            } else if is_bare_bridge && penetrated_hits > 0 {
                -2.6
            } else {
                0.0
            };
            let len_bonus = (w_len.saturating_sub(1) as f32) * 1.8;

            for (next, bonus) in user_dict.bigram_followers(&suffix, 24) {
                if !next.is_empty()
                    && next.chars().all(is_cjk_char)
                    && next.chars().count() <= 4
                    && !is_blocked_proactive_prediction(&suffix, next)
                {
                    let score = bonus + len_bonus + 4.0 + bridge_attenuation;
                    scored
                        .entry(next.to_string())
                        .and_modify(|s| {
                            if score > *s {
                                *s = score;
                            }
                        })
                        .or_insert(score);
                }
            }

            let fanout = lexicon.bigram_follower_count(&suffix);
            if fanout == 0 {
                continue;
            }

            let single_lex_pen = if w_len >= 2 { 1.4 } else { 0.0 };
            let mut consider_lex_follower = |next: &str, bonus: f32, common_lift: f32| {
                if next.is_empty()
                    || !next.chars().all(is_cjk_char)
                    || next.chars().count() > 4
                    || is_blocked_proactive_prediction(&suffix, next)
                {
                    return;
                }
                let followers = lexicon.bigram_follower_count(next);
                // 结合 PMI 搭配强度与后继词自身常用活跃度（逼近 log P(next | prev)）：
                // 孤立生僻/古语词（自身极少作前驱）降权；2 字及以上前驱适当削弱高扇出单字虚词偏置，
                // 让固定搭配与 2~3 字内容词稳定进入前 5。
                let commonness = if followers == 0 {
                    -1.6
                } else {
                    ((followers as f32 + 1.0).ln() * 0.62).min(5.0)
                };
                let char_pen = if next.chars().count() == 1 {
                    single_lex_pen
                } else {
                    0.0
                };
                let score = bonus + len_bonus + commonness + common_lift + bridge_attenuation - char_pen;
                scored
                    .entry(next.to_string())
                    .and_modify(|s| {
                        if score > *s {
                            *s = score;
                        }
                    })
                    .or_insert(score);
            };

            let fetch = if fanout <= 256 {
                fanout
            } else {
                limit.saturating_mul(6).clamp(96, 160)
            };
            for (next, bonus) in lexicon.bigram_followers(&suffix, fetch) {
                consider_lex_follower(next, bonus, 0.0);
            }
            // 对高扇出前词（如「的/是/我/你/在/我们」），额外对日常高频接续词做 O(1) Bigram 查分（约 0.1ms），
            // 确保中等 PMI 但极高频的日常接续（如「的时候/的人/可以/觉得/不是」）不被低频高 PMI 词（如「的→显卡」）淹没
            if fanout > fetch {
                let common_lift = if is_bare_bridge { 4.2 } else { 0.0 };
                let bridge_ch_opt = is_bare_bridge.then_some(cjk_tail[len - 1]);
                for &cand in COMMON_FOLLOWERS {
                    if cand == suffix {
                        continue;
                    }
                    if let Some(bch) = bridge_ch_opt {
                        if is_invalid_after_bridge(bch, cand) {
                            continue;
                        }
                    }
                    let bonus = lexicon.bigram_bonus(&suffix, cand);
                    if bonus > 0.0 {
                        consider_lex_follower(cand, bonus, common_lift);
                    }
                }
            }
        }
        let mut ranked: Vec<(String, f32)> = scored.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (word, _) in ranked {
            if results.len() >= limit {
                break;
            }
            if seen.insert(word.clone()) {
                results.push(word);
            }
        }
    }

    for &word in STARTER_WORDS {
        if results.len() >= limit {
            break;
        }
        if seen.insert(word.to_string()) {
            results.push(word.to_string());
        }
    }
    results
}

/// 将九宫格边上的多个标准拼音音节精确对齐到原始九宫格数字串区间 `[start, end)`，
/// 返回每个音节对应的 `(rel_start, rel_end)` 字节范围。
pub fn align_t9_edge_syllables(raw_digits: &str, syls: &[&str]) -> Option<Vec<(usize, usize)>> {
    let bytes = raw_digits.as_bytes();
    let n = bytes.len();
    let k = syls.len();
    if k == 0 || n == 0 {
        return None;
    }

    fn dfs(
        raw: &str,
        pos: usize,
        syls: &[&str],
        idx: usize,
        out: &mut Vec<(usize, usize)>,
    ) -> bool {
        let bytes = raw.as_bytes();
        let n = bytes.len();
        let mut cur = pos;
        while cur < n && bytes[cur] == b'\'' {
            cur += 1;
        }
        if idx == syls.len() {
            return cur == n;
        }
        if cur >= n {
            return false;
        }
        let rem_syls = syls.len() - idx - 1;
        let max_end = n.saturating_sub(rem_syls).min(cur + 6);
        let syl = syls[idx];

        // 1) 优先尝试精确匹配 T9 数字长度
        let target_t9 = t9_code_of_pinyin(syl);
        let exact_end = cur + target_t9.len();
        if exact_end <= max_end
            && !bytes[cur..exact_end].contains(&b'\'')
            && &raw[cur..exact_end] == target_t9.as_str()
        {
            out.push((cur, exact_end));
            if dfs(raw, exact_end, syls, idx + 1, out) {
                return true;
            }
            out.pop();
        }
        // 2) 回退：处理模糊音（如 z/zh、in/ing 长度差 1）或末尾未输完前缀
        for end in (cur + 1..=max_end).rev() {
            if end == exact_end || bytes[cur..end].contains(&b'\'') {
                continue;
            }
            let slice = &raw[cur..end];
            let ok = is_valid_or_alias_syllable(syl)
                && (target_t9.starts_with(slice)
                    || !exact_syllables_for_digits(slice).is_empty()
                    || end - cur == 1);
            if ok {
                out.push((cur, end));
                if dfs(raw, end, syls, idx + 1, out) {
                    return true;
                }
                out.pop();
            }
        }
        false
    }

    let mut out = Vec::with_capacity(k);
    if fits_spellings(raw_digits, syls, &mut out) {
        return Some(out);
    }
    if dfs(raw_digits, 0, syls, 0, &mut out) && out.len() == k {
        Some(out)
    } else {
        None
    }
}

/// 这些音节可能敲成的样子里，找一种和 `raw_digits` 对得上的，切法写进 `out`。
///
/// 每个音节可以是标准拼音，也可以是模糊音的写法（知道少敲一个 h 是 94326）；最后一个可以没有打完。
/// 先找一个数字都不差的；都没有，再找全词只差一个的，那是按错了一个键。只差一个要看全词：
/// 「知」多切一个数字成了 943，和标准的 944 也只差一个
fn fits_spellings(raw_digits: &str, syls: &[&str], out: &mut Vec<(usize, usize)>) -> bool {
    fn fits(raw: &[u8], pos: usize, spellings: &[Vec<String>], wrong: usize, out: &mut Vec<(usize, usize)>) -> bool {
        let pos = pos + raw[pos..].iter().take_while(|&&b| b == b'\'').count();
        let Some(codes) = spellings.get(out.len()) else {
            return pos == raw.len();
        };
        let is_last = out.len() + 1 == spellings.len();
        for code in codes {
            let len = if is_last { code.len().min(raw.len() - pos) } else { code.len() };
            let Some(typed) = raw.get(pos..pos + len).filter(|typed| !typed.is_empty() && !typed.contains(&b'\'')) else {
                continue;
            };
            let missed = typed.iter().zip(code.bytes()).filter(|(typed, code)| **typed != *code).count();
            if missed > wrong {
                continue;
            }
            out.push((pos, pos + len));
            if fits(raw, pos + len, spellings, wrong - missed, out) {
                return true;
            }
            out.pop();
        }
        false
    }

    let raw = raw_digits.as_bytes();
    let mut spellings: Vec<Vec<String>> = syls.iter().map(|syl| vec![t9_code_of_pinyin(syl)]).collect();
    // 多半就是标准写法，用不着展开模糊音
    if fits(raw, 0, &spellings, 0, out) {
        return true;
    }
    let fuzzy = FuzzyPinyinConfig::default();
    for (syl, codes) in syls.iter().zip(&mut spellings) {
        for (form, _) in fuzzy.expand_fuzzy(syl) {
            let code = t9_code_of_pinyin(&form);
            if !codes.contains(&code) {
                codes.push(code);
            }
        }
    }
    fits(raw, 0, &spellings, 0, out) || fits(raw, 0, &spellings, 1, out)
}

/// 枚举无分隔纯净全拼串 `norm` 切分为恰好 `k` 个合法完整拼音音节的全部方案（上限 `max_results` 条，用于旧词库无 `syllable_code` 记录的消歧）。
fn enumerate_exact_k_syllable_cuts(
    norm: &str,
    k: usize,
    max_results: usize,
) -> Vec<Vec<String>> {
    let mut results = Vec::new();
    let mut cur = Vec::with_capacity(k);
    fn dfs(
        rem: &str,
        k: usize,
        max_results: usize,
        cur: &mut Vec<String>,
        out: &mut Vec<Vec<String>>,
    ) {
        if out.len() >= max_results || rem.len() < k {
            return;
        }
        if k == 1 {
            if rem.len() <= 6 && is_valid_or_alias_syllable(rem) {
                cur.push(canonical_syllable(rem).to_string());
                out.push(cur.clone());
                cur.pop();
            }
            return;
        }
        let max_len = (rem.len() - (k - 1)).min(6);
        for len in (1..=max_len).rev() {
            let piece = &rem[..len];
            if is_valid_or_alias_syllable(piece) {
                cur.push(canonical_syllable(piece).to_string());
                dfs(&rem[len..], k - 1, max_results, cur, out);
                cur.pop();
                if out.len() >= max_results {
                    return;
                }
            }
        }
    }
    dfs(norm, k, max_results, &mut cur, &mut results);
    results
}

/// 校验个人词库中的一条记录 `(code_key, syllable_code, text)` 是否与当前九宫格原始输入 `input` 的显式分词边界（`'`）
/// 以及用户已选的音节/声母锁定（`locked_syllables`）完全兼容。
///
/// - 优先使用落盘保留的带边界音节串 `syllable_code`（如 `"fan'gan"` vs `"fang'an"`）；
/// - 对旧版本无边界记录，枚举全部合法 k 段切分并用词库整词/逐字读音核验对应文字（如「反感」仅命中 `fan'gan`，绝不误配 `fang'an`）；
/// - 若旧记录存在多种合法切分且无法唯一核验，当用户已指定显式 `'` 或锁定时返回 `None` 跳过，绝不突破用户指定的边界。
pub fn validate_t9_user_record_alignment(
    input: &str,
    code_key: &str,
    syllable_code: Option<&str>,
    text: &str,
    lexicon: &CompiledLexicon,
    locked_syllables: &HashMap<usize, (usize, String)>,
) -> Option<String> {
    let char_cnt = text.chars().count();
    if char_cnt == 0 || text.is_ascii() || !text.chars().all(is_cjk_char) {
        return None;
    }

    // 1. 提取可靠的标准完整拼音音节序列（个数必须等于汉字数）
    let explicit_src = syllable_code
        .filter(|s| !s.is_empty())
        .or_else(|| (code_key.contains('\'') || code_key.contains(' ')).then_some(code_key));
    let syls: Vec<String> = if let Some(src) = explicit_src {
        let parts: Vec<String> = src
            .split(|c: char| c == '\'' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .map(|s| canonical_syllable(&s.to_ascii_lowercase()).to_string())
            .collect();
        if parts.len() != char_cnt || !parts.iter().all(|s| is_valid_or_alias_syllable(s)) {
            return None;
        }
        parts
    } else {
        let norm = UserDict::normalize_key(code_key);
        if norm.is_empty() || !norm.bytes().all(|b| b.is_ascii_lowercase()) {
            return None;
        }
        if char_cnt == 1 {
            let canon = canonical_syllable(&norm).to_string();
            if !is_valid_or_alias_syllable(&canon) {
                return None;
            }
            vec![canon]
        } else {
            let all_cuts = enumerate_exact_k_syllable_cuts(&norm, char_cnt, 8);
            if all_cuts.is_empty() {
                return None;
            }
            if all_cuts.len() == 1 {
                all_cuts.into_iter().next().unwrap()
            } else {
                let syl_trie = lexicon.syllable_trie();
                let word_verified: Vec<Vec<String>> = all_cuts
                    .iter()
                    .filter(|cut| {
                        let joined = cut.join("'");
                        syl_trie
                            .exact_lookup(&joined)
                            .iter()
                            .any(|id| lexicon.entry(id).text() == text)
                    })
                    .cloned()
                    .collect();
                if word_verified.len() == 1 {
                    word_verified.into_iter().next().unwrap()
                } else {
                    let chars: Vec<char> = text.chars().collect();
                    let char_verified: Vec<Vec<String>> = all_cuts
                        .iter()
                        .filter(|cut| {
                            cut.iter().zip(chars.iter()).all(|(syl, &ch)| {
                                let mut buf = [0u8; 4];
                                let ch_str = ch.encode_utf8(&mut buf);
                                syl_trie
                                    .exact_lookup(syl)
                                    .iter()
                                    .any(|id| lexicon.entry(id).text() == ch_str)
                            })
                        })
                        .cloned()
                        .collect();
                    if char_verified.len() == 1 {
                        char_verified.into_iter().next().unwrap()
                    } else if input.contains('\'') || !locked_syllables.is_empty() {
                        return None;
                    } else if let Some(first) = char_verified.into_iter().next() {
                        first
                    } else {
                        all_cuts.into_iter().next().unwrap()
                    }
                }
            }
        }
    };

    // 2. 将每个音节依次对齐到含 `'` 的原始输入串：任何 `'` 绝不能落在音节内部
    let bytes = input.as_bytes();
    let n = bytes.len();
    let mut pos = 0usize;
    let mut aligned: Vec<(usize, usize, &str)> = Vec::with_capacity(syls.len());
    for syl in &syls {
        while pos < n && bytes[pos] == b'\'' {
            pos += 1;
        }
        let t9 = t9_code_of_pinyin(syl);
        let end = pos + t9.len();
        if end > n || bytes[pos..end].contains(&b'\'') || &input[pos..end] != t9.as_str() {
            return None;
        }
        aligned.push((pos, end, syl.as_str()));
        pos = end;
    }
    while pos < n && bytes[pos] == b'\'' {
        pos += 1;
    }
    if pos != n {
        return None;
    }

    // 3. 校验所有已锁定音节与声母前缀锁
    for (&ls, &(le, ref lock_syl)) in locked_syllables {
        let lock_end = le.min(n);
        if lock_end <= ls {
            continue;
        }
        let canon_lock = canonical_syllable(lock_syl);
        if is_t9_initial_prefix_lock(canon_lock) {
            let matched = aligned.iter().any(|&(s, e, syl)| {
                s == ls && e >= lock_end && syl.starts_with(canon_lock)
            });
            if !matched {
                return None;
            }
        } else {
            let matched = aligned.iter().any(|&(s, e, syl)| {
                s == ls && e == lock_end && syl == canon_lock
            });
            if !matched {
                return None;
            }
        }
    }

    Some(syls.join("'"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppScene, ImeCoreEngine};
    use ime_lexicon::CompiledLexicon;
    use std::path::PathBuf;

    fn load_test_lexicon() -> CompiledLexicon {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let ios_lex = root.join("platforms/ios/Resources/merged_lexicon.bin");
        if ios_lex.exists() {
            CompiledLexicon::load_mmap(&ios_lex).unwrap()
        } else {
            CompiledLexicon::load_or_build_default(root).unwrap()
        }
    }

    #[test]
    fn test_t9_tables_and_decoding_core_cases() {
        assert_eq!(exact_syllables_for_digits("64"), &["mi", "ni"]);
        assert_eq!(exact_syllables_for_digits("426"), &["gan", "gao", "han", "hao"]);
        assert_eq!(exact_syllables_for_digits("94664"), &["xiong", "zhong"]);
        assert!(exact_syllables_for_digits("58").contains(&"lv"));
        assert!(exact_syllables_for_digits("68").contains(&"nv"));
        assert!(prefix_syllables_for_digits("9466").contains(&"zhong"));
        assert_eq!(t9_code_of_pinyin("ni'hao"), "64426");

        let engine = ImeCoreEngine::new(load_test_lexicon());
        let empty_pins = HashMap::new();
        let empty_locks = HashMap::new();

        // 1) 标准双字/多字词与长句
        for (digits, expected) in [
            ("64426", "你好"),
            ("94664486", "中国"),
            ("96636", "我们"),
            ("5468426", "今天"),
            ("965468426436524946", "我今天很开心"),
            ("96636646484267852634269464", "我们明天去看电影"),
        ] {
            let out = engine.decode_t9_with_pins(digits, AppScene::General, "", &empty_pins, &empty_locks);
            assert!(!out.candidates.is_empty(), "{digits} 无候选");
            assert_eq!(out.candidates[0].text, expected, "digits={digits}");
            // 预编辑音节必须是可读拼音，不能退化成数字
            assert!(
                out.candidates[0]
                    .syllable_spans
                    .iter()
                    .all(|sp| sp.code_key.bytes().all(|b| b.is_ascii_alphabetic())),
                "digits={digits} spans={:?}",
                out.candidates[0].syllable_spans
            );
        }
        // 高歧义 23 键长句（q/s 同在 7 键，`xiangqu` vs `xiangsu`）：完整候选池（含 `[整句备选]`）应包含「我今天想去游泳」供 AI 优选
        let swim = engine.decode_t9_with_pins(
            "96546842694264789689664",
            AppScene::General,
            "",
            &empty_pins,
            &empty_locks,
        );
        let full_cands: Vec<&str> = swim
            .candidates
            .iter()
            .filter(|c| c.consumed_len == "96546842694264789689664".len())
            .map(|c| c.text.as_str())
            .collect();
        assert!(
            full_cands.contains(&"我今天想去游泳"),
            "swim full_cands={full_cands:?}"
        );

        // 2) T9 简拼（如 976 = wsm -> 为什么）
        let wsm = engine.decode_t9_with_pins("976", AppScene::General, "", &empty_pins, &empty_locks);
        assert!(
            wsm.candidates.iter().take(5).any(|c| c.text == "为什么"),
            "976 top={:?}",
            wsm.candidates.iter().take(5).map(|c| &c.text).collect::<Vec<_>>()
        );

        // 3) 句尾未完前缀（9466 -> zhong 前缀「中」）
        let pref = engine.decode_t9_with_pins("9466", AppScene::General, "", &empty_pins, &empty_locks);
        assert!(
            pref.candidates.iter().take(10).any(|c| c.text == "中"),
            "9466 top={:?}",
            pref.candidates.iter().take(10).map(|c| &c.text).collect::<Vec<_>>()
        );

        // 4) 音节筛选栏锁定（64426 锁定 0..2="mi" 后，首选不能再以「你」开头，筛选栏推进到 426）
        let mut locks = HashMap::new();
        locks.insert(0usize, (2usize, "mi".to_string()));
        let locked = engine.decode_t9_with_pins("64426", AppScene::General, "", &empty_pins, &locks);
        assert!(
            !locked.candidates[0].text.starts_with('你'),
            "锁定 mi 后不应出你: {}",
            locked.candidates[0].text
        );
        let syls_at_2 = engine.t9_candidate_syllables("64426", 2, None, &locks);
        assert!(syls_at_2.iter().any(|s| s.syllable == "hao"));
        assert!(syls_at_2.iter().any(|s| s.syllable == "gao"));

        // 5) 空闲态 Bigram 下一词联想
        let idle_empty = engine.predict_next_words("", 16);
        assert_eq!(idle_empty.len(), 16);
        assert_eq!(idle_empty[0], "我");

        let after_today = engine.predict_next_words("今天", 16);
        assert_eq!(after_today.len(), 16);
        // 完整词库含 100 万 Bigram 时，「今天」后应联想出与“今天”相关的常见续写词而非全盘退回起手词
        if engine.lexicon.bigram_count() > 0 {
            assert_ne!(after_today[0], "我", "今天后的联想不应退回空白起手词: {after_today:?}");
        }
    }

    #[test]
    fn test_t9_audit_diagnostics_and_regressions() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let full_lex = load_test_lexicon();
        let fallback_path = root.join("platforms/ios/Resources/fallback_lexicon.bin");

        // 1) P1 · 01：在完整词库与基础词库上遍历 2-9 全部单键侧栏选项，确认 0 个会退化上屏数字
        let lexicons: Vec<(&str, CompiledLexicon)> = if fallback_path.exists() {
            vec![
                ("full", load_test_lexicon()),
                ("fallback", CompiledLexicon::load_mmap(&fallback_path).unwrap()),
            ]
        } else {
            vec![("full", load_test_lexicon())]
        };
        for (name, lex) in &lexicons {
            let eng = ImeCoreEngine::new(CompiledLexicon::from_bytes(lex.as_bytes().to_vec()).unwrap());
            let empty_pins = HashMap::new();
            let empty_locks = HashMap::new();
            for d in '2'..='9' {
                let ds = d.to_string();
                let opts = eng.t9_candidate_syllables(&ds, 0, None, &empty_locks);
                assert!(!opts.is_empty(), "{name}: digit {d} has no rail options");
                for opt in &opts {
                    let mut lock = HashMap::new();
                    lock.insert(opt.start, (opt.end, opt.syllable.clone()));
                    let out = eng.decode_t9_with_pins(&ds, AppScene::General, "", &empty_pins, &lock);
                    assert!(
                        !out.candidates.is_empty(),
                        "{name}: digit {d} lock {} produced empty candidates",
                        opt.syllable
                    );
                    let top = &out.candidates[0].text;
                    assert!(
                        !top.bytes().any(|b| b.is_ascii_digit()),
                        "{name}: digit {d} lock {} fell back to digit: {top}",
                        opt.syllable
                    );
                }
            }
            // 9 -> w -> 6 -> 我；6 -> n -> 4 -> 426 -> 你好；976 -> w -> 为什么
            let mut lock_w = HashMap::new();
            lock_w.insert(0usize, (1usize, "w".to_string()));
            let wo = eng.decode_t9_with_pins("96", AppScene::General, "", &empty_pins, &lock_w);
            assert_eq!(wo.candidates[0].text, "我", "{name}: 9->w->6 top={:?}", wo.candidates[0]);
            let wsm = eng.decode_t9_with_pins("976", AppScene::General, "", &empty_pins, &lock_w);
            assert!(
                wsm.candidates.iter().take(3).any(|c| c.text == "为什么"),
                "{name}: 976->w top={:?}",
                wsm.candidates.iter().take(5).map(|c| &c.text).collect::<Vec<_>>()
            );
            let mut lock_n = HashMap::new();
            lock_n.insert(0usize, (1usize, "n".to_string()));
            let nh = eng.decode_t9_with_pins("64426", AppScene::General, "", &empty_pins, &lock_n);
            assert_eq!(nh.candidates[0].text, "你好", "{name}: 6->n->4426 top={:?}", nh.candidates[0]);
        }

        // 2) P2 · 05：个人词库不越过显式分词符 `'`，但在正确分词及兼容锁定时仍正常召回
        let mut eng = ImeCoreEngine::new(full_lex);
        eng.user_dict.record_commit("nihao", "你好", None);
        eng.user_dict.record_commit("wuzengji", "武增吉", None);
        let empty_pins = HashMap::new();
        let empty_locks = HashMap::new();
        let split_bad = eng.decode_t9_with_pins("64'4'26", AppScene::General, "", &empty_pins, &empty_locks);
        assert_ne!(split_bad.candidates[0].text, "你好", "个人词库不能越过显式分词 64'4'26");
        let split_ok = eng.decode_t9_with_pins("64'426", AppScene::General, "", &empty_pins, &empty_locks);
        assert_eq!(split_ok.candidates[0].text, "你好");
        let mut lock_wu = HashMap::new();
        lock_wu.insert(0usize, (2usize, "wu".to_string()));
        let custom_locked = eng.decode_t9_with_pins("98936454", AppScene::General, "", &empty_pins, &lock_wu);
        assert_eq!(custom_locked.candidates[0].text, "武增吉", "兼容音节锁不应关闭个人词库整词召回");

        // 3) P2 · 06：全量 bigram_followers 与主动联想内容质量回归
        for ctx in ["你", "我", "是", "的", "今天", "我们"] {
            let preds = eng.predict_next_words(ctx, 12);
            assert_eq!(preds.len(), 12);
            for bad in ["丫", "丫的", "侬", "他妈", "他妈的", "妹", "全家", "死定"] {
                assert!(!preds.iter().any(|w| w == bad), "主动联想不应推粗俗词 {bad} for {ctx}: {preds:?}");
            }
        }
        // 验证「的」「是」「我」「你」的 bigram_followers 与全量扫描完全一致（无 512 截断）
        for prev in ["的", "是", "我", "你"] {
            let fast = eng.lexicon.bigram_followers(prev, 32);
            let prefix = format!("{prev}\t");
            let mut full: Vec<(&str, f32)> = eng
                .lexicon
                .bigram_entries()
                .filter_map(|(k, b)| k.strip_prefix(&prefix).filter(|w| !w.is_empty()).map(|w| (w, b)))
                .collect();
            full.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
            full.truncate(32);
            assert_eq!(fast, full, "bigram_followers({prev}) 必须与全量排序逐条一致");
        }

        // 4) P2 · 07：关键短语与长句候选召回回归（拿票/拿包/没票/这单/那单/西安天气/我编译以后/回家晚了/已经修改并编译好了）
        let probes = [
            ("943326", "这单"),
            ("62326", "那单"),
            ("627426", "拿票"),
            ("62226", "拿包"),
            ("6347426", "没票"),
            ("9426842674", "西安天气"),
            ("9624269494468", "我编译以后"),
            ("48454292653", "回家晚了"),
            ("945464948424246424269442653", "已经修改并编译好了"),
        ];
        for (digits, target) in probes {
            let out = eng.decode_t9_with_pins(digits, AppScene::General, "", &empty_pins, &empty_locks);
            assert!(
                out.candidates.iter().any(|c| c.text == target),
                "T9 {digits} 应包含目标候选 {target}, top10={:?}",
                out.candidates.iter().take(10).map(|c| &c.text).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn test_t9_exhaustive_412_syllables_and_512_three_key_taps() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let fallback_path = root.join("platforms/ios/Resources/fallback_lexicon.bin");
        let lexicons: Vec<(&str, CompiledLexicon)> = if fallback_path.exists() {
            vec![
                ("full", load_test_lexicon()),
                ("fallback", CompiledLexicon::load_mmap(&fallback_path).unwrap()),
            ]
        } else {
            vec![("full", load_test_lexicon())]
        };

        let empty_pins = HashMap::new();
        let empty_locks = HashMap::new();

        for (name, lex) in &lexicons {
            let eng = ImeCoreEngine::new(CompiledLexicon::from_bytes(lex.as_bytes().to_vec()).unwrap());

            // A) 412 音节穷举：每个音节转 T9 后，侧栏给出的任意可锁定项锁完解码都绝不出 ASCII 数字
            for &syl in VALID_PINYIN_SYLLABLES {
                let digits = t9_code_of_pinyin(syl);
                let opts = eng.t9_candidate_syllables(&digits, 0, None, &empty_locks);
                for opt in &opts {
                    let mut lock = HashMap::new();
                    lock.insert(opt.start, (opt.end, opt.syllable.clone()));
                    let out = eng.decode_t9_with_pins(&digits, AppScene::General, "", &empty_pins, &lock);
                    assert!(
                        !out.candidates.is_empty(),
                        "{name}: syl={syl} digits={digits} lock={} produced empty candidates",
                        opt.syllable
                    );
                    let top = &out.candidates[0].text;
                    assert!(
                        !top.bytes().any(|b| b.is_ascii_digit()),
                        "{name}: syl={syl} digits={digits} lock={} emitted digits: {top}",
                        opt.syllable
                    );
                }
            }

            // A 专项：686 侧栏绝不提供无字完整音节 nun；句中 64(ni)+686 焦点 2 也不提供 nun
            let rail_686 = eng.t9_candidate_syllables("686", 0, None, &empty_locks);
            assert!(
                !rail_686.iter().any(|o| o.syllable == "nun"),
                "{name}: 686 rail must not offer nun: {rail_686:?}"
            );
            let mut lock_ni = HashMap::new();
            lock_ni.insert(0usize, (2usize, "ni".to_string()));
            let rail_mid_686 = eng.t9_candidate_syllables("64686", 2, None, &lock_ni);
            assert!(
                !rail_mid_686.iter().any(|o| o.syllable == "nun"),
                "{name}: 64686@2 rail must not offer nun: {rail_mid_686:?}"
            );

            // A 专项（fallback_lexicon）：AOSP 基础词表不含 rua，单独输入 782 不得提供无字音节 rua；
            // 若该基础词库已归一 lue/nue -> lve/nve，则 583/683 锁 lve/nve 正常解出「略/虐」且绝不出数字；
            // 若尚未归一（旧版 bin），则 583/683 不应把空音节 lve/nve 放到侧栏供锁定。
            if *name == "fallback" {
                let rail_rua = eng.t9_candidate_syllables("782", 0, None, &empty_locks);
                assert!(
                    !rail_rua.iter().any(|o| o.syllable == "rua"),
                    "fallback 782 must not offer standalone rua: {rail_rua:?}"
                );
                for (digits, syl, expect_char) in [("583", "lve", "略"), ("683", "nve", "虐")] {
                    let rail = eng.t9_candidate_syllables(digits, 0, None, &empty_locks);
                    if !lex.syllable_trie().exact_lookup(syl).is_empty() {
                        assert!(
                            rail.iter().any(|o| o.syllable == syl),
                            "fallback {digits} with normalized {syl} should offer {syl}: {rail:?}"
                        );
                        let mut lock = HashMap::new();
                        lock.insert(0usize, (3usize, syl.to_string()));
                        let dec = eng.decode_t9_with_pins(digits, AppScene::General, "", &empty_pins, &lock);
                        assert_eq!(dec.candidates[0].text, expect_char);
                    } else {
                        assert!(
                            !rail.iter().any(|o| o.syllable == syl),
                            "fallback {digits} without {syl} entries must not offer {syl}: {rail:?}"
                        );
                    }
                }
            }

            // B) 512 组三键组合（2..=9）^3 穷举：
            // 凡首选为 3 字且含 3 个单键简拼 span 的，点选中间第 2 键：
            // 1) 候选列表中绝无任何纯数字 / 含数字候选（无 [英文大写]）；
            // 2) 必有等宽（1 键）汉字可替换；
            // 3) 侧栏以该单键声母（含原声母）为先。
            let mut checked_three_abbrev = 0usize;
            for d0 in '2'..='9' {
                for d1 in '2'..='9' {
                    for d2 in '2'..='9' {
                        let digits = format!("{d0}{d1}{d2}");
                        let dec = eng.decode_t9_with_pins(&digits, AppScene::General, "", &empty_pins, &empty_locks);
                        let Some(top) = dec.candidates.first() else {
                            continue;
                        };
                        if top.text.chars().count() != 3
                            || !top.text.chars().all(is_cjk_char)
                            || top.syllable_spans.len() != 3
                            || !top.syllable_spans.iter().all(|sp| sp.end == sp.start + 1)
                        {
                            continue;
                        }
                        checked_three_abbrev += 1;
                        let mid = &top.syllable_spans[1];
                        let prev = top.syllable_spans[0].text.as_str();
                        let alts = eng.query_t9_segment_alternatives_with_context_and_hint(
                            &digits,
                            mid.start,
                            mid.end,
                            Some(prev),
                            None,
                            &empty_locks,
                            Some((mid.text.as_str(), mid.code_key.as_str())),
                        );
                        assert!(
                            alts.iter().all(|c| !c.text.bytes().any(|b| b.is_ascii_digit())),
                            "{name}: {digits} ({}) mid tap emitted digits: {:?}",
                            top.text,
                            alts.iter().take(10).map(|c| (&c.text, &c.tag)).collect::<Vec<_>>()
                        );
                        assert!(
                            alts.iter().any(|c| c.consumed_len == 1 && !c.text.is_ascii()),
                            "{name}: {digits} ({}) mid tap has no same-width Hanzi replacement: {:?}",
                            top.text,
                            alts.iter().take(10).map(|c| (&c.text, c.consumed_len)).collect::<Vec<_>>()
                        );
                        let mid_rail = eng.t9_candidate_syllables(
                            &digits,
                            mid.start,
                            Some(mid.code_key.as_str()),
                            &empty_locks,
                        );
                        assert!(
                            mid_rail.iter().any(|o| o.syllable == mid.code_key && o.start == 1 && o.end == 2),
                            "{name}: {digits} ({}) mid rail missing {}: {:?}",
                            top.text,
                            mid.code_key,
                            mid_rail
                        );
                    }
                }
            }
            assert!(
                checked_three_abbrev >= 250,
                "{name}: expected >=250 3-key abbrev cases, got {checked_three_abbrev}"
            );
        }
    }

    #[test]
    fn test_phase1_phase2_t9_beam_and_phase4_next_word_overhaul() {
        let lex = load_test_lexicon();
        if lex.bigram_count() == 0 {
            return;
        }
        let eng = ImeCoreEngine::new(lex);
        let empty_pins = HashMap::new();
        let empty_locks = HashMap::new();

        // 1) T9 束坍缩与异构切分保底回归：关键改期/口语句进入 Top-8 打分池
        for (digits, target) in [
            ("924624424946649853", "外卖改中午了"),
            ("4264226424946854853", "航班改周六了"),
            ("6426744424942946853", "面试改下周了"),
            ("58243492545426", "快递咋寄件"),
        ] {
            let dec = eng.decode_t9_with_pins(digits, AppScene::General, "", &empty_pins, &empty_locks);
            let full_top8: Vec<&str> = dec
                .candidates
                .iter()
                .filter(|c| c.consumed_len == digits.len() && !c.tag.starts_with("[纠错"))
                .take(8)
                .map(|c| c.text.as_str())
                .collect();
            assert!(
                full_top8.contains(&target),
                "T9 {digits} expected {target} in top-8 scoring pool, got {full_top8:?}"
            );
        }

        // 2) 全拼容器语境 + `里吧` 召回（支持 `备忘录`/`备注`/`草稿箱` 等非硬编码容器词）
        for (ctx, pinyin, target) in [
            ("放到备忘录", "liba", "里吧"),
            ("写在备注", "liba", "里吧"),
            ("在草稿箱", "liba", "里吧"),
        ] {
            let dec = eng.decode(pinyin, AppScene::General, ctx);
            let top8: Vec<&str> = dec
                .candidates
                .iter()
                .filter(|c| c.consumed_len == pinyin.len())
                .take(8)
                .map(|c| c.text.as_str())
                .collect();
            assert!(
                top8.contains(&target),
                "ctx={ctx} pinyin={pinyin} expected {target} in top-8, got {top8:?}"
            );
        }

        // 3) 下一词联想 `...的` / `...了` / `...个` 穿透虚词回溯中心语，彻底告别全盘「显卡/好几/屁」
        let de_contexts = [
            "这篇论文的",
            "公民享有选举的",
            "对方发起了猛烈的",
            "老师傅有一手精湛的",
            "这件事对我有重大的",
            "我的",
            "你的",
        ];
        let mut unique_top1 = HashSet::new();
        for ctx in de_contexts {
            let preds = eng.predict_next_words(ctx, 24);
            assert_eq!(preds.len(), 24);
            assert_ne!(
                preds[0], "显卡",
                "ctx={ctx} 不应再退化为首项「显卡」: {:?}",
                &preds[..5]
            );
            unique_top1.insert(preds[0].clone());
        }
        assert!(
            unique_top1.len() >= 4,
            "不同「...的」语境应产生分化预测，而非同一清单: {unique_top1:?}"
        );
        let menglie = eng.predict_next_words("对方发起了猛烈的", 5);
        assert!(
            menglie.iter().any(|w| w == "攻势" || w == "攻击" || w == "抨击"),
            "猛烈的 -> {menglie:?}"
        );
        let fadong = eng.predict_next_words("敌人发动了", 5);
        assert!(
            fadong.iter().any(|w| w == "攻击" || w == "进攻" || w == "战争" || w == "袭击"),
            "敌人发动了 -> {fadong:?}"
        );

        // 4) 主动联想不雅/丧葬/排泄过滤（仅影响空闲推送，不影响主动拼写）
        for ctx in ["的", "了", "个", "做了一个", "两个", "我的", "吃"] {
            let preds = eng.predict_next_words(ctx, 24);
            for bad in ["屎", "尿", "屁", "人肉", "狗肉", "死讯", "尸体", "上坟", "自杀"] {
                assert!(
                    !preds.iter().any(|w| w == bad),
                    "主动联想 ctx={ctx} 不应出现「{bad}」: {preds:?}"
                );
            }
        }
        let typed_sixun = eng.decode("sixun", AppScene::General, "");
        assert!(
            typed_sixun.candidates.iter().any(|c| c.text == "死讯"),
            "正常拼音输入 sixun 不应受主动联想过滤影响"
        );
    }

    fn load_full_engine() -> Option<ImeCoreEngine> {
        let bin = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()?
            .parent()?
            .join("data/compiled/merged_lexicon.bin");
        if !bin.is_file() {
            return None;
        }
        let lex = CompiledLexicon::load_mmap(&bin).ok()?;
        Some(ImeCoreEngine::new(lex))
    }

    #[test]
    fn test_t9_neighbor_key_typo_tolerance_and_touch_hints() {
        let Some(eng) = load_full_engine() else {
            return;
        };
        let empty_pins = HashMap::new();
        let empty_locks = HashMap::new();
        let empty_anchors = HashMap::new();

        // 1) 无坐标时的盲错键自动容忍：把 `nihao(64426)` 末键 `6` 误按为下方正交邻键 `9` (`64429`)，
        //    因 `64429` 无法切分为合法拼音，自动邻键容错应捞回「你好」
        let blind_typo = eng.decode_t9_with_pins_and_anchors(
            "64429",
            AppScene::General,
            "",
            &empty_pins,
            &empty_locks,
            &empty_anchors,
        );
        assert!(
            blind_typo.candidates.iter().take(5).any(|c| c.text == "你好"),
            "T9 盲错键 64429 应容错捞回「你好」，实际: {:?}",
            blind_typo.candidates.iter().take(8).map(|c| (&c.text, &c.tag)).collect::<Vec<_>>()
        );

        // 2) 合法输入带手指边缘落点提示：本来想按 `nihao(64426)`，但末键误按 `5` (`64425`，本身也可切分为 `ni+ha+j/k/l` 等)
        //    当手指落点提示位置 4 偏向邻键 `6` 时，候选前排应捞回「你好」
        let mut hints = HashMap::new();
        hints.insert(4usize, (b'6', 1.35f32));
        let hinted = eng.decode_t9_with_pins_anchors_and_touches(
            "64425",
            AppScene::General,
            "",
            &empty_pins,
            &empty_locks,
            &empty_anchors,
            &hints,
        );
        assert!(
            hinted.candidates.iter().take(5).any(|c| c.text == "你好"),
            "T9 落点提示 64425(pos4->6) 应捞回「你好」，实际: {:?}",
            hinted.candidates.iter().take(8).map(|c| (&c.text, &c.tag)).collect::<Vec<_>>()
        );

        // 3) 干净合法的 T9 输入（无落点提示）零误触发纠错
        let clean = eng.decode_t9_with_pins_and_anchors(
            "64426",
            AppScene::General,
            "",
            &empty_pins,
            &empty_locks,
            &empty_anchors,
        );
        assert_eq!(clean.candidates[0].text, "你好");
        assert!(!clean.candidates[0].tag.starts_with("[纠错"));
    }

    #[test]
    fn test_trigram_real_probability_next_word_prediction_and_user_priority() {
        let Some(mut eng) = load_full_engine() else {
            return;
        };
        let lm_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("data/compiled/trigram_lm.bin");
        if !lm_path.is_file() {
            return;
        }
        let lm = ime_lexicon::TrigramLm::load_mmap(&lm_path).expect("load trigram_lm.bin");
        eng.set_trigram_lm(Some(lm));

        // 1) 三元真实概率预测应保持非空、干净无不雅词、且前 5 位不全部被单字虚词占满
        let preds = eng.predict_next_words("今天天气", 8);
        assert_eq!(preds.len(), 8);
        let top5_func = preds
            .iter()
            .take(5)
            .filter(|w| is_high_freq_single_function_word(w))
            .count();
        assert!(top5_func <= 2, "前 5 位纯单字虚词应 ≤ 2，实际: {:?}", &preds[..5]);

        // 2) 个人历史搭配优先于三元通用概率
        eng.learn_bigram("今天天气", "真舒坦");
        let after_learn = eng.predict_next_words("今天天气", 8);
        assert_eq!(after_learn[0], "真舒坦", "个人搭配应优先排在首位: {after_learn:?}");
    }

    #[test]
    fn test_t9_unfinished_tail_avoids_blind_typo_jump_and_pinned_prefix_keeps_trigram() {
        // 3.3：半截音节识别（64429 末尾 9 是 w/x/y/z 开头，故仅温和加罚 +1.0 仍允许纠错到「你好」；644299 末尾 99 无合法前缀）
        assert!(last_syllable_may_be_unfinished("7487833548484926782")); // shurudejiuhuiwanqu -> 末尾未完
        assert!(last_syllable_may_be_unfinished("6442")); // niha -> 末尾 ha 可继续打 hao/han
        assert!(last_syllable_may_be_unfinished("64429")); // 6442(ni'ha) + 9(w/x/y/z)
        assert!(!last_syllable_may_be_unfinished("644299")); // 末尾 99 无法接续任何音节前缀

        let Some(mut eng) = load_full_engine() else {
            return;
        };
        let lm_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("data/compiled/trigram_lm.bin");
        if !lm_path.is_file() {
            return;
        }
        let lm = ime_lexicon::TrigramLm::load_mmap(&lm_path).expect("load trigram_lm.bin");
        eng.set_trigram_lm(Some(lm));

        // 3.5：选定前缀词（pinned_segments）后，剩余拼音仍应继续走三元语言模型，并保持精确音节跨度
        let mut pins: HashMap<usize, (usize, String)> = HashMap::new();
        pins.insert(0, (8, "我们要".to_string()));
        let res = eng.decode_with_pins(
            "womenyaoqutianjin",
            AppScene::General,
            "",
            &pins,
        );
        assert!(
            !res.candidates.is_empty() && res.candidates[0].text.starts_with("我们要"),
            "前缀锁定后候选应保留已选前缀: {:?}",
            res.candidates.iter().take(5).map(|c| &c.text).collect::<Vec<_>>()
        );
        assert_eq!(res.candidates[0].consumed_len, "womenyaoqutianjin".len());
        assert_eq!(res.candidates[0].segment_spans[0].start, 0);
        assert_eq!(res.candidates[0].segment_spans[0].end, 8);
        assert_eq!(res.candidates[0].segment_spans[0].text, "我们要");
        assert!(
            res.candidates[0].segment_spans.last().is_some_and(|s| s.end == "womenyaoqutianjin".len()),
            "后缀 segment_spans 必须准确偏移到输入末尾: {:?}",
            res.candidates[0].segment_spans
        );
    }
}

