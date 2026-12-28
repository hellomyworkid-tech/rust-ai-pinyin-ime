//! `shuangpin`: 双拼方案键位表与双向编解码
//!
//! 每个方案由三部分组成：
//! - 三个双字母声母 `zh` / `ch` / `sh` 各自落在哪个键上（单字母声母就用它自己的键）；
//! - 韵母 → 键位（一个键可能对应多个韵母，如小鹤的 `k` = `ing` / `uai`）；
//! - 零声母规则（`a` / `an` / `ang` 这类没有声母的音节怎么打两键）。
//!
//! 数据以「韵母 → 键」的形式书写，比「键 → 韵母列表」更好核对：韵母只有三十几个，
//! 每个方案一张小表，漏了谁一眼能看出来。`encode` 由它正查，`decode` 由它反查。
//!
//! 键位来源：维基百科「双拼」条目的各方案键位图。
//! `v` 表示 `ü`；`ue`/`ve` 都表示 `üe`；`un` 同时表示 `un` 和 `ün`；`uan` 同时表示 `uan` 和 `üan`。

/// 零声母音节的拼写规则
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZeroRule {
    /// 固定一个字母当零声母，后面接韵母键（微软/搜狗/智能ABC/紫光用 `o`）
    Fixed(u8),
    /// 韵母首字母 + 韵母键（拼音加加）
    Initial,
    /// 单韵母、三字母韵母用「韵母首字母 + 韵母键」，双字母韵母照全拼原样打（小鹤/自然码）
    Auto,
}

/// 一个双拼方案的完整键位
#[derive(Debug)]
pub struct Scheme {
    /// 配置文件里存的名字，全小写
    pub id: &'static str,
    /// 设置界面显示名
    pub label: &'static str,
    /// 设置界面的一行说明
    pub note: &'static str,
    /// `zh` 所在键
    pub zh: u8,
    /// `ch` 所在键
    pub ch: u8,
    /// `sh` 所在键
    pub sh: u8,
    /// 韵母 → 键位
    pub finals: &'static [(&'static str, u8)],
    pub zero: ZeroRule,
}

/// 零声母音节（全拼里没有声母的那些）
pub const ZERO_INITIAL_FINALS: &[&str] = &[
    "a", "ai", "an", "ang", "ao", "e", "ei", "en", "eng", "er", "o", "ou",
];

// ---------------------------------------------------------------------------
// 各方案键位表
// ---------------------------------------------------------------------------

pub static XIAOHE: Scheme = Scheme {
    id: "xiaohe",
    label: "小鹤双拼",
    note: "zh=v、ch=i、sh=u；双字母韵母照全拼打，如 hd 打 hai、yz 打 you",
    zh: b'v',
    ch: b'i',
    sh: b'u',
    finals: &[
        ("a", b'a'), ("o", b'o'), ("e", b'e'), ("i", b'i'), ("u", b'u'), ("v", b'v'),
        ("ai", b'd'), ("ei", b'w'), ("ao", b'c'), ("ou", b'z'), ("er", b'r'),
        ("an", b'j'), ("en", b'f'), ("ang", b'h'), ("eng", b'g'),
        ("ia", b'x'), ("ie", b'p'), ("iao", b'n'), ("iu", b'q'), ("ian", b'm'),
        ("in", b'b'), ("iang", b'l'), ("ing", b'k'), ("iong", b's'), ("ong", b's'),
        ("ua", b'x'), ("uo", b'o'), ("uai", b'k'), ("ui", b'v'), ("uan", b'r'),
        ("un", b'y'), ("uang", b'l'),
        ("ue", b't'), ("ve", b't'), ("van", b'r'), ("vn", b'y'),
    ],
    zero: ZeroRule::Auto,
};

pub static ZIRANMA: Scheme = Scheme {
    id: "ziranma",
    label: "自然码",
    note: "zh=v、ch=i、sh=u；老牌方案，重码少，小鹤就是在它基础上调的",
    zh: b'v',
    ch: b'i',
    sh: b'u',
    finals: &[
        ("a", b'a'), ("o", b'o'), ("e", b'e'), ("i", b'i'), ("u", b'u'), ("v", b'v'),
        ("ai", b'l'), ("ei", b'z'), ("ao", b'k'), ("ou", b'b'), ("er", b'r'),
        ("an", b'j'), ("en", b'f'), ("ang", b'h'), ("eng", b'g'),
        ("ia", b'w'), ("ie", b'x'), ("iao", b'c'), ("iu", b'q'), ("ian", b'm'),
        ("in", b'n'), ("iang", b'd'), ("ing", b'y'), ("iong", b's'), ("ong", b's'),
        ("ua", b'w'), ("uo", b'o'), ("uai", b'y'), ("ui", b'v'), ("uan", b'r'),
        ("un", b'p'), ("uang", b'd'),
        ("ue", b't'), ("ve", b't'), ("van", b'r'), ("vn", b'p'),
    ],
    zero: ZeroRule::Auto,
};

