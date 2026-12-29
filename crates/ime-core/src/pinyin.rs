//! `pinyin`: 汉语拼音全拼/简拼/模糊音/双拼切分器与 26×26 音系学合法性位图探测器

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// 标准现代汉语无调音节全表（涵盖《汉语拼音方案》全部 410+ 合法音节，使用 `v` 代表 `ü`）
pub const VALID_PINYIN_SYLLABLES: &[&str] = &[
    "a", "ai", "an", "ang", "ao",
    "ba", "bai", "ban", "bang", "bao", "bei", "ben", "beng", "bi", "bian", "biao", "bie", "bin", "bing", "bo", "bu",
    "ca", "cai", "can", "cang", "cao", "ce", "cen", "ceng", "cha", "chai", "chan", "chang", "chao", "che", "chen", "cheng", "chi", "chong", "chou", "chu", "chua", "chuai", "chuan", "chuang", "chui", "chun", "chuo", "ci", "cong", "cou", "cu", "cuan", "cui", "cun", "cuo",
    "da", "dai", "dan", "dang", "dao", "de", "dei", "den", "deng", "di", "dia", "dian", "diao", "die", "ding", "diu", "dong", "dou", "du", "duan", "dui", "dun", "duo",
    "e", "ei", "en", "eng", "er",
    "fa", "fan", "fang", "fei", "fen", "feng", "fo", "fou", "fu",
    "ga", "gai", "gan", "gang", "gao", "ge", "gei", "gen", "geng", "gong", "gou", "gu", "gua", "guai", "guan", "guang", "gui", "gun", "guo",
    "ha", "hai", "han", "hang", "hao", "he", "hei", "hen", "heng", "hong", "hou", "hu", "hua", "huai", "huan", "huang", "hui", "hun", "huo",
    "ji", "jia", "jian", "jiang", "jiao", "jie", "jin", "jing", "jiong", "jiu", "ju", "juan", "jue", "jun",
    "ka", "kai", "kan", "kang", "kao", "ke", "kei", "ken", "keng", "kong", "kou", "ku", "kua", "kuai", "kuan", "kuang", "kui", "kun", "kuo",
    "la", "lai", "lan", "lang", "lao", "le", "lei", "leng", "li", "lia", "lian", "liang", "liao", "lie", "lin", "ling", "liu", "lo", "long", "lou", "lu", "luan", "lun", "luo", "lv", "lve",
    "ma", "mai", "man", "mang", "mao", "me", "mei", "men", "meng", "mi", "mian", "miao", "mie", "min", "ming", "miu", "mo", "mou", "mu",
    "na", "nai", "nan", "nang", "nao", "ne", "nei", "nen", "neng", "ni", "nian", "niang", "niao", "nie", "nin", "ning", "niu", "nong", "nou", "nu", "nuan", "nun", "nuo", "nv", "nve",
    "o", "ou",
    "pa", "pai", "pan", "pang", "pao", "pei", "pen", "peng", "pi", "pian", "piao", "pie", "pin", "ping", "po", "pou", "pu",
    "qi", "qia", "qian", "qiang", "qiao", "qie", "qin", "qing", "qiong", "qiu", "qu", "quan", "que", "qun",
    "ran", "rang", "rao", "re", "ren", "reng", "ri", "rong", "rou", "ru", "rua", "ruan", "rui", "run", "ruo",
    "sa", "sai", "san", "sang", "sao", "se", "sen", "seng", "sha", "shai", "shan", "shang", "shao", "she", "shei", "shen", "sheng", "shi", "shou", "shu", "shua", "shuai", "shuan", "shuang", "shui", "shun", "shuo", "si", "song", "sou", "su", "suan", "sui", "sun", "suo",
    "ta", "tai", "tan", "tang", "tao", "te", "tei", "teng", "ti", "tian", "tiao", "tie", "ting", "tong", "tou", "tu", "tuan", "tui", "tun", "tuo",
    "wa", "wai", "wan", "wang", "wei", "wen", "weng", "wo", "wu",
    "xi", "xia", "xian", "xiang", "xiao", "xie", "xin", "xing", "xiong", "xiu", "xu", "xuan", "xue", "xun",
    "ya", "yan", "yang", "yao", "ye", "yi", "yin", "ying", "yo", "yong", "you", "yu", "yuan", "yue", "yun",
    "za", "zai", "zan", "zang", "zao", "ze", "zei", "zen", "zeng", "zha", "zhai", "zhan", "zhang", "zhao", "zhe", "zhei", "zhen", "zheng", "zhi", "zhong", "zhou", "zhu", "zhua", "zhuai", "zhuan", "zhuang", "zhui", "zhun", "zhuo", "zi", "zong", "zou", "zu", "zuan", "zui", "zun", "zuo",
];

fn syllable_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| VALID_PINYIN_SYLLABLES.iter().copied().collect())
}

#[inline]
pub fn is_valid_syllable(s: &str) -> bool {
    syllable_set().contains(s)
}

/// 判断小写字母串是否为单个合法完整拼音音节（含常用零代价等价写法 `lue`/`nue` -> `lve`/`nve`）
#[inline]
pub fn is_valid_or_alias_syllable(s: &str) -> bool {
    is_valid_syllable(s) || matches!(s, "lue" | "nue")
}

/// 将零代价等价拼写别名（`lue`/`nue`）归一为词库标准音节键（`lve`/`nve`）
#[inline]
pub fn canonical_syllable(s: &str) -> &str {
    match s {
        "lue" => "lve",
        "nue" => "nve",
        _ => s,
    }
}

/// 判断输入子串 `raw_slice`（不含显式隔音符 `'`）本身是否构成单个合法完整拼音音节。
/// 当多音节词条覆盖该区间却未输入 `'`（如 `jie -> ji'e`、`yue -> yu'e`、`tuan -> tu'an`）时，
/// 属于无隔音符强拆合法单音节，在解码与候选分层时不应压倒原样单音节汉字。
#[inline]
pub fn is_unapostrophed_single_syllable(raw_slice: &str) -> bool {
    !raw_slice.is_empty()
        && !raw_slice.contains('\'')
        && raw_slice.bytes().all(|b| b.is_ascii_lowercase())
        && is_valid_or_alias_syllable(raw_slice)
}