pub static MSPY: Scheme = Scheme {
    id: "mspy",
    label: "微软双拼",
    note: "zh=v、ch=i、sh=u；ing 在分号键、ü 在 Y 键，零声母用 O 开头",
    zh: b'v',
    ch: b'i',
    sh: b'u',
    finals: &[
        ("a", b'a'), ("o", b'o'), ("e", b'e'), ("i", b'i'), ("u", b'u'), ("v", b'y'),
        ("ai", b'l'), ("ei", b'z'), ("ao", b'k'), ("ou", b'b'), ("er", b'r'),
        ("an", b'j'), ("en", b'f'), ("ang", b'h'), ("eng", b'g'),
        ("ia", b'w'), ("ie", b'x'), ("iao", b'c'), ("iu", b'q'), ("ian", b'm'),
        ("in", b'n'), ("iang", b'd'), ("ing", b';'), ("iong", b's'), ("ong", b's'),
        ("ua", b'w'), ("uo", b'o'), ("uai", b'y'), ("ui", b'v'), ("uan", b'r'),
        ("un", b'p'), ("uang", b'd'),
        ("ue", b't'), ("ve", b't'), ("van", b'r'), ("vn", b'p'),
    ],
    zero: ZeroRule::Fixed(b'o'),
};

pub static SOGOU: Scheme = Scheme {
    id: "sogou",
    label: "搜狗双拼",
    note: "与微软双拼基本一致：ing 在分号键、ü 在 Y 键，零声母用 O 开头",
    zh: b'v',
    ch: b'i',
    sh: b'u',
    finals: &[
        ("a", b'a'), ("o", b'o'), ("e", b'e'), ("i", b'i'), ("u", b'u'), ("v", b'y'),
        ("ai", b'l'), ("ei", b'z'), ("ao", b'k'), ("ou", b'b'), ("er", b'r'),
        ("an", b'j'), ("en", b'f'), ("ang", b'h'), ("eng", b'g'),
        ("ia", b'w'), ("ie", b'x'), ("iao", b'c'), ("iu", b'q'), ("ian", b'm'),
        ("in", b'n'), ("iang", b'd'), ("ing", b';'), ("iong", b's'), ("ong", b's'),
        ("ua", b'w'), ("uo", b'o'), ("uai", b'y'), ("ui", b'v'), ("uan", b'r'),
        ("un", b'p'), ("uang", b'd'),
        ("ue", b't'), ("ve", b't'), ("van", b'r'), ("vn", b'p'),
    ],
    zero: ZeroRule::Fixed(b'o'),
};

pub static ZIGUANG: Scheme = Scheme {
    id: "ziguang",
    label: "紫光双拼",
    note: "zh=u、ch=a、sh=i；ing 在分号键，零声母用 O 开头",
    zh: b'u',
    ch: b'a',
    sh: b'i',
    finals: &[
        ("a", b'a'), ("o", b'o'), ("e", b'e'), ("i", b'i'), ("u", b'u'), ("v", b'v'),
        ("ai", b'p'), ("ei", b'k'), ("ao", b'q'), ("ou", b'z'), ("er", b'j'),
        ("an", b'r'), ("en", b'w'), ("ang", b's'), ("eng", b't'),
        ("ia", b'x'), ("ie", b'd'), ("iao", b'b'), ("iu", b'j'), ("ian", b'f'),
        ("in", b'y'), ("iang", b'g'), ("ing", b';'), ("iong", b'h'), ("ong", b'h'),
        ("ua", b'x'), ("uo", b'o'), ("uai", b'y'), ("ui", b'n'), ("uan", b'l'),
        ("un", b'm'), ("uang", b'g'),
        ("ue", b'n'), ("ve", b'n'), ("van", b'l'), ("vn", b'm'),
    ],
    zero: ZeroRule::Fixed(b'o'),
};