/// 判断小写字母串 `s` 是否能完全切分为 1 个或多个标准完整拼音音节（不含单辅音声母简拼）。
///
/// 例如 `"zaya"`（`za + ya`）、`"gonghu"`（`gong + hu`）、`"jiewa"`（`jie + wa`）返回 `true`；
/// `"wzj"`、`"jsj"`、`"xiongh"` 返回 `false`。用于区分真正的多音节全拼输入与纯简拼/未完前缀输入。
pub fn can_segment_as_clean_full_syllables(s: &str) -> bool {
    fn dfs(rem: &str, depth: usize) -> bool {
        if rem.is_empty() {
            return depth > 0;
        }
        if depth >= 16 {
            return false;
        }
        let lead = rem.bytes().take_while(|&b| b == b'\'').count();
        let clean = &rem[lead..];
        if clean.is_empty() {
            return depth > 0;
        }
        if !clean.as_bytes()[0].is_ascii_lowercase() {
            return false;
        }
        let max_len = clean.len().min(6);
        for len in (2..=max_len).rev() {
            if let Some(prefix) = clean.get(..len) {
                if is_valid_or_alias_syllable(prefix) && dfs(&clean[len..], depth + 1) {
                    return true;
                }
            }
        }
        if matches!(clean.as_bytes()[0], b'a' | b'e' | b'o') && dfs(&clean[1..], depth + 1) {
            return true;
        }
        false
    }
    !s.is_empty() && dfs(s, 0)
}

/// 模糊音与拼写纠错配置（支持平翘舌、前后鼻音、鼻边音、f/h 模糊及常见按键顺序倒置纠错）
///
/// 代价设计原则：「正确输入永远优先」。
/// 每做一次声母或韵母替换就累加一次惩罚（如 `zeng -> zhen` 同时改了声母和韵母，惩罚为两次之和），
/// 只有当用户原样输入的拼音组不成高频词时，纠错候选才会浮到前面。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FuzzyPinyinConfig {
    pub z_zh: bool,
    pub c_ch: bool,
    pub s_sh: bool,
    /// 鼻边音 n/l（方言相关，主流输入法默认关闭）
    pub n_l: bool,
    /// 唇齿/舌根 f/h（方言相关，主流输入法默认关闭）
    pub f_h: bool,
    pub in_ing: bool,
    pub en_eng: bool,
    pub an_ang: bool,
    pub typo_correction: bool,
}

impl Default for FuzzyPinyinConfig {
    fn default() -> Self {
        Self {
            z_zh: true,
            c_ch: true,
            s_sh: true,
            n_l: false,
            f_h: false,
            in_ing: true,
            en_eng: true,
            an_ang: true,
            typo_correction: true,
        }
    }
}

/// 平翘舌 / 前后鼻音单次替换惩罚
const FUZZY_STEP_PENALTY: f32 = 1.6;
/// 方言类（n/l, f/h）单次替换惩罚
const DIALECT_STEP_PENALTY: f32 = 2.0;
/// 键盘手误（字母顺序倒置）纠错惩罚：原输入本身不是合法音节，不与正确输入竞争
const TYPO_PENALTY: f32 = 0.8;
/// QWERTY 邻键误触（原串非合法音节，同行左右邻键如 d↔f、s↔a、e↔r、i↔o、g↔h）基础惩罚
const ADJ_INVALID_HORIZ_PENALTY: f32 = 1.45;
/// QWERTY 邻键误触（原串非合法音节，相邻上下排邻键如 r↔f、e↔d、i↔k、h↔b）基础惩罚
const ADJ_INVALID_VERT_PENALTY: f32 = 1.75;
/// 2 字母非合法串邻键纠错（如 gr->ge、lr->le、wp->wo）附加惩罚，防止压过常见双字母声母简拼
const ADJ_INVALID_LEN2_EXTRA: f32 = 0.45;

/// 返回两个小写 ASCII 字母在 QWERTY（合并 iOS 居中排布与标准交错排布）上的物理邻键层级：
/// - `Some(0)`：同行左右紧邻（拇指横向误触，如 `d↔f`、`a↔s`、`e↔r`、`g↔h`、`i↔o`、`n↔m`）
/// - `Some(1)`：上下相邻排物理紧邻（欧氏距离 ≤ 1.15 键宽，如 `r↔f`、`e↔d`、`s↔z`、`h↔b`、`i↔k`）
/// - `None`：非邻键
pub fn qwerty_neighbor_tier(a: u8, b: u8) -> Option<u8> {
    if a == b || !a.is_ascii_lowercase() || !b.is_ascii_lowercase() {
        return None;
    }
    let idx = |ch: u8| -> Option<(usize, usize)> {
        const ROWS: [&[u8]; 3] = [b"qwertyuiop", b"asdfghjkl", b"zxcvbnm"];
        for (r, row) in ROWS.iter().enumerate() {
            if let Some(c) = row.iter().position(|&x| x == ch) {
                return Some((r, c));
            }
        }
        None
    };
    let (r1, c1) = idx(a)?;
    let (r2, c2) = idx(b)?;
    if r1 == r2 {
        return if c1.abs_diff(c2) == 1 { Some(0) } else { None };
    }
    if r1.abs_diff(r2) > 1 {
        return None;
    }
    // iOS 居中排布：Row0 = c+0.5, Row1 = c+1.0, Row2 = c+2.0
    // 桌面交错排布：Row0 = c+0.0, Row1 = c+0.5, Row2 = c+1.0
    let ios_x = |r: usize, c: usize| -> f32 {
        match r {
            0 => c as f32 + 0.5,
            1 => c as f32 + 1.0,
            _ => c as f32 + 2.0,
        }
    };
    let desk_x = |r: usize, c: usize| -> f32 {
        match r {
            0 => c as f32,
            1 => c as f32 + 0.5,
            _ => c as f32 + 1.0,
        }
    };
    let dy = (r1 as f32 - r2 as f32).abs();
    let dx_ios = ios_x(r1, c1) - ios_x(r2, c2);
    let dx_desk = desk_x(r1, c1) - desk_x(r2, c2);
    let min_dist_sq = (dx_ios * dx_ios + dy * dy).min(dx_desk * dx_desk + dy * dy);
    if min_dist_sq <= 1.33 {
        Some(1)
    } else {
        None
    }
}

/// 判断 `piece` 与合法音节 `target` 是否恰好等长且仅相差 1 个 QWERTY 物理邻键（用于音节对齐与预编辑拆分）
#[inline]
pub fn is_adjacent_key_match(piece: &str, target: &str) -> bool {
    let pb = piece.as_bytes();
    let tb = target.as_bytes();
    if pb.len() != tb.len() || pb.len() < 2 {
        return false;
    }
    let mut diff_pos: Option<usize> = None;
    for i in 0..pb.len() {
        if pb[i] != tb[i] {
            if diff_pos.is_some() {
                return false;
            }
            diff_pos = Some(i);
        }
    }
    match diff_pos {
        Some(i) => qwerty_neighbor_tier(pb[i], tb[i]).is_some(),
        None => false,
    }
}

fn invalid_adjacent_map() -> &'static HashMap<String, Vec<(&'static str, f32)>> {
    static MAP: OnceLock<HashMap<String, Vec<(&'static str, f32)>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map: HashMap<String, Vec<(&'static str, f32)>> = HashMap::with_capacity(4200);
        for &syl in VALID_PINYIN_SYLLABLES {
            if syl.len() < 2 {
                continue;
            }
            let bytes = syl.as_bytes();
            let len2_extra = if syl.len() == 2 {
                ADJ_INVALID_LEN2_EXTRA
            } else {
                0.0
            };
            for i in 0..bytes.len() {
                for cand_b in b'a'..=b'z' {
                    let Some(tier) = qwerty_neighbor_tier(bytes[i], cand_b) else {
                        continue;
                    };
                    let mut mutated = bytes.to_vec();
                    mutated[i] = cand_b;
                    let Ok(mut_str) = std::str::from_utf8(&mutated) else {
                        continue;
                    };
                    if is_valid_or_alias_syllable(mut_str) {
                        continue;
                    }
                    let penalty = if tier == 0 {
                        ADJ_INVALID_HORIZ_PENALTY
                    } else {
                        ADJ_INVALID_VERT_PENALTY
                    } + len2_extra;
                    let entry = map.entry(mut_str.to_string()).or_default();
                    if let Some(existing) = entry.iter_mut().find(|(s, _)| *s == syl) {
                        if penalty < existing.1 {
                            existing.1 = penalty;
                        }
                    } else {
                        entry.push((syl, penalty));
                    }
                }
            }
        }
        for list in map.values_mut() {
            list.sort_by(|a, b| {
                a.1.total_cmp(&b.1).then_with(|| a.0.cmp(b.0))
            });
            if list.len() > 4 {
                list.truncate(4);
            }
        }
        map
    })
}

fn valid_adjacent_horizontal_map() -> &'static HashMap<&'static str, Vec<&'static str>> {
    static MAP: OnceLock<HashMap<&'static str, Vec<&'static str>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let valid_set = syllable_set();
        let mut map: HashMap<&'static str, Vec<&'static str>> = HashMap::with_capacity(420);
        for &syl in VALID_PINYIN_SYLLABLES {
            if syl.len() < 2 {
                continue;
            }
            let bytes = syl.as_bytes();
            for i in 0..bytes.len() {
                for cand_b in b'a'..=b'z' {
                    if qwerty_neighbor_tier(bytes[i], cand_b) != Some(0) {
                        continue;
                    }
                    let mut mutated = bytes.to_vec();
                    mutated[i] = cand_b;
                    let Ok(mut_str) = std::str::from_utf8(&mutated) else {
                        continue;
                    };
                    if mut_str == syl {
                        continue;
                    }
                    if let Some(&static_mut) = valid_set.get(mut_str) {
                        let list = map.entry(static_mut).or_default();
                        if !list.contains(&syl) {
                            list.push(syl);
                        }
                    }
                }
            }
        }
        for list in map.values_mut() {
            list.sort_unstable();
        }
        map
    })
}

/// O(1) 查询「非合法拼音串」的 1 步 QWERTY 邻键合法音节候选（如 `"fuo"` -> `[("duo", 1.45), ...]`）
#[inline]
pub fn lookup_adjacent_invalid(sub: &str) -> &'static [(&'static str, f32)] {
    invalid_adjacent_map()
        .get(sub)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// O(1) 查询「合法音节」的同行横向 1 步 QWERTY 邻键合法音节候选（如 `"fou"` -> `["dou"]`、`"huan"` -> `["guan"]`）
#[inline]
pub fn lookup_adjacent_valid_horizontal(syl: &str) -> &'static [&'static str] {
    valid_adjacent_horizontal_map()
        .get(syl)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn strict_syllable_prefix_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        let mut set = HashSet::with_capacity(512);
        for &syl in VALID_PINYIN_SYLLABLES {
            for len in 1..syl.len() {
                set.insert(&syl[..len]);
            }
        }
        set
    })
}

/// 判断 `sub` 是否是某个标准合法拼音音节的严格真前缀（如 `zho` 之于 `zhong`、`fe` 之于 `feng`、`dua` 之于 `duan`），
/// 用于句尾保护：用户刚敲到一半尚未敲完韵母时，绝不将其当作邻键错拼强行改写。
#[inline]
pub fn is_strict_syllable_prefix(sub: &str) -> bool {
    strict_syllable_prefix_set().contains(sub)
}

#[inline]
pub(crate) fn is_pinyin_vowel(b: u8) -> bool {
    matches!(b, b'a' | b'e' | b'i' | b'o' | b'u' | b'v')
}

#[inline]
pub(crate) fn is_pinyin_initial_consonant(b: u8) -> bool {
    matches!(
        b,
        b'b' | b'p'
            | b'm'
            | b'f'
            | b'd'
            | b't'
            | b'n'
            | b'l'
            | b'g'
            | b'k'
            | b'h'
            | b'j'
            | b'q'
            | b'x'
            | b'z'
            | b'c'
            | b's'
            | b'r'
            | b'w'
            | b'y'
    )
}