pub static ABC: Scheme = Scheme {
    id: "abc",
    label: "智能ABC双拼",
    note: "zh=a、ch=e、sh=v；零声母用 O 开头，老用户多",
    zh: b'a',
    ch: b'e',
    sh: b'v',
    finals: &[
        ("a", b'a'), ("o", b'o'), ("e", b'e'), ("i", b'i'), ("u", b'u'), ("v", b'v'),
        ("ai", b'l'), ("ei", b'q'), ("ao", b'k'), ("ou", b'b'), ("er", b'r'),
        ("an", b'j'), ("en", b'f'), ("ang", b'h'), ("eng", b'g'),
        ("ia", b'd'), ("ie", b'x'), ("iao", b'z'), ("iu", b'r'), ("ian", b'w'),
        ("in", b'c'), ("iang", b't'), ("ing", b'y'), ("iong", b's'), ("ong", b's'),
        ("ua", b'd'), ("uo", b'o'), ("uai", b'c'), ("ui", b'm'), ("uan", b'p'),
        ("un", b'n'), ("uang", b't'),
        ("ue", b'm'), ("ve", b'v'), ("van", b'p'), ("vn", b'n'),
    ],
    zero: ZeroRule::Fixed(b'o'),
};

pub static PYJJ: Scheme = Scheme {
    id: "pyjj",
    label: "拼音加加",
    note: "zh=v、ch=u、sh=i；零声母用韵母首字母开头",
    zh: b'v',
    ch: b'u',
    sh: b'i',
    finals: &[
        ("a", b'a'), ("o", b'o'), ("e", b'e'), ("i", b'i'), ("u", b'u'), ("v", b'v'),
        ("ai", b's'), ("ei", b'w'), ("ao", b'd'), ("ou", b'p'), ("er", b'q'),
        ("an", b'f'), ("en", b'r'), ("ang", b'g'), ("eng", b't'),
        ("ia", b'b'), ("ie", b'm'), ("iao", b'k'), ("iu", b'n'), ("ian", b'j'),
        ("in", b'l'), ("iang", b'h'), ("ing", b'q'), ("iong", b'y'), ("ong", b'y'),
        ("ua", b'b'), ("uo", b'o'), ("uai", b'x'), ("ui", b'v'), ("uan", b'c'),
        ("un", b'z'), ("uang", b'h'),
        ("ue", b'x'), ("ve", b'x'), ("van", b'c'), ("vn", b'z'),
    ],
    zero: ZeroRule::Initial,
};

/// 国家标准方案（GB/T 34947-2017《信息技术 汉语拼音双拼和三拼输入通用要求》）
///
/// 与自然码系（小鹤/微软/搜狗）最大的差别在 `ing`→J、`iu`/`uai`→Y、`ei`→B、`in`/`er`→L，
/// 零声母固定用 `a`（`an`→`af`、`ai`→`ak`），不是 `o`。
pub static GB: Scheme = Scheme {
    id: "gb",
    label: "国标双拼",
    note: "zh=v、ch=i、sh=u；零声母固定 A 开头（an=af），GB/T 34947-2017 标准方案",
    zh: b'v',
    ch: b'i',
    sh: b'u',
    finals: &[
        ("a", b'a'), ("o", b'o'), ("e", b'e'), ("i", b'i'), ("u", b'u'), ("v", b'v'),
        ("ai", b'k'), ("ei", b'b'), ("ao", b'c'), ("ou", b'p'), ("er", b'l'),
        ("an", b'f'), ("en", b'r'), ("ang", b'g'), ("eng", b'h'),
        ("ia", b'q'), ("ie", b't'), ("iao", b'm'), ("iu", b'y'), ("ian", b'd'),
        ("in", b'l'), ("iang", b'n'), ("ing", b'j'), ("iong", b's'), ("ong", b's'),
        ("ua", b'q'), ("uo", b'o'), ("uai", b'y'), ("ui", b'v'), ("uan", b'w'),
        ("un", b'z'), ("uang", b'n'),
        ("ue", b'x'), ("ve", b'x'), ("van", b'w'), ("vn", b'z'),
    ],
    zero: ZeroRule::Fixed(b'a'),
};

/// 全部方案，顺序即设置界面里的顺序
pub static SCHEMES: &[&Scheme] = &[
    &XIAOHE, &ZIRANMA, &MSPY, &SOGOU, &ZIGUANG, &ABC, &PYJJ, &GB,
];

/// 按 id 查方案
pub fn scheme_by_id(id: &str) -> Option<&'static Scheme> {
    let id = id.trim().to_ascii_lowercase();
    SCHEMES.iter().copied().find(|s| s.id == id)
}

// ---------------------------------------------------------------------------
// 编码 / 解码
// ---------------------------------------------------------------------------

/// 单字母声母（含 y / w）
fn is_initial_letter(b: u8) -> bool {
    single_initial_str(b).is_some()
}

/// 单字母声母对应的静态字符串（`b'z'` → `"z"`）
fn single_initial_str(b: u8) -> Option<&'static str> {
    const INITIALS: &[&str] = &[
        "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x", "r", "z", "c",
        "s", "y", "w",
    ];
    INITIALS.iter().copied().find(|s| s.as_bytes()[0] == b)
}