/// 按汉语拼音音系规则将原始拼音串 `raw` 精确切分为 `k` 段，返回每段字节长度（支持隔音符 `'`）。
///
/// - `allow_fuzzy_or_abbrev = false`：仅允许完整合法音节（含零代价别名 `lue`/`nue` 及 `a`/`e`/`o`）；
/// - `allow_fuzzy_or_abbrev = true`：允许模糊音、顺序/邻键错拼、简拼声母及句尾未完音节前缀，但严守音系约束：
///   1. 绝不把 `i`/`u`/`v` 等非法起首字母拆作独立音节；
///   2. 绝不在无隔音符元音前强拆单声母或双字母翘舌声母（禁止将 `shen` 撕成 `sh + e + n` 或 `s + he + n`）；
///   3. 绝不把合法音节真前缀（如 `sh`/`zh`/`ch`/`zho`）误判为邻键错拼；
///   4. 末段（`k == 1`）必须是合法音节、合法音节前缀或模糊/错拼音节，绝不吞下任意长度非法残串。
pub fn split_pinyin_into_k_cuts(
    raw: &str,
    k: usize,
    allow_fuzzy_or_abbrev: bool,
) -> Option<Vec<usize>> {
    fn dfs(
        rem: &str,
        k: usize,
        allow_fuzzy_or_abbrev: bool,
        fuzzy: &FuzzyPinyinConfig,
        out_cuts: &mut Vec<usize>,
    ) -> bool {
        if k == 0 {
            return rem.is_empty();
        }
        if rem.len() < k || rem.len() > k * 7 {
            return false;
        }
        let lead_apos = rem.bytes().take_while(|&b| b == b'\'').count();
        let clean = &rem[lead_apos..];
        if clean.len() < k {
            return false;
        }
        if k == 1 {
            let trimmed = clean.trim_end_matches('\'');
            if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_lowercase()) {
                return false;
            }
            let ok = if !allow_fuzzy_or_abbrev {
                is_valid_or_alias_syllable(trimmed)
            } else {
                trimmed.len() <= 6
                    && (is_valid_or_alias_syllable(trimmed)
                        || is_strict_syllable_prefix(trimmed)
                        || (trimmed.len() >= 2
                            && (!fuzzy.expand_fuzzy(trimmed).is_empty()
                                || !lookup_adjacent_invalid(trimmed).is_empty())))
            };
            if ok {
                out_cuts.push(rem.len());
                return true;
            }
            return false;
        }
        let max_len = (clean.len() - (k - 1)).min(6);
        // 1) 优先匹配完整合法全拼音节（长音节优先）
        for len in (2..=max_len).rev() {
            let piece = &clean[..len];
            if piece.bytes().all(|b| b.is_ascii_lowercase()) && is_valid_or_alias_syllable(piece) {
                out_cuts.push(lead_apos + len);
                if dfs(&clean[len..], k - 1, allow_fuzzy_or_abbrev, fuzzy, out_cuts) {
                    return true;
                }
                out_cuts.pop();
            }
        }
        // 2) 单字母合法零声母音节（a / e / o）
        if matches!(clean.as_bytes()[0], b'a' | b'e' | b'o') {
            out_cuts.push(lead_apos + 1);
            if dfs(&clean[1..], k - 1, allow_fuzzy_or_abbrev, fuzzy, out_cuts) {
                return true;
            }
            out_cuts.pop();
        }
        // 3) 宽松模式：允许双字母声母简拼（仅非元音前）、模糊/错拼音节、以及单字母声母简拼（仅非元音前且不撕裂 zh/ch/sh+元音）
        if allow_fuzzy_or_abbrev {
            for len in (2..=max_len).rev() {
                let piece = &clean[..len];
                if !piece.bytes().all(|b| b.is_ascii_lowercase())
                    || is_valid_or_alias_syllable(piece)
                {
                    continue;
                }
                let rest = &clean[len..];
                let rest_starts_with_vowel =
                    rest.as_bytes().first().copied().is_some_and(is_pinyin_vowel);
                let allowed = if matches!(piece, "zh" | "ch" | "sh") {
                    !rest_starts_with_vowel
                } else if !fuzzy.expand_fuzzy(piece).is_empty() {
                    true
                } else if !is_strict_syllable_prefix(piece)
                    && !lookup_adjacent_invalid(piece).is_empty()
                {
                    len >= 3 || !rest_starts_with_vowel
                } else {
                    false
                };
                if allowed {
                    out_cuts.push(lead_apos + len);
                    if dfs(rest, k - 1, true, fuzzy, out_cuts) {
                        return true;
                    }
                    out_cuts.pop();
                }
            }
            let b0 = clean.as_bytes()[0];
            let rest = &clean[1..];
            let rest_starts_with_vowel =
                rest.as_bytes().first().copied().is_some_and(is_pinyin_vowel);
            let splits_retroflex_before_vowel = matches!(b0, b'z' | b'c' | b's')
                && rest.as_bytes().first() == Some(&b'h')
                && rest.as_bytes().get(1).copied().is_some_and(is_pinyin_vowel);
            if is_pinyin_initial_consonant(b0)
                && !rest_starts_with_vowel
                && !splits_retroflex_before_vowel
            {
                out_cuts.push(lead_apos + 1);
                if dfs(rest, k - 1, true, fuzzy, out_cuts) {
                    return true;
                }
                out_cuts.pop();
            }
        }
        false
    }

    if k == 0 || raw.is_empty() {
        return None;
    }
    let fuzzy = FuzzyPinyinConfig::default();
    let mut cuts = Vec::with_capacity(k);
    if dfs(raw, k, allow_fuzzy_or_abbrev, &fuzzy, &mut cuts) && cuts.len() == k {
        Some(cuts)
    } else {
        None
    }
}

impl FuzzyPinyinConfig {
    /// 生成给定合法或近似音节的所有模糊音与拼写纠错候选及额外代价
    pub fn expand_fuzzy(&self, syl: &str) -> Vec<(String, f32)> {
        let mut results: Vec<(String, f32)> = Vec::new();
        let push = |results: &mut Vec<(String, f32)>, v: String, cost: f32| {
            if !is_valid_syllable(&v) {
                return;
            }
            if let Some(existing) = results.iter_mut().find(|(x, _)| *x == v) {
                if cost < existing.1 {
                    existing.1 = cost;
                }
            } else {
                results.push((v, cost));
            }
        };

        // 0. 原样输入（零代价）+ 等价拼写别名（`lue/nue` 是 `lve/nve` 的常见合法写法，零代价）
        push(&mut results, syl.to_string(), 0.0);
        for (alias, canon) in [("lue", "lve"), ("nue", "nve")] {
            if syl == alias {
                push(&mut results, canon.to_string(), 0.0);
            }
        }

        // 1. 键盘手误 / 韵母字母顺序倒置纠错
        let mut seeds: Vec<(String, f32)> = vec![(syl.to_string(), 0.0)];
        if self.typo_correction && syl.len() >= 2 && !is_valid_syllable(syl) {
            const TYPO_SUFFIXES: &[(&str, &str)] = &[
                ("ign", "ing"),
                ("agn", "ang"),
                ("egn", "eng"),
                ("ogn", "ong"),
                ("ain", "ian"),
                ("aun", "uan"),
                ("uei", "ui"),
                ("uen", "un"),
                ("iou", "iu"),
                ("ung", "ong"),
            ];
            for &(bad, good) in TYPO_SUFFIXES {
                if let Some(prefix) = syl.strip_suffix(bad) {
                    let fixed = format!("{prefix}{good}");
                    if is_valid_syllable(&fixed) {
                        push(&mut results, fixed.clone(), TYPO_PENALTY);
                        seeds.push((fixed, TYPO_PENALTY));
                    }
                }
            }
            // `jv/qv/xv/yv` -> `ju/qu/xu/yu`（仅限 j/q/x/y；`lv/nv` 本身就是正确写法，绝不能改成 `lu/nu`）
            if let Some(rest) = syl.strip_suffix('v') {
                if matches!(rest, "j" | "q" | "x" | "y") {
                    let fixed = format!("{rest}u");
                    push(&mut results, fixed.clone(), TYPO_PENALTY);
                    seeds.push((fixed, TYPO_PENALTY));
                }
            }
        }

        // 2. 声母模糊（平翘舌 + 可选的方言类），每次替换累加惩罚
        let mut after_initial: Vec<(String, f32)> = seeds.clone();
        for (seed, base) in &seeds {
            let mut add = |v: String, p: f32| after_initial.push((v, base + p));
            for (on, short, long) in [
                (self.z_zh, "z", "zh"),
                (self.c_ch, "c", "ch"),
                (self.s_sh, "s", "sh"),
            ] {
                if !on {
                    continue;
                }
                if let Some(rest) = seed.strip_prefix(long) {
                    add(format!("{short}{rest}"), FUZZY_STEP_PENALTY);
                } else if let Some(rest) = seed.strip_prefix(short) {
                    if !rest.starts_with('h') {
                        add(format!("{long}{rest}"), FUZZY_STEP_PENALTY);
                    }
                }
            }
            if self.n_l {
                if let Some(rest) = seed.strip_prefix('n') {
                    add(format!("l{rest}"), DIALECT_STEP_PENALTY);
                } else if let Some(rest) = seed.strip_prefix('l') {
                    add(format!("n{rest}"), DIALECT_STEP_PENALTY);
                }
            }
            if self.f_h {
                if let Some(rest) = seed.strip_prefix('f') {
                    add(format!("h{rest}"), DIALECT_STEP_PENALTY);
                } else if let Some(rest) = seed.strip_prefix('h') {
                    add(format!("f{rest}"), DIALECT_STEP_PENALTY);
                }
            }
        }

        // 3. 韵母模糊（前后鼻音），每次替换累加惩罚
        let mut all = after_initial.clone();
        for (item, base) in &after_initial {
            for (on, short, long) in [
                (self.in_ing, "in", "ing"),
                (self.en_eng, "en", "eng"),
                (self.an_ang, "an", "ang"),
            ] {
                if !on {
                    continue;
                }
                if let Some(prefix) = item.strip_suffix(long) {
                    all.push((format!("{prefix}{short}"), base + FUZZY_STEP_PENALTY));
                } else if let Some(prefix) = item.strip_suffix(short) {
                    all.push((format!("{prefix}{long}"), base + FUZZY_STEP_PENALTY));
                }
            }
        }

        for (v, cost) in all {
            if v != syl {
                push(&mut results, v, cost);
            }
        }
        results
    }
}

/// 双拼方案支持（键位表见 [`crate::shuangpin`]）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ShuangpinScheme {
    #[default]
    None,
    Xiaohe,
    Ziranma,
    MsPy,
    Sogou,
    Ziguang,
    Abc,
    Pyjj,
    Gb,
}

impl ShuangpinScheme {
    /// 全部双拼方案，顺序即设置界面里的顺序
    pub const ALL: [Self; 8] = [
        Self::Xiaohe,
        Self::Ziranma,
        Self::MsPy,
        Self::Sogou,
        Self::Ziguang,
        Self::Abc,
        Self::Pyjj,
        Self::Gb,
    ];

    /// 设置界面显示名
    pub fn label(self) -> &'static str {
        match self.scheme() {
            Some(s) => s.label,
            None => "全拼",
        }
    }

    /// 设置界面的一行说明
    pub fn note(self) -> &'static str {
        self.scheme().map_or("", |s| s.note)
    }

    /// 配置文件里保存的 id
    pub fn id(self) -> &'static str {
        self.scheme().map_or("none", |s| s.id)
    }

    /// 对应的键位表；`None` 表示全拼
    pub fn scheme(self) -> Option<&'static crate::shuangpin::Scheme> {
        match self {
            Self::None => None,
            other => Self::ALL
                .iter()
                .position(|s| *s == other)
                .and_then(|i| crate::shuangpin::SCHEMES.get(i).copied()),
        }
    }

    /// 从设置里保存的字符串还原方案（兼容旧配置里可能出现的别名）
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" | "" | "full" | "quanpin" | "全拼" => Self::None,
            "xiaohe" | "小鹤" | "小鹤双拼" => Self::Xiaohe,
            "ziranma" | "自然码" => Self::Ziranma,
            "mspy" | "微软" | "微软双拼" => Self::MsPy,
            "sogou" | "搜狗" | "搜狗双拼" => Self::Sogou,
            "ziguang" | "紫光" | "紫光双拼" => Self::Ziguang,
            "abc" | "智能abc" | "智能abc双拼" => Self::Abc,
            "pyjj" | "拼音加加" => Self::Pyjj,
            "gb" | "国标" | "国标双拼" | "standard" => Self::Gb,
            other => crate::shuangpin::scheme_by_id(other)
                .and_then(|sc| Self::ALL.iter().copied().find(|s| s.id() == sc.id))
                .unwrap_or(Self::None),
        }
    }

    /// 该方案是否把某个韵母放在分号键上（微软 / 搜狗 / 紫光的 `ing`）
    pub fn uses_semicolon(self) -> bool {
        self.scheme().is_some_and(|s| s.uses_semicolon())
    }

    /// 把双拼 2 键展开成所有可能的合法音节（一个键位可能对应多个韵母，也可能同时是零声母）
    pub fn decode_all(self, pair: &str) -> Vec<&'static str> {
        let Some(scheme) = self.scheme() else {
            return Vec::new();
        };
        let b = pair.as_bytes();
        if b.len() != 2 {
            return Vec::new();
        }
        if !(b[0].is_ascii_lowercase() && (b[1].is_ascii_lowercase() || b[1] == b';')) {
            return Vec::new();
        }
        scheme.decode(b[0], b[1])
    }

    /// 将双拼 2 字母键码展开为全拼音节（只取第一个解）
    pub fn decode_pair(self, pair: &str) -> Option<&'static str> {
        self.decode_all(pair).into_iter().next()
    }

    /// 单个按键对应的声母（用于句尾只敲了 1 键的未完音节补全）
    pub fn initial_for_key(self, key: u8) -> Option<&'static str> {
        let scheme = self.scheme()?;
        if key == scheme.zh {
            Some("zh")
        } else if key == scheme.ch {
            Some("ch")
        } else if key == scheme.sh {
            Some("sh")
        } else {
            match key {
                b'b' => Some("b"), b'p' => Some("p"), b'm' => Some("m"), b'f' => Some("f"),
                b'd' => Some("d"), b't' => Some("t"), b'n' => Some("n"), b'l' => Some("l"),
                b'g' => Some("g"), b'k' => Some("k"), b'h' => Some("h"), b'j' => Some("j"),
                b'q' => Some("q"), b'x' => Some("x"), b'r' => Some("r"), b'z' => Some("z"),
                b'c' => Some("c"), b's' => Some("s"), b'y' => Some("y"), b'w' => Some("w"),
                b'a' => Some("a"), b'e' => Some("e"), b'o' => Some("o"),
                _ => None,
            }
        }
    }

    /// 缓存指纹用的小整数（`None` 为 0，其余按 [`Self::ALL`] 的顺序从 1 起）
    pub fn fingerprint_index(self) -> u32 {
        match self {
            Self::None => 0,
            other => Self::ALL
                .iter()
                .position(|s| *s == other)
                .map_or(0, |pos| pos as u32 + 1),
        }
    }
}