/// 把音节拆成 (声母, 韵母)；零声母返回空声母
fn split_initial(syl: &str) -> (&str, &str) {
    for pre in ["zh", "ch", "sh"] {
        if let Some(rest) = syl.strip_prefix(pre) {
            return (pre, rest);
        }
    }
    let bytes = syl.as_bytes();
    if !bytes.is_empty() && is_initial_letter(bytes[0]) {
        return (&syl[..1], &syl[1..]);
    }
    ("", syl)
}

/// 音节在词库里的规范写法：`lue`/`nue` 记作 `lve`/`nve`（与 `VALID_PINYIN_SYLLABLES` 一致）
fn canonical(syl: &str) -> &str {
    match syl {
        "lue" => "lve",
        "nue" => "nve",
        other => other,
    }
}

impl Scheme {
    /// 该方案是否把某个韵母放到了分号键（微软/搜狗/紫光的 `ing`）
    ///
    /// 分号键的方案需要宿主把 `;` 当编码字母送进输入缓冲，而不是当标点。
    pub fn uses_semicolon(&self) -> bool {
        self.finals.iter().any(|&(_, k)| k == b';')
    }

    /// 韵母 → 键位
    pub fn key_of_final(&self, fin: &str) -> Option<u8> {
        self.finals
            .iter()
            .find(|&&(f, _)| f == fin)
            .map(|&(_, k)| k)
    }

    /// 键位 → 该键上的全部韵母
    pub fn finals_on_key(&self, key: u8) -> impl Iterator<Item = &'static str> + '_ {
        self.finals
            .iter()
            .filter(move |&&(_, k)| k == key)
            .map(|&(f, _)| f)
    }

    /// 零声母音节的完整两键编码
    fn zero_code(&self, fin: &str) -> Option<[u8; 2]> {
        let key = self.key_of_final(fin)?;
        match self.zero {
            ZeroRule::Fixed(z) => Some([z, key]),
            ZeroRule::Initial => Some([fin.as_bytes()[0], key]),
            ZeroRule::Auto => {
                if fin.len() == 2 {
                    // 双字母韵母照全拼原样打（ai / an / er / ou …）
                    let b = fin.as_bytes();
                    Some([b[0], b[1]])
                } else {
                    Some([fin.as_bytes()[0], key])
                }
            }
        }
    }

    /// 把全拼音节编码成两键。韵母不在本方案表里时返回 `None`
    pub fn encode(&self, syl: &str) -> Option<[u8; 2]> {
        let syl = canonical(syl);
        let (initial, fin) = split_initial(syl);
        if initial.is_empty() {
            return self.zero_code(fin);
        }
        let key1 = match initial {
            "zh" => self.zh,
            "ch" => self.ch,
            "sh" => self.sh,
            other => other.as_bytes()[0],
        };
        // j/q/x/y 后面的 ü 写作 u；`jue`/`que`/`xue`/`yue` 的韵母是 `ue`
        let key2 = self.key_of_final(fin)?;
        Some([key1, key2])
    }

    /// 把两键展开成所有可能的合法音节（一个键位可能对应多个韵母，也可能同时是零声母）
    pub fn decode(&self, k1: u8, k2: u8) -> Vec<&'static str> {
        let mut out = Vec::with_capacity(2);

        // 零声母优先：`an` 在 `Auto` 方案里是「安」，不该被拆成 声母 a + 韵母 n
        for &fin in ZERO_INITIAL_FINALS {
            if self.zero_code(fin) == Some([k1, k2]) {
                if let Some(s) = lookup_syllable(fin) {
                    out.push(s);
                }
            }
        }