/// 把一段双拼按键串（每个音节 2 键）解回全拼音节串（用 `'` 分隔）。
/// 奇数长度、含非法键或某个键对解不出音节时返回 `None`。
pub fn decode_shuangpin_key(input: &str, scheme: ShuangpinScheme) -> Option<String> {
    if scheme == ShuangpinScheme::None || input.is_empty() || input.len() % 2 != 0 {
        return None;
    }
    let bytes = input.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let pair = input.get(i..i + 2)?;
        let syl = scheme.decode_pair(pair)?;
        if !out.is_empty() {
            out.push('\'');
        }
        out.push_str(syl);
        i += 2;
    }
    Some(out)
}

/// 26×26 汉语拼音音系学合法性探测器（Phonotactic Violation Detector）
///
/// 作用：在無空格中英文混输（如 `wozaiyongpythonxiecode`）中，
/// 瞬间探测出违反汉语拼音拼写规则的字母组合（如 `th`, `mp`, `pt`, `ct`, `str`, `ck`, `fl`），
/// 从而将该区段零延迟锁定为英文单词。
pub struct PhonotacticDetector {
    /// 音节内部合法的 2 字母组合位图
    internal_bigram: [[bool; 26]; 26],
}

impl PhonotacticDetector {
    pub fn global() -> &'static Self {
        static DETECTOR: OnceLock<PhonotacticDetector> = OnceLock::new();
        DETECTOR.get_or_init(Self::build)
    }

    fn build() -> Self {
        let mut internal_bigram = [[false; 26]; 26];
        let mut can_start = [false; 26];
        let mut can_end = [false; 26];

        for &syl in VALID_PINYIN_SYLLABLES {
            let bytes = syl.as_bytes();
            if let (Some(&first), Some(&last)) = (bytes.first(), bytes.last()) {
                can_start[(first - b'a') as usize] = true;
                can_end[(last - b'a') as usize] = true;
            }
            for w in bytes.windows(2) {
                if w[0].is_ascii_lowercase() && w[1].is_ascii_lowercase() {
                    let i = (w[0] - b'a') as usize;
                    let j = (w[1] - b'a') as usize;
                    internal_bigram[i][j] = true;
                }
            }
        }
        // 允许合法的跨音节边界（前音节韵尾 -> 后音节声母）
        for i in 0..26 {
            for j in 0..26 {
                if can_end[i] && can_start[j] {
                    internal_bigram[i][j] = true;
                }
            }
        }
        Self { internal_bigram }
    }

    /// 检查一段连续 ASCII 字符串是否包含典型的英语辅音簇（汉语拼音音节内绝不可能出现的二元组）
    pub fn english_cluster_score(&self, span: &str) -> f32 {
        if span.len() < 2 {
            return 0.0;
        }
        let lower = span.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        let mut violations = 0usize;

        // 强英文特征辅音连缀（即使跨拼音简拼也极少自然连打的典型英语词根特征）
        const HARD_CLUSTERS: &[&str] = &[
            "th", "mp", "pt", "ct", "ck", "str", "spr", "spl", "scr", "fl", "fr", "pl", "pr",
            "bl", "br", "cl", "cr", "gl", "gr", "dr", "tr", "tw", "sw", "sp", "sk", "sm", "sn",
            "ld", "lf", "lk", "lm", "lp", "lt", "nd", "nk", "nt", "rd", "rf", "rk", "rl", "rm",
            "rn", "rp", "rt", "rv", "rz", "st", "xp", "xt", "vr", "vl", "gh", "ph", "wh",
            "md", "vd", "au", "tx", "gp", "cp", "np", "nv",
        ];
        for &cluster in HARD_CLUSTERS {
            if lower.contains(cluster) {
                violations += 2;
            }
        }

        for w in bytes.windows(2) {
            if w[0].is_ascii_lowercase() && w[1].is_ascii_lowercase() {
                let i = (w[0] - b'a') as usize;
                let j = (w[1] - b'a') as usize;
                if !self.internal_bigram[i][j] {
                    violations += 1;
                }
            }
        }
        violations as f32
    }
}

/// 音节边的来源类别（供晶格图对精确音节、顺序手误、语音模糊音与 QWERTY 邻键误触分别做精细代价与剪枝控制）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanOrigin {
    /// 精确全拼 / 双拼 / 零代价别名（lue->lve）
    Exact,
    /// 韵母字母顺序倒置等拼写手误（ign->ing, ain->ian, jv->ju）
    OrderTypo,
    /// 平翘舌 / 前后鼻音 / 方言模糊音
    PhoneticFuzzy,
    /// QWERTY 邻键误触（原串非合法音节 -> 邻键合法音节，如 fuo->duo, fian->dian, hso->hao）
    AdjacentInvalid,
}

/// 切分出的单个拼音音节步
#[derive(Debug, Clone, PartialEq)]
pub struct SyllableSpan {
    pub start: usize,
    pub end: usize,
    pub syllable: String,
    pub is_abbrev: bool,
    pub fuzzy_penalty: f32,
    pub origin: SpanOrigin,
}