        let initial: &str = if k1 == self.zh {
            "zh"
        } else if k1 == self.ch {
            "ch"
        } else if k1 == self.sh {
            "sh"
        } else if is_initial_letter(k1) {
            single_initial_str(k1).unwrap_or("")
        } else {
            ""
        };
        if !initial.is_empty() {
            for fin in self.finals_on_key(k2) {
                let mut combined = String::with_capacity(6);
                combined.push_str(initial);
                combined.push_str(fin);
                // j/q/x/y 后的 ü 写作 u（ju / juan / jue / jun）
                if matches!(initial, "j" | "q" | "x" | "y") && combined.contains('v') {
                    combined = combined.replace('v', "u");
                }
                if let Some(s) = lookup_syllable(&combined) {
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
        }
        out
    }

    /// 两键是否可能是一个音节（解码后至少一个结果）
    pub fn is_valid_pair(&self, k1: u8, k2: u8) -> bool {
        !self.decode(k1, k2).is_empty()
    }
}

/// 在标准音节表里找出规范写法的静态字符串
fn lookup_syllable(s: &str) -> Option<&'static str> {
    let s = canonical(s);
    crate::pinyin::VALID_PINYIN_SYLLABLES
        .iter()
        .find(|&&cand| cand == s)
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个方案都必须能把标准音节表里的全部音节编码再解码回来。
    ///
    /// 这条测试同时兜住两类错误：韵母表漏了某个韵母（`encode` 返回 `None`），
    /// 以及某个键位上韵母冲突导致解码不出原音节。
    #[test]
    fn every_scheme_round_trips_all_syllables() {
        for scheme in SCHEMES {
            let mut missing = Vec::new();
            let mut mismatched = Vec::new();
            for &syl in crate::pinyin::VALID_PINYIN_SYLLABLES {
                let Some(code) = scheme.encode(syl) else {
                    missing.push(syl);
                    continue;
                };
                let decoded = scheme.decode(code[0], code[1]);
                if !decoded.iter().any(|d| *d == syl) {
                    mismatched.push((syl, String::from_utf8_lossy(&code).to_string(), decoded));
                }
            }
            assert!(
                missing.is_empty(),
                "{} 的韵母表缺这些音节：{missing:?}",
                scheme.label
            );
            assert!(
                mismatched.is_empty(),
                "{} 编码后解不回来：{mismatched:?}",
                scheme.label
            );
        }
    }

    /// 常见例子的显式断言（便于人工核对键位图）
    #[test]
    fn known_codes_match_published_keymaps() {
        // (方案, 全拼, 双拼编码)
        let cases: &[(&Scheme, &str, &str)] = &[
            (&XIAOHE, "shuang", "ul"),
            (&XIAOHE, "hai", "hd"),
            (&XIAOHE, "you", "yz"),
            (&XIAOHE, "xiao", "xn"),
            (&XIAOHE, "zhong", "vs"),
            (&XIAOHE, "an", "an"),
            (&XIAOHE, "ang", "ah"),
            (&XIAOHE, "a", "aa"),
            (&ZIRANMA, "shuang", "ud"),
            (&ZIRANMA, "zhong", "vs"),
            (&ZIRANMA, "an", "an"),
            (&MSPY, "bing", "b;"),
            (&MSPY, "nv", "ny"),
            (&MSPY, "an", "oj"),
            (&MSPY, "ai", "ol"),
            (&SOGOU, "bing", "b;"),
            (&ZIGUANG, "zhong", "uh"),
            (&ZIGUANG, "an", "or"),
            (&ABC, "zhong", "as"),
            (&ABC, "chi", "ei"),
            (&PYJJ, "zhong", "vy"),
            (&PYJJ, "an", "af"),
            (&GB, "shuang", "un"),
            (&GB, "zhong", "vs"),
            (&GB, "bing", "bj"),
            (&GB, "zhang", "vg"),
            (&GB, "nv", "nv"),
            (&GB, "an", "af"),
            (&GB, "ai", "ak"),
            (&GB, "a", "aa"),
        ];
        for &(scheme, syl, code) in cases {
            let got = scheme.encode(syl).map(|c| String::from_utf8_lossy(&c).to_string());
            assert_eq!(got.as_deref(), Some(code), "{} 的「{syl}」编码不对", scheme.label);
            let back = scheme.decode(code.as_bytes()[0], code.as_bytes()[1]);
            assert!(
                back.contains(&syl),
                "{} 的「{code}」应解回「{syl}」，实际 {back:?}",
                scheme.label
            );
        }
    }

    /// 同一键位上的多个韵母都要能解出来（小鹤 k = ing / uai）
    #[test]
    fn multi_final_keys_decode_both_ways() {
        assert_eq!(XIAOHE.decode(b'b', b'k'), vec!["bing"]);
        assert_eq!(XIAOHE.decode(b'k', b'k'), vec!["kuai"]);
        assert_eq!(XIAOHE.decode(b'g', b'o'), vec!["guo"]);
    }

    #[test]
    fn only_semicolon_schemes_need_semicolon() {
        assert!(MSPY.uses_semicolon());
        assert!(SOGOU.uses_semicolon());
        assert!(ZIGUANG.uses_semicolon());
        assert!(!XIAOHE.uses_semicolon());
        assert!(!ZIRANMA.uses_semicolon());
        assert!(!ABC.uses_semicolon());
        assert!(!PYJJ.uses_semicolon());
        assert!(!GB.uses_semicolon());
    }
}