/// 对输入字符串在区间 `[0..N]` 上枚举所有合法的拼音音节边（支持全拼歧义切分、模糊音、顺序手误、QWERTY 邻键纠错与首字母简拼）
pub fn extract_syllable_spans(
    input: &str,
    fuzzy: &FuzzyPinyinConfig,
    shuangpin: ShuangpinScheme,
) -> Vec<SyllableSpan> {
    let n = input.len();
    let bytes = input.as_bytes();
    let mut spans = Vec::new();

    for i in 0..n {
        if !bytes[i].is_ascii_alphabetic() {
            continue;
        }
        // 仅对小写字母起始的片段尝试拼音切分（大写字母开头直接交由英文切分器处理）
        if bytes[i].is_ascii_uppercase() {
            continue;
        }

        // 双拼模式下只保留 2 键音节边：全拼边与简拼边会与双拼键码争抢同一段输入，
        // 造成 `xh` 同时被解成「xiao」和「x+h」等污染候选。
        if shuangpin != ShuangpinScheme::None {
            if i + 1 < n && (bytes[i + 1].is_ascii_lowercase() || bytes[i + 1] == b';') {
                let sub = &input[i..i + 2];
                for decoded in shuangpin.decode_all(sub) {
                    spans.push(SyllableSpan {
                        start: i,
                        end: i + 2,
                        syllable: decoded.to_string(),
                        is_abbrev: false,
                        fuzzy_penalty: 0.0,
                        origin: SpanOrigin::Exact,
                    });
                }
            }
            continue;
        }

        let max_len = (n - i).min(6);
        for len in (1..=max_len).rev() {
            if !bytes[i..i + len].iter().all(|b| b.is_ascii_lowercase()) {
                continue;
            }
            let sub = &input[i..i + len];

            let sub_is_valid = is_valid_or_alias_syllable(sub);
            let expanded = fuzzy.expand_fuzzy(sub);
            for (syl, penalty) in expanded {
                let origin = if penalty == 0.0 {
                    SpanOrigin::Exact
                } else if !sub_is_valid {
                    SpanOrigin::OrderTypo
                } else {
                    SpanOrigin::PhoneticFuzzy
                };
                // 若存在元音尾与后继元音粘连（如 `xian` 切出 `xi` + `an` vs `xian`），由 DAG 自然保留两条路径
                spans.push(SyllableSpan {
                    start: i,
                    end: i + len,
                    syllable: syl,
                    is_abbrev: false,
                    fuzzy_penalty: penalty,
                    origin,
                });
            }

            // 单字母简拼边（如 `j`, `s`, `j`），排除 `i`, `u`（除非 `v`）
            if len == 1 && !matches!(bytes[i], b'i' | b'u') && !is_valid_syllable(sub) {
                spans.push(SyllableSpan {
                    start: i,
                    end: i + 1,
                    syllable: sub.to_string(),
                    is_abbrev: true,
                    fuzzy_penalty: 0.0,
                    origin: SpanOrigin::Exact,
                });
            }
        }
    }

    // Pass 2: QWERTY 邻键误触（原串非合法音节 -> 1 步邻键合法音节，如 `renfuomeishi` 的 `fuo -> duo`）。
    // 严格通过边界可达性与非跨音节内部剪枝，避免在干净全拼上生成 `ian/uan/zho/gji/nqi/yim` 等跨界噪声边。
    // 双拼模式不适用：双拼的 2 键是键位编码而非全拼字母，合法键对（如小鹤 `zj` = zan）本身
    // 就解得出精确音节，若再当非法全拼做邻键纠错会造出 `zj -> zi` 的假纠错词（杯子/被子）压过精确词。
    if fuzzy.typo_correction && n >= 3 && shuangpin == ShuangpinScheme::None {
        let mut exact_multi: Vec<(usize, usize)> = Vec::new();
        let mut exact_ends = vec![false; n + 1];
        let mut exact_starts = vec![false; n + 1];
        let mut interior_of_exact_multi = vec![false; n + 1];
        exact_ends[0] = true;
        exact_starts[n] = true;

        for sp in &spans {
            if sp.is_abbrev {
                continue;
            }
            if sp.origin == SpanOrigin::Exact || sp.origin == SpanOrigin::OrderTypo {
                exact_starts[sp.start] = true;
                exact_ends[sp.end] = true;
                if sp.origin == SpanOrigin::Exact && sp.end - sp.start >= 2 {
                    exact_multi.push((sp.start, sp.end));
                    for p in (sp.start + 1)..sp.end {
                        interior_of_exact_multi[p] = true;
                    }
                }
            }
        }
        for (idx, &b) in bytes.iter().enumerate() {
            if b == b'\'' {
                exact_starts[idx] = true;
                exact_ends[idx + 1] = true;
            }
        }

        // DP 检查整串能否完全由精确完整音节覆盖（区分含/不含孤立 1 字母元音 `a/e/o`）
        let mut dp_all = vec![false; n + 1];
        let mut dp_no1 = vec![false; n + 1];
        dp_all[0] = true;
        dp_no1[0] = true;
        for pos in 0..n {
            if bytes[pos] == b'\'' {
                if dp_all[pos] {
                    dp_all[pos + 1] = true;
                }
                if dp_no1[pos] {
                    dp_no1[pos + 1] = true;
                }
                continue;
            }
            if !bytes[pos].is_ascii_lowercase() || (!dp_all[pos] && !dp_no1[pos]) {
                continue;
            }
            let max_l = (n - pos).min(6);
            for l in 1..=max_l {
                if !bytes[pos..pos + l].iter().all(|b| b.is_ascii_lowercase()) {
                    break;
                }
                let s = &input[pos..pos + l];
                if is_valid_or_alias_syllable(s) {
                    if dp_all[pos] {
                        dp_all[pos + l] = true;
                    }
                    if l >= 2 && dp_no1[pos] {
                        dp_no1[pos + l] = true;
                    }
                }
            }
        }
        let clean_cover_all = dp_all[n];
        let clean_cover_no1 = dp_no1[n];

        let mut adj_spans: Vec<SyllableSpan> = Vec::new();
        for i in 0..n {
            if !bytes[i].is_ascii_lowercase() || !exact_ends[i] {
                continue;
            }
            if clean_cover_no1 && interior_of_exact_multi[i] {
                continue;
            }
            let min_len = if !clean_cover_all && n >= 4 { 2 } else { 3 };
            let max_len = (n - i).min(6);
            for len in (min_len..=max_len).rev() {
                let j = i + len;
                if !exact_starts[j] {
                    continue;
                }
                if clean_cover_no1 && interior_of_exact_multi[j] {
                    continue;
                }
                if !bytes[i..j].iter().all(|b| b.is_ascii_lowercase()) {
                    continue;
                }
                let sub = &input[i..j];
                // `zh`/`ch`/`sh` 是标准双字母声母（常见于混拼如 `shyuan`），绝不视作 2 字母邻键错拼（`zu`/`cu`/`su`）；
                // 2 字母邻键错拼也不得切入已有精确多字母音节内部（如 `whao` 中偷切 `hao` 的 `h` 成 `wh -> wu`）
                if len == 2
                    && (matches!(sub, "zh" | "ch" | "sh")
                        || interior_of_exact_multi[i]
                        || interior_of_exact_multi[j])
                {
                    continue;
                }
                // 句尾未输完前缀保护：
                // 1) `sub` 本身是合法音节的严格真前缀（如 `zho` 之于 `zhong`、`fe` 之于 `feng`、`dua` 之于 `duan`）；
                // 2) 整串去掉末位辅音后已可完全由精确音节覆盖（`dp_all[n - 1]`），且末位是合法声母
                //    （如 `shizhongxin` + `y`、`yiji` + `w`）：用户刚敲下下一音节首字母，绝不把末段拆成邻键错拼（如 `xiny->xing` 或 `ny->nu`）
                if j == n {
                    if is_strict_syllable_prefix(sub) {
                        continue;
                    }
                    if !clean_cover_all && dp_all[n - 1] && is_pinyin_initial_consonant(bytes[n - 1]) {
                        continue;
                    }
                    if len >= 3
                        && is_valid_or_alias_syllable(&sub[..len - 1])
                        && is_pinyin_initial_consonant(sub.as_bytes()[len - 1])
                    {
                        continue;
                    }
                }
                // 若该非法子串已由顺序手误/语音模糊覆盖（如 `suang -> shuang`、`ign -> ing`、`jv -> ju`），
                // 不再叠加邻键猜测干扰其主纠错路径
                if spans.iter().any(|s| {
                    !s.is_abbrev
                        && s.start == i
                        && s.end == j
                        && matches!(s.origin, SpanOrigin::OrderTypo | SpanOrigin::PhoneticFuzzy)
                }) {
                    continue;
                }
                let candidates = lookup_adjacent_invalid(sub);
                if candidates.is_empty() {
                    continue;
                }
                // Filter 1: 不得被已有精确多字母音节严格包含（如 `xian` 内的 `ian`、`zhong` 内的 `zho`）
                if exact_multi
                    .iter()
                    .any(|&(es, ee)| es <= i && j <= ee && (es < i || j < ee))
                {
                    continue;
                }
                for &(target_syl, penalty) in candidates {
                    // 跳过已由 OrderTypo 覆盖的同一目标音节，保留更低代价
                    if spans.iter().any(|s| {
                        !s.is_abbrev && s.start == i && s.end == j && s.syllable == target_syl
                    }) {
                        continue;
                    }
                    adj_spans.push(SyllableSpan {
                        start: i,
                        end: j,
                        syllable: target_syl.to_string(),
                        is_abbrev: false,
                        fuzzy_penalty: penalty,
                        origin: SpanOrigin::AdjacentInvalid,
                    });
                }
            }
        }
        spans.extend(adj_spans);
    }

    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ambiguous_pinyin_segmentation() {
        let fuzzy = FuzzyPinyinConfig::default();
        let spans = extract_syllable_spans("fangan", &fuzzy, ShuangpinScheme::None);
        // 必须同时包含 ["fang", "an"] 与 ["fan", "gan"] 所需的所有音节边
        assert!(spans.iter().any(|s| s.start == 0 && s.end == 4 && s.syllable == "fang"));
        assert!(spans.iter().any(|s| s.start == 4 && s.end == 6 && s.syllable == "an"));
        assert!(spans.iter().any(|s| s.start == 0 && s.end == 3 && s.syllable == "fan"));
        assert!(spans.iter().any(|s| s.start == 3 && s.end == 6 && s.syllable == "gan"));
    }

    #[test]
    fn test_phonotactic_detector() {
        let det = PhonotacticDetector::global();
        assert!(det.english_cluster_score("python") >= 3.0);
        assert!(det.english_cluster_score("typescript") >= 4.0);
        assert_eq!(det.english_cluster_score("nihao"), 0.0);
    }

    #[test]
    fn test_qwerty_adjacent_key_model_and_prefix_guard() {
        // 物理邻键层级与对称性
        assert_eq!(qwerty_neighbor_tier(b'd', b'f'), Some(0));
        assert_eq!(qwerty_neighbor_tier(b'f', b'd'), Some(0));
        assert_eq!(qwerty_neighbor_tier(b'r', b'f'), Some(1));
        assert_eq!(qwerty_neighbor_tier(b'f', b'r'), Some(1));
        assert_eq!(qwerty_neighbor_tier(b'a', b'p'), None);
        assert!(is_adjacent_key_match("fuo", "duo"));
        assert!(is_adjacent_key_match("fou", "dou"));
        assert!(!is_adjacent_key_match("fua", "duo"));

        // O(1) 查表：非法音节 -> 邻键合法音节，同行优先于上下排
        let fuo = lookup_adjacent_invalid("fuo");
        assert!(fuo.iter().any(|&(s, _)| s == "duo"), "fuo should map to duo: {fuo:?}");
        assert!(lookup_adjacent_valid_horizontal("fou").contains(&"dou"));
        assert!(lookup_adjacent_valid_horizontal("huan").contains(&"guan"));

        // 句尾未输完前缀保护：zho（zhong 前缀）、xiny（xin + y）不触发邻键猜测
        let fuzzy = FuzzyPinyinConfig::default();
        let tail_zho = extract_syllable_spans("zhongguozho", &fuzzy, ShuangpinScheme::None);
        assert!(
            !tail_zho.iter().any(|s| s.origin == SpanOrigin::AdjacentInvalid && s.end == 11),
            "句尾合法音节真前缀 zho 不应被邻键误改: {tail_zho:?}"
        );
        let tail_xiny = extract_syllable_spans("shizhongxiny", &fuzzy, ShuangpinScheme::None);
        assert!(
            !tail_xiny.iter().any(|s| s.origin == SpanOrigin::AdjacentInvalid && s.end == 12),
            "句尾「完整音节+新声母」xiny 不应被邻键误改: {tail_xiny:?}"
        );

        // renfuomeishi 必须切出 fuo -> duo 的 AdjacentInvalid 边；关闭 typo_correction 时不产生
        let rf = extract_syllable_spans("renfuomeishi", &fuzzy, ShuangpinScheme::None);
        assert!(
            rf.iter().any(|s| s.start == 3 && s.end == 6 && s.syllable == "duo" && s.origin == SpanOrigin::AdjacentInvalid),
            "renfuomeishi should extract fuo->duo span: {rf:?}"
        );
        let mut no_typo = fuzzy.clone();
        no_typo.typo_correction = false;
        let rf_off = extract_syllable_spans("renfuomeishi", &no_typo, ShuangpinScheme::None);
        assert!(!rf_off.iter().any(|s| s.origin == SpanOrigin::AdjacentInvalid));

        // 多字节 UTF-8 混合串绝不 panic
        let mixed = extract_syllable_spans("a人b中renfuo", &fuzzy, ShuangpinScheme::None);
        assert!(mixed.iter().any(|s| s.syllable == "ren"));
    }
}
