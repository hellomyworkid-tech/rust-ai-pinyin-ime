//! 双拼：一个音节敲两个键，先声母、后韵母。
//!
//! 这里只管把按键换成全拼音节。换完以后，解码、三元模型、AI 和个人词库见到的都是全拼，
//! 和直接敲全拼只有一处不同：每个音节从哪到哪是确定的，不用猜（见 [`TypedPinyin`]）。
//!
//! 加一种方案：照 [`XIAOHE`] 写一张键位表，放进 [`SCHEMES`]。

use crate::pinyin::{
    can_segment_as_clean_full_syllables, canonical_syllable, extract_syllable_spans, is_unapostrophed_single_syllable,
    is_valid_syllable, split_pinyin_into_k_cuts, FuzzyPinyinConfig, SpanOrigin, SyllableSpan, VALID_PINYIN_SYLLABLES,
};
use crate::decoder::SegmentSpan;
use crate::user_dict::{SentenceChoice, UserDict, UserWordRecord};
use ime_lexicon::CompiledLexicon;
use std::collections::HashMap;
use std::ops::Deref;
use std::sync::OnceLock;

/// 一种双拼方案的键位表
#[derive(Debug)]
pub struct ShuangpinScheme {
    /// 设置里存的名字
    pub id: &'static str,
    /// 界面上显示的名字
    pub name: &'static str,
    /// 敲 zh、ch、sh 的键。其他声母就是那个字母自己的键
    initials: &'static [(u8, &'static str)],
    /// 每个键上的韵母。一个键上有几个时，取能和声母拼成音节的（小鹤的 `k`：b 后面是 ing，g 后面是 uai）；
    /// 都能拼成的（小鹤的 `lo`：luo 和 lo）都算，写在前面的是主要的
    finals: &'static [(u8, &'static [&'static str])],
    /// 没有声母的音节各敲哪两个键
    zero_initials: &'static [(&'static str, &'static str)],
    table: OnceLock<KeyTable>,
}

/// 小鹤双拼
pub static XIAOHE: ShuangpinScheme = ShuangpinScheme {
    id: "xiaohe",
    name: "小鹤双拼",
    initials: &[(b'v', "zh"), (b'i', "ch"), (b'u', "sh")],
    finals: &[
        (b'q', &["iu"]),
        (b'w', &["ei"]),
        (b'e', &["e"]),
        (b'r', &["uan"]),
        (b't', &["ue", "ve"]),
        (b'y', &["un"]),
        (b'u', &["u"]),
        (b'i', &["i"]),
        (b'o', &["uo", "o"]),
        (b'p', &["ie"]),
        (b'a', &["a"]),
        (b's', &["ong", "iong"]),
        (b'd', &["ai"]),
        (b'f', &["en"]),
        (b'g', &["eng"]),
        (b'h', &["ang"]),
        (b'j', &["an"]),
        (b'k', &["ing", "uai"]),
        (b'l', &["iang", "uang"]),
        (b'z', &["ou"]),
        (b'x', &["ia", "ua"]),
        (b'c', &["ao"]),
        (b'v', &["ui", "v"]),
        (b'b', &["in"]),
        (b'n', &["iao"]),
        (b'm', &["ian"]),
    ],
    zero_initials: &[
        ("aa", "a"),
        ("ai", "ai"),
        ("an", "an"),
        ("ah", "ang"),
        ("ao", "ao"),
        ("ee", "e"),
        ("ei", "ei"),
        ("en", "en"),
        ("eg", "eng"),
        ("er", "er"),
        ("oo", "o"),
        ("ou", "ou"),
    ],
    table: OnceLock::new(),
};

/// 全部方案，按设置里显示的顺序
pub static SCHEMES: &[&ShuangpinScheme] = &[&XIAOHE];

/// 由键位表推出来的查询表
#[derive(Debug)]
struct KeyTable {
    /// 两个键 → 音节，主要的在前
    pairs: HashMap<[u8; 2], Vec<&'static str>>,
    /// 第一个键 → 它能开头的全部音节
    starts: HashMap<u8, Vec<&'static str>>,
}

impl KeyTable {
    fn build(scheme: &ShuangpinScheme) -> Self {
        // 自己就是声母的键
        const PLAIN_INITIALS: &str = "bpmfdtnlgkhjqxrzcsyw";
        let plain = PLAIN_INITIALS.bytes().zip(PLAIN_INITIALS.split("").skip(1));
        let mut pairs: HashMap<[u8; 2], Vec<&'static str>> = HashMap::new();
        for (initial_key, initial) in scheme.initials.iter().copied().chain(plain) {
            for &(final_key, finals) in scheme.finals {
                for spelled in finals.iter().map(|f| format!("{initial}{f}")) {
                    if let Some(syllable) = known_syllable(canonical_syllable(&spelled)) {
                        let on_pair = pairs.entry([initial_key, final_key]).or_default();
                        if !on_pair.contains(&syllable) {
                            on_pair.push(syllable);
                        }
                    }
                }
            }
        }
        for (keys, syllable) in scheme.zero_initials {
            if let (&[first, second], Some(syllable)) = (keys.as_bytes(), known_syllable(syllable)) {
                pairs.entry([first, second]).or_default().push(syllable);
            }
        }
        let mut starts: HashMap<u8, Vec<&'static str>> = HashMap::new();
        for ([first, _], syllables) in &pairs {
            starts.entry(*first).or_default().extend(syllables);
        }
        for syllables in starts.values_mut() {
            syllables.sort_unstable();
            syllables.dedup();
        }
        Self { pairs, starts }
    }
}

fn known_syllable(syllable: &str) -> Option<&'static str> {
    VALID_PINYIN_SYLLABLES.iter().copied().find(|s| *s == syllable)
}

impl ShuangpinScheme {
    /// 设置里存的名字对应的方案；不认识的名字（旧版本读到新方案）是 `None`，按全拼用
    pub fn by_id(id: &str) -> Option<&'static Self> {
        SCHEMES.iter().copied().find(|s| s.id == id)
    }

    fn table(&'static self) -> &'static KeyTable {
        self.table.get_or_init(|| KeyTable::build(self))
    }

    /// 两个键拼成的音节，主要的在前；拼不成时是空的
    pub fn syllables(&'static self, first: u8, second: u8) -> &'static [&'static str] {
        self.table().pairs.get(&[first, second]).map_or(&[], Vec::as_slice)
    }

    /// 以这个键开头的全部音节；不能开头的键是空的
    fn syllables_from(&'static self, key: u8) -> &'static [&'static str] {
        self.table().starts.get(&key).map_or(&[], Vec::as_slice)
    }

    /// 方案用到的键：字母，有的方案还有别的（微软双拼的 `;`）
    pub fn uses_key(&self, key: u8) -> bool {
        key.is_ascii_lowercase() || self.finals.iter().any(|&(k, _)| k == key)
    }

    /// 每个键上的声母（只有 zh、ch、sh 要标）和韵母，标在键帽上用。照拼音的写法：`v` 写成 ü
    pub fn key_labels(&self) -> Vec<(char, Option<&'static str>, Vec<String>)> {
        let label = |&(key, finals): &(u8, &'static [&'static str])| {
            let initial = self.initials.iter().find(|&&(k, _)| k == key).map(|&(_, initial)| initial);
            let mut names: Vec<String> = finals.iter().map(|f| f.replace('v', "ü")).collect();
            // `jue` 和 `lüe` 是同一个韵母，标一个就够
            if names.iter().any(|f| f == "ue") {
                names.retain(|f| f != "üe");
            }
            (char::from(key), initial, names)
        };
        self.finals.iter().map(label).collect()
    }

    /// 一个音节敲哪两个键
    pub fn keys_for(&'static self, syllable: &str) -> Option<String> {
        let syllable = canonical_syllable(syllable);
        let (keys, _) = self
            .table()
            .pairs
            .iter()
            .filter_map(|(keys, syllables)| Some((keys, syllables.iter().position(|s| *s == syllable)?)))
            .min_by_key(|&(keys, rank)| (rank, *keys))?;
        String::from_utf8(keys.to_vec()).ok()
    }

    /// 把按键换成全拼。
    ///
    /// 从头两个两个地读，最后剩一个就是只敲了第一个键。`'` 和 `breaks`（按键位置）处一定断开，后面重新开始数。
    /// 能这样读通就是中文，哪怕按键正好也是英文词（`code` 是「错的」）。
    /// 有拼不成音节的一对键时，才看是不是夹了英文：见 [`Self::read_mixed`]。大写字母总是英文的开头。
    pub fn read(&'static self, keys: &str, breaks: &[usize], lexicon: &CompiledLexicon) -> Reading {
        self.read_with_english(keys, breaks, &[], lexicon)
    }

    /// 同 [`Self::read`]，`english` 里的几段按键（起止位置）已经定了是英文
    pub fn read_with_english(
        &'static self,
        keys: &str,
        breaks: &[usize],
        english: &[(usize, usize)],
        lexicon: &CompiledLexicon,
    ) -> Reading {
        let mut reading = Reading {
            letters: String::with_capacity(keys.len() * 3),
            units: Vec::with_capacity(keys.len() / 2 + 1),
            key_len: keys.len(),
            is_all_shuangpin: true,
        };
        let english_end = |pos: usize| english.iter().find(|&&(start, _)| start == pos).map(|&(_, end)| end);
        let is_break = |pos: usize| {
            pos == keys.len()
                || keys.as_bytes()[pos] == b'\''
                || breaks.contains(&pos)
                || english_end(pos).is_some()
        };
        let mut start = 0;
        while start < keys.len() {
            if keys.as_bytes()[start] == b'\'' {
                start += 1;
                continue;
            }
            if let Some(end) = english_end(start) {
                reading.is_all_shuangpin = false;
                reading.push(start, Piece::English(end - start), keys);
                start = end;
                continue;
            }
            let end = (start + 1..=keys.len()).find(|&pos| is_break(pos)).unwrap_or(keys.len());
            let segment = &keys[start..end];
            let pieces = self.read_pairs(segment).unwrap_or_else(|| {
                reading.is_all_shuangpin = false;
                self.read_mixed(segment, end - start == keys.len(), lexicon)
            });
            for piece in pieces {
                reading.push(start, piece, keys);
                start += piece.len();
            }
        }
        reading
    }

    /// 整段都能两个两个地读通（末尾可以剩一个），没有英文
    fn read_pairs(&'static self, segment: &str) -> Option<Vec<Piece>> {
        segment
            .as_bytes()
            .chunks(2)
            .map(|chunk| match *chunk {
                [first, second] => Some(self.syllables(first, second)).filter(|s| !s.is_empty()).map(Piece::Syllable),
                [first] => Some(self.syllables_from(first)).filter(|s| !s.is_empty()).map(Piece::Open),
                _ => None,
            })
            .collect()
    }

    /// 这个键是声母（包括 zh、ch、sh 的键），不是零声母音节的开头
    fn is_initial_key(&'static self, key: u8) -> bool {
        !self.syllables_from(key).is_empty() && !self.zero_initials.iter().any(|(keys, _)| keys.as_bytes()[0] == key)
    }

    /// 声母就是这个字母自己的键
    fn is_plain_initial_key(&'static self, key: u8) -> bool {
        self.is_initial_key(key) && !self.initials.iter().any(|&(k, _)| k == key)
    }

    /// 英文词的读法。全是声母键的（`sql`、`wmd`）也可能是只敲声母，照声母读，英文和中文都留着，
    /// 和敲全拼时一样由代价决定（见 [`TypedPinyin::may_be_english`]）
    fn english_pieces(&'static self, word: &[u8]) -> Vec<Piece> {
        if word.iter().all(|&key| self.is_plain_initial_key(key)) {
            word.iter().map(|&key| Piece::Open(self.syllables_from(key))).collect()
        } else {
            vec![Piece::English(word.len())]
        }
    }

    /// 词表里没有，但看着是英文（`kubectl`）：至少两对、一半以上的键拼不成音节，又不全是声母键
    fn looks_english(&'static self, word: &[u8]) -> bool {
        let pairs = word.chunks_exact(2);
        let (pair_count, bad_count) =
            (pairs.len(), pairs.filter(|pair| self.syllables(pair[0], pair[1]).is_empty()).count());
        bad_count >= 2 && bad_count * 2 >= pair_count && !word.iter().all(|&key| self.is_initial_key(key))
    }

    /// 读不通的一段：夹了英文，或者只敲声母（`wm` 我们）。
    ///
    /// 只有两个声母键时是只敲声母。整串就是一个英文词、或者是它的开头时，整段是英文。
    /// 其余的在「两个键一个音节」「英文词」「两个声母」之间选总代价最小的读法：
    /// 能拼成音节的不花代价，所以英文只会出现在读不通的地方。
    /// 拼不成的一对键读成两个声母，不把后面的错开一位：多半是按错了一个键，后面的音节还是对的
    fn read_mixed(&'static self, segment: &str, is_whole_input: bool, lexicon: &CompiledLexicon) -> Vec<Piece> {
        const LAST_KEY_ALONE: u32 = 1;
        const ENGLISH_WORD: u32 = 2;
        const CAPITALIZED_WORD: u32 = 3;
        const TWO_LETTER_WORD: u32 = 4;
        const TWO_INITIALS: u32 = 5;
        const UNKNOWN_WORD: u32 = 8;
        const STRAY_KEY: u32 = 20;

        let bytes = segment.as_bytes();
        let n = bytes.len();
        let lower = segment.to_ascii_lowercase();
        if is_whole_input {
            if n == 2 && bytes.iter().all(|&key| self.is_initial_key(key)) {
                return bytes.iter().map(|&key| Piece::Open(self.syllables_from(key))).collect();
            }
            if crate::supplement::has_english_entry(lexicon, &lower)
                || n >= 4 && crate::supplement::begins_english_word(lexicon, &lower)
            {
                return self.english_pieces(bytes);
            }
        }

        // 从后往前：`best[i]` 是从 i 读到末尾的最小代价和第一步的读法
        let mut best: Vec<(u32, Vec<Piece>, usize)> = vec![(0, Vec::new(), n); n + 1];
        for i in (0..n).rev() {
            let mut choice = (u32::MAX, Vec::new(), n);
            let mut consider = |cost: u32, pieces: &dyn Fn() -> Vec<Piece>, len: usize| {
                let total = cost + best[i + len].0;
                if total < choice.0 {
                    choice = (total, pieces(), len);
                }
            };
            let is_upper = bytes[i].is_ascii_uppercase();
            let word_len = bytes[i..].iter().take_while(|b| b.is_ascii_alphanumeric()).count();
            let pair = (i + 1 < n).then(|| self.syllables(bytes[i], bytes[i + 1])).unwrap_or(&[]);
            let can_start_word = pair.is_empty() || is_whole_input && i == 0;
            if is_upper {
                consider(CAPITALIZED_WORD, &|| vec![Piece::English(word_len)], word_len);
            } else if can_start_word && self.looks_english(&bytes[i..i + word_len]) {
                consider(UNKNOWN_WORD, &|| vec![Piece::English(word_len)], word_len);
            }
            if !pair.is_empty() {
                consider(0, &|| vec![Piece::Syllable(pair)], 2);
            }
            if bytes[i].is_ascii_alphabetic() {
                for len in crate::supplement::english_word_lengths(lexicon, &lower[i..]) {
                    let word = &bytes[i..i + len];
                    if len >= 3 || len == 2 && word.iter().all(u8::is_ascii_uppercase) {
                        consider(ENGLISH_WORD, &|| self.english_pieces(word), len);
                    } else if len == 2 && !is_upper && pair.is_empty() {
                        consider(TWO_LETTER_WORD, &|| self.english_pieces(word), len);
                    }
                }
            }
            let open = |key: u8| Some(self.syllables_from(key)).filter(|s| !s.is_empty()).map(Piece::Open);
            match (open(bytes[i]), bytes.get(i + 1).map(|&key| open(key))) {
                (Some(last), None) => consider(LAST_KEY_ALONE, &|| vec![last], 1),
                (Some(first), Some(Some(second))) if pair.is_empty() => {
                    consider(TWO_INITIALS, &|| vec![first, second], 2);
                }
                _ => {}
            }
            consider(STRAY_KEY, &|| vec![Piece::English(1)], 1);
            best[i] = choice;
        }

        let mut pieces = Vec::new();
        let mut i = 0;
        while i < n {
            let (_, step, len) = &best[i];
            pieces.extend(step);
            i += len;
        }
        pieces
    }
}

/// 一段按键的读法
#[derive(Debug, Clone, Copy)]
enum Piece {
    Syllable(&'static [&'static str]),
    Open(&'static [&'static str]),
    English(usize),
}

impl Piece {
    fn len(self) -> usize {
        match self {
            Self::Syllable(_) => 2,
            Self::Open(_) => 1,
            Self::English(len) => len,
        }
    }
}

/// 一个音节（或者一段英文）从哪到哪
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unit {
    /// 在按键串里的起止
    pub keys: (usize, usize),
    /// 在换成的字母串里的起止
    pub letters: (usize, usize),
    pub kind: UnitKind,
    /// 敲的键和换成的字母一模一样（`ai`、`wo`）。这样的一段也可能是英文词，和敲全拼时一样由上下文决定
    pub is_literal: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    /// 完整的音节，主要的在前（只有小鹤的 `lo` 这样的键有两个）
    Syllable(&'static [&'static str]),
    /// 只敲了第一个键：它能开头的全部音节
    Open(&'static [&'static str]),
    /// 英文，字母原样
    English,
}

impl Unit {
    /// 这个音节能不能是 `syllable`
    pub fn accepts(&self, syllable: &str) -> bool {
        match self.kind {
            UnitKind::Syllable(syllables) | UnitKind::Open(syllables) => syllables.contains(&syllable),
            UnitKind::English => false,
        }
    }

    pub fn is_open(&self) -> bool {
        matches!(self.kind, UnitKind::Open(_))
    }
}

/// 一串双拼按键换成的全拼
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    letters: String,
    units: Vec<Unit>,
    key_len: usize,
    is_all_shuangpin: bool,
}

impl Reading {
    fn push(&mut self, key_start: usize, piece: Piece, keys: &str) {
        let letter_start = self.letters.len();
        let typed = &keys[key_start..key_start + piece.len()];
        let kind = match piece {
            Piece::Syllable(syllables) => {
                self.letters.push_str(syllables[0]);
                UnitKind::Syllable(syllables)
            }
            Piece::Open(syllables) => {
                // 显示它们共同的开头：`v` 是 zh。没有共同开头的（微软双拼的 `o` 是所有零声母）就显示这个键
                let shared = shared_prefix(syllables);
                self.letters.push_str(if shared.is_empty() { typed } else { shared });
                UnitKind::Open(syllables)
            }
            Piece::English(_) => {
                self.letters.push_str(typed);
                UnitKind::English
            }
        };
        self.units.push(Unit {
            keys: (key_start, key_start + piece.len()),
            letters: (letter_start, self.letters.len()),
            kind,
            is_literal: self.letters[letter_start..] == *typed,
        });
    }

    /// 换成的全拼，不含 `'`；只敲了第一个键的音节是它的声母
    pub fn letters(&self) -> &str {
        &self.letters
    }

    pub fn units(&self) -> &[Unit] {
        &self.units
    }

    pub fn typed(&self) -> TypedPinyin<'_> {
        TypedPinyin::new(&self.letters, Some(&self.units))
    }

    /// 全部按双拼读通了，没有英文，也没有拼不成音节的键
    pub fn is_all_shuangpin(&self) -> bool {
        self.is_all_shuangpin
    }

    /// 字母位置 → 按键位置。落在音节中间的算到音节开头
    pub fn key_of_letter(&self, letter: usize) -> usize {
        let Some(unit) = self.units.iter().rev().find(|u| u.letters.0 <= letter) else {
            return 0;
        };
        if letter >= unit.letters.1 {
            // 只有末尾会走到这里：后面敲的 `'` 也算在内
            return self.key_len;
        }
        match unit.kind {
            UnitKind::English => unit.keys.0 + letter - unit.letters.0,
            _ => unit.keys.0,
        }
    }

    /// 字母区间的终点 → 按键位置：那个音节的最后一个键后面
    pub fn key_end_of_letter(&self, letter: usize) -> usize {
        if letter >= self.letters.len() {
            return self.key_len;
        }
        self.units.iter().find(|u| u.letters.1 >= letter).map_or(0, |unit| match unit.kind {
            UnitKind::English => unit.keys.0 + letter - unit.letters.0,
            _ => unit.keys.1,
        })
    }

    /// 按键位置 → 字母位置，画光标用。敲了一个音节的第一个键、还没敲第二个，光标在声母后面
    pub fn letter_of_key(&self, key: usize) -> usize {
        let Some(unit) = self.units.iter().find(|u| key < u.keys.1) else {
            return self.letters.len();
        };
        let (start, end) = unit.letters;
        match (key.saturating_sub(unit.keys.0), unit.kind) {
            (0, _) => start,
            (typed, UnitKind::English) => start + typed,
            _ => start + if self.letters[start..end].as_bytes().get(1) == Some(&b'h') { 2 } else { 1 },
        }
    }

    /// 这个键属于哪个单位；分隔符不属于任何一个
    pub fn unit_at_key(&self, key: usize) -> Option<&Unit> {
        self.units.iter().find(|u| u.keys.0 <= key && key < u.keys.1)
    }

    /// 按键区间里完整的单位的字母区间。切在单位中间，或者里面一个单位也没有时是 `None`
    pub fn letters_of_keys(&self, start: usize, end: usize) -> Option<(usize, usize)> {
        let is_split = |pos: usize| self.units.iter().any(|u| u.keys.0 < pos && pos < u.keys.1);
        let mut inside = self.units.iter().filter(|u| start <= u.keys.0 && u.keys.1 <= end);
        let first = inside.next()?;
        let last = inside.last().unwrap_or(first);
        (!is_split(start) && !is_split(end)).then_some((first.letters.0, last.letters.1))
    }
}

fn shared_prefix(syllables: &'static [&'static str]) -> &'static str {
    let Some((&first, rest)) = syllables.split_first() else {
        return "";
    };
    let len = rest.iter().fold(first.len(), |len, s| {
        first.bytes().zip(s.bytes()).take(len).take_while(|(a, b)| a == b).count()
    });
    &first[..len]
}

/// 解码器读的拼音：字母，双拼时还带着每个音节的起止。
/// 全拼和九宫格没有起止，一串字母分成哪几个音节要靠猜（`xian` 是「先」还是「西安」）。
///
/// 解引用就是字母串
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypedPinyin<'a> {
    letters: &'a str,
    units: Option<&'a [Unit]>,
    /// `letters` 的开头在 `units` 的坐标里是几（只剩后半句时不是 0）
    offset: usize,
    /// 整串一共多少个字母（`letters` 可能只是其中一段）
    whole_len: usize,
}

impl Deref for TypedPinyin<'_> {
    type Target = str;

    fn deref(&self) -> &str {
        self.letters
    }
}

impl<'a> From<&'a str> for TypedPinyin<'a> {
    fn from(letters: &'a str) -> Self {
        Self::new(letters, None)
    }
}

impl<'a> From<&'a String> for TypedPinyin<'a> {
    fn from(letters: &'a String) -> Self {
        letters.as_str().into()
    }
}

impl<'a> TypedPinyin<'a> {
    pub(crate) fn new(letters: &'a str, units: Option<&'a [Unit]>) -> Self {
        Self {
            letters,
            units,
            offset: 0,
            whole_len: letters.len(),
        }
    }

    /// 音节的起止是不是已知的
    pub(crate) fn has_units(self) -> bool {
        self.units.is_some()
    }

    pub(crate) fn units(self) -> Option<&'a [Unit]> {
        self.units
    }

    /// `[start, end)` 这一段。切在音节中间时是 `None`
    pub(crate) fn slice(self, start: usize, end: usize) -> Option<Self> {
        let units = if self.has_units() { Some(self.units_in(start, end)?) } else { None };
        Some(Self {
            letters: &self.letters[start..end],
            units,
            offset: self.offset + start,
            ..self
        })
    }

    /// `[start, end)` 正好由哪几个单位组成；起止不已知，或者切在单位中间时是 `None`
    pub(crate) fn units_in(self, start: usize, end: usize) -> Option<&'a [Unit]> {
        let units = self.units?;
        let (start, end) = (start + self.offset, end + self.offset);
        let first = units.partition_point(|u| u.letters.0 < start);
        let last = units.partition_point(|u| u.letters.1 <= end);
        let inside = units.get(first..last)?;
        (inside.first()?.letters.0 == start && inside.last()?.letters.1 == end).then_some(inside)
    }

    /// 从 `start` 起的那个单位
    pub(crate) fn unit_at(self, start: usize) -> Option<&'a Unit> {
        let units = self.units?;
        units.get(units.partition_point(|u| u.letters.0 < start + self.offset))
    }

    /// `[start, end)` 是一个音节时，它能是哪些音节。起止不已知时是 `None`
    pub(crate) fn syllables(self, start: usize, end: usize) -> Option<&'static [&'static str]> {
        match self.units_in(start, end)? {
            [unit] => match unit.kind {
                UnitKind::Syllable(syllables) | UnitKind::Open(syllables) => Some(syllables),
                UnitKind::English => None,
            },
            _ => None,
        }
    }

    /// `[start, end)` 这个音节的全部同音单字，和是不是只敲了声母。只敲了声母时是它能开头的常用单字
    pub(crate) fn char_ids(self, start: usize, end: usize, lexicon: &CompiledLexicon) -> (Vec<u32>, bool) {
        if let Some(syllables) = self.syllables(start, end) {
            let ids = syllables.iter().flat_map(|s| lexicon.syllable_trie().exact_lookup(s)).collect();
            return (ids, self.open_syllables(start, end).is_some());
        }
        let lower = self.letters[start..end].to_ascii_lowercase();
        let exact = lexicon.syllable_trie().exact_lookup(canonical_syllable(&lower));
        if exact.is_empty() && lower.len() == 1 {
            (lexicon.abbrev_trie().exact_lookup(&lower).into_iter().collect(), true)
        } else {
            (exact.into_iter().collect(), false)
        }
    }

    /// 同 [`Self::syllables`]，只要只敲了第一个键的
    pub(crate) fn open_syllables(self, start: usize, end: usize) -> Option<&'static [&'static str]> {
        self.syllables(start, end).filter(|_| self.unit_at(start).is_some_and(Unit::is_open))
    }

    /// `[start, end)` 是不是一个完整的音节。双拼看起止；全拼看这串字母自己拼不拼得成
    /// （见 [`is_unapostrophed_single_syllable`]）
    pub(crate) fn is_single_syllable(self, start: usize, end: usize) -> bool {
        if self.has_units() {
            matches!(self.units_in(start, end), Some([unit]) if matches!(unit.kind, UnitKind::Syllable(_)))
        } else {
            is_unapostrophed_single_syllable(&self.letters[start..end])
        }
    }

    /// `[start, end)` 只有一个音节，敲完没敲完都算。单个音节的个人记忆只在单独敲它时用，不放进句子里
    pub(crate) fn is_lone_syllable(self, start: usize, end: usize) -> bool {
        if self.has_units() {
            self.syllables(start, end).is_some()
        } else {
            let raw = &self.letters[start..end];
            raw.len() <= 1 || is_valid_syllable(raw)
        }
    }

    /// 从头到尾都是完整的音节
    pub(crate) fn is_all_full_syllables(self) -> bool {
        match self.units {
            Some(units) => units.iter().all(|u| matches!(u.kind, UnitKind::Syllable(_))),
            None => can_segment_as_clean_full_syllables(&self.letters.to_ascii_lowercase()),
        }
    }

    /// `[start, end)` 可以拿去对英文词：字母和敲的键一模一样。双拼换出来的字母不行，敲 `ihge` 得到的 change
    /// 不是英文词；`bug` 也不算，它是 bu 加没敲完的 g。
    ///
    /// 整串都能读成音节时（`line` 里呢）也不行。它和字母对不上的（`code` 错的）是一回事，由会话层照同一条规则放
    pub fn may_be_english(self, start: usize, end: usize) -> bool {
        if !self.has_units() {
            return true;
        }
        let is_whole = (self.offset + start, self.offset + end) == (0, self.whole_len);
        self.units_in(start, end).is_some_and(|units| {
            let open_count = units.iter().filter(|u| u.is_open()).count();
            let is_chinese = units.iter().all(|u| matches!(u.kind, UnitKind::Syllable(_)));
            units.iter().all(|u| u.is_literal)
                && (open_count == units.len() || open_count == 0 && !(is_whole && is_chinese))
        })
    }

    /// 音节边。双拼是敲的那些，全拼见 [`extract_syllable_spans`]
    pub(crate) fn syllable_spans(self, fuzzy: &FuzzyPinyinConfig) -> Vec<SyllableSpan> {
        if self.has_units() {
            self.unit_spans(fuzzy)
        } else {
            extract_syllable_spans(self.letters, fuzzy)
        }
    }

    /// 双拼的音节边：每个完整的音节一条，开了模糊音再加模糊的读法
    pub(crate) fn unit_spans(self, fuzzy: &FuzzyPinyinConfig) -> Vec<SyllableSpan> {
        let mut spans = Vec::new();
        for unit in self.units.unwrap_or_default() {
            let UnitKind::Syllable(syllables) = unit.kind else {
                continue;
            };
            let span = |syllable: String, fuzzy_penalty: f32| SyllableSpan {
                start: unit.letters.0 - self.offset,
                end: unit.letters.1 - self.offset,
                syllable,
                is_abbrev: false,
                fuzzy_penalty,
                origin: if fuzzy_penalty == 0.0 { SpanOrigin::Exact } else { SpanOrigin::PhoneticFuzzy },
            };
            spans.extend(syllables.iter().map(|s| span(s.to_string(), 0.0)));
            for (syllable, penalty) in fuzzy.expand_fuzzy(syllables[0]) {
                if penalty > 0.0 && !syllables.contains(&syllable.as_str()) {
                    spans.push(span(syllable, penalty));
                }
            }
        }
        spans
    }

    /// `[start, end)` 是 `text` 时，每个字对哪个音节。字数和音节数对不上（英文、中英混排的词）时是 `None`
    pub(crate) fn char_spans(self, start: usize, end: usize, text: &str) -> Option<Vec<SegmentSpan>> {
        let units = self.units_in(start, end)?;
        if text.is_ascii() || text.chars().count() != units.len() {
            return None;
        }
        Some(
            units
                .iter()
                .zip(text.chars())
                .map(|(unit, ch)| {
                    let (start, end) = (unit.letters.0 - self.offset, unit.letters.1 - self.offset);
                    SegmentSpan {
                        start,
                        end,
                        text: ch.to_string(),
                        code_key: self.letters[start..end].to_string(),
                    }
                })
                .collect(),
        )
    }

    /// 按简拼看有几个字：双拼数音节，全拼数字母
    pub(crate) fn initial_count(self) -> usize {
        self.units.map_or_else(|| UserDict::normalize_key(self.letters).len(), <[_]>::len)
    }

    /// 个人词库里敲这串拼音用过的词。双拼只要音节对得上的：`xian` 敲成一个音节时没有「西安」。
    /// 全拼敲 `a` 就是 a，没有「安」（见 [`is_only_begun`]）；几个字的词本来就可以少敲最后几个字母
    /// （`fanga` 方案），照旧
    pub fn user_records(self, dict: &UserDict, lexicon: &CompiledLexicon) -> Vec<UserWordRecord> {
        let mut records = dict.top_user_records(self.letters);
        match self.units {
            Some(units) => records.retain(|r| record_fits(r, units, self, false, lexicon)),
            None => records.retain(|r| {
                let mut chars = r.text.chars();
                !matches!((chars.next(), chars.next()), (Some(ch), None) if is_only_begun(&r.code_key, ch, lexicon))
            }),
        }
        records
    }

    /// 个人词库里用声母能找到的词（`wzj` 文摘集）。双拼要整串都只敲了声母才算
    pub(crate) fn user_records_by_initials(self, dict: &UserDict) -> Vec<UserWordRecord> {
        match self.units {
            Some(units) => self.records_by_initials(units, |initials| dict.top_jianpin_records(initials)),
            None => dict.top_jianpin_records(self.letters),
        }
    }

    /// 个人词库里最后一个音节还没敲完的词（`xiongh` 凶悍）。双拼要只有最后一个音节没敲完才算
    pub(crate) fn user_records_by_beginning(
        self,
        dict: &UserDict,
        lexicon: &CompiledLexicon,
    ) -> Vec<UserWordRecord> {
        let records = dict.top_prefix_records(self.letters);
        match self.units {
            Some(units) => records.into_iter().filter(|r| record_fits(r, units, self, true, lexicon)).collect(),
            None => records,
        }
    }

    /// 上面两种找到的全部记录。同一个词的几条都在，取哪条由调用方定
    pub fn recalled_records(self, dict: &UserDict, lexicon: &CompiledLexicon) -> Vec<UserWordRecord> {
        let by_beginning = dict.prefix_matches(self.letters);
        let Some(units) = self.units else {
            let mut records = dict.jianpin_matches(self.letters);
            records.extend(by_beginning);
            return records;
        };
        let mut records = self.records_by_initials(units, |initials| dict.jianpin_matches(initials));
        records.extend(by_beginning.into_iter().filter(|r| record_fits(r, units, self, true, lexicon)));
        records
    }

    fn records_by_initials(
        self,
        units: &[Unit],
        look_up: impl Fn(&str) -> Vec<UserWordRecord>,
    ) -> Vec<UserWordRecord> {
        if !units.iter().all(Unit::is_open) {
            return Vec::new();
        }
        let initials: String = units.iter().map(|u| &self.letters[u.letters.0 - self.offset..][..1]).collect();
        let fits = |r: &UserWordRecord| {
            record_syllables(r).is_some_and(|syllables| {
                syllables.len() >= units.len() && units.iter().zip(&syllables).all(|(u, s)| u.accepts(s))
            })
        };
        look_up(&initials).into_iter().filter(fits).collect()
    }

    /// 改过的整句能不能照当时的分段拼回来。双拼要每一段正好是几个音节、一个音节一个字：
    /// 敲全拼时改过的「我先去西安」，用双拼敲「我先去先」时字母一样，不能用；
    /// 只敲了 `a` 时改过的「……最爱」，敲全了的「……最啊」也不能用（见 [`is_only_begun`]）
    pub fn fits_sentence(self, choice: &SentenceChoice, lexicon: &CompiledLexicon) -> bool {
        if !self.has_units() {
            return true;
        }
        let mut chars = choice.text.chars().filter(|c| !c.is_whitespace());
        choice.segments.iter().all(|&(start, end, char_count)| {
            let text: Vec<char> = chars.by_ref().take(char_count).collect();
            self.units_in(start, end).is_some_and(|units| {
                units.len() == char_count
                    && units.iter().zip(text).all(|(unit, ch)| {
                        unit.is_open() || !is_only_begun(unit_letters(unit, self), ch, lexicon)
                    })
            }) || self.may_be_english(start, end)
        })
    }
}

/// 单位的字母
fn unit_letters<'a>(unit: &Unit, typed: TypedPinyin<'a>) -> &'a str {
    &typed.letters[unit.letters.0 - typed.offset..unit.letters.1 - typed.offset]
}

/// 记录里这个字的音节是不是没敲完。双拼单敲一个 `a`、九宫格按一下 `2` 都能选「安」，记下的编码是 `a`，
/// 和真读 a 的「啊」一样，只能看字：词库里它不读这个音，就是没敲完。
///
/// 词也一样：`fanga` 的「方案」。这样的记录只在又没敲完时用。拿去对敲全了的 a，「安」会排到「啊」前面。
/// 别的声母（`w` 我）没有这个问题，它们自己不是音节；多于一个字母的读音对不上，是模糊音和纠错，不归这里管
pub(crate) fn is_only_begun(syllable: &str, ch: char, lexicon: &CompiledLexicon) -> bool {
    syllable.len() == 1
        && is_valid_syllable(syllable)
        && !ch.is_ascii()
        && !lexicon.syllable_trie().exact_lookup(syllable).iter().any(|id| lexicon.entry(id).text().chars().eq([ch]))
}

/// 一条记录的每个字各是什么拼音。旧记录没有存音节边界，照全拼的切法切开
fn record_syllables(record: &UserWordRecord) -> Option<Vec<String>> {
    if let Some(code) = &record.syllable_code {
        return Some(code.split('\'').map(str::to_string).collect());
    }
    let char_count = record.text.chars().count();
    let cuts = split_pinyin_into_k_cuts(&record.code_key, char_count, false)
        .or_else(|| split_pinyin_into_k_cuts(&record.code_key, char_count, true))?;
    let mut rest = record.code_key.as_str();
    Some(
        cuts.into_iter()
            .map(|len| {
                let (syllable, tail) = rest.split_at(len);
                rest = tail;
                syllable.to_string()
            })
            .collect(),
    )
}

/// 记录的读音和敲的这几个单位对不对得上：一个汉字一个音节，英文字母要是照敲的。
/// `completes_last`：最后一个音节只敲了第一个键，记录里是完整的
fn record_fits(
    record: &UserWordRecord,
    units: &[Unit],
    typed: TypedPinyin<'_>,
    completes_last: bool,
    lexicon: &CompiledLexicon,
) -> bool {
    let letters_of = |u: &Unit| unit_letters(u, typed);
    if record.text.is_ascii() {
        return units.iter().all(|u| u.is_literal);
    }
    if record.text.chars().any(|c| c.is_ascii_alphanumeric()) {
        // 「AI选词」：英文照敲，汉字各占一个音节
        let ascii_len = record.text.chars().filter(char::is_ascii_alphanumeric).count();
        let han_count = record.text.chars().filter(|c| !c.is_ascii()).count();
        let literal_len: usize = units.iter().filter(|u| u.is_literal).map(|u| letters_of(u).len()).sum();
        return !completes_last && units.len() >= han_count && literal_len >= ascii_len;
    }
    let Some(syllables) = record_syllables(record) else {
        return false;
    };
    let last = units.len().wrapping_sub(1);
    syllables.len() == units.len()
        && units.iter().zip(&syllables).zip(record.text.chars()).enumerate().all(|(i, ((unit, syllable), ch))| {
            if completes_last && i == last {
                unit.is_open() && unit.accepts(canonical_syllable(syllable))
            } else if !unit.is_open() && is_only_begun(syllable, ch, lexicon) {
                false
            } else {
                letters_of(unit) == canonical_syllable(syllable) || unit.accepts(syllable) && !unit.is_open()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 自然码和微软双拼：用来检查加一张表就能多一种方案，还没有放进 [`SCHEMES`]
    static ZIRANMA: ShuangpinScheme = ShuangpinScheme {
        id: "ziranma",
        name: "自然码",
        initials: &[(b'v', "zh"), (b'i', "ch"), (b'u', "sh")],
        finals: &[
            (b'q', &["iu"]),
            (b'w', &["ia", "ua"]),
            (b'e', &["e"]),
            (b'r', &["uan"]),
            (b't', &["ue", "ve"]),
            (b'y', &["ing", "uai"]),
            (b'u', &["u"]),
            (b'i', &["i"]),
            (b'o', &["uo", "o"]),
            (b'p', &["un"]),
            (b'a', &["a"]),
            (b's', &["ong", "iong"]),
            (b'd', &["iang", "uang"]),
            (b'f', &["en"]),
            (b'g', &["eng"]),
            (b'h', &["ang"]),
            (b'j', &["an"]),
            (b'k', &["ao"]),
            (b'l', &["ai"]),
            (b'z', &["ei"]),
            (b'x', &["ie"]),
            (b'c', &["iao"]),
            (b'v', &["ui", "v"]),
            (b'b', &["ou"]),
            (b'n', &["in"]),
            (b'm', &["ian"]),
        ],
        zero_initials: &[
            ("aa", "a"),
            ("ai", "ai"),
            ("an", "an"),
            ("ah", "ang"),
            ("ao", "ao"),
            ("ee", "e"),
            ("ei", "ei"),
            ("en", "en"),
            ("eg", "eng"),
            ("er", "er"),
            ("oo", "o"),
            ("ou", "ou"),
        ],
        table: OnceLock::new(),
    };

    static MICROSOFT: ShuangpinScheme = ShuangpinScheme {
        id: "microsoft",
        name: "微软双拼",
        initials: &[(b'v', "zh"), (b'i', "ch"), (b'u', "sh")],
        finals: &[
            (b'q', &["iu"]),
            (b'w', &["ia", "ua"]),
            (b'e', &["e"]),
            (b'r', &["uan"]),
            (b't', &["ue"]),
            (b'y', &["uai", "v"]),
            (b'u', &["u"]),
            (b'i', &["i"]),
            (b'o', &["uo", "o"]),
            (b'p', &["un"]),
            (b'a', &["a"]),
            (b's', &["ong", "iong"]),
            (b'd', &["iang", "uang"]),
            (b'f', &["en"]),
            (b'g', &["eng"]),
            (b'h', &["ang"]),
            (b'j', &["an"]),
            (b'k', &["ao"]),
            (b'l', &["ai"]),
            (b';', &["ing"]),
            (b'z', &["ei"]),
            (b'x', &["ie"]),
            (b'c', &["iao"]),
            (b'v', &["ui", "ve"]),
            (b'b', &["ou"]),
            (b'n', &["in"]),
            (b'm', &["ian"]),
        ],
        zero_initials: &[
            ("oa", "a"),
            ("ol", "ai"),
            ("oj", "an"),
            ("oh", "ang"),
            ("ok", "ao"),
            ("oe", "e"),
            ("oz", "ei"),
            ("of", "en"),
            ("og", "eng"),
            ("or", "er"),
            ("oo", "o"),
            ("ob", "ou"),
        ],
        table: OnceLock::new(),
    };

    fn lexicon() -> CompiledLexicon {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        CompiledLexicon::load_or_build_default(root).unwrap()
    }

    /// 每个单位的字母，用空格隔开
    fn units(scheme: &'static ShuangpinScheme, keys: &str) -> String {
        let reading = scheme.read(keys, &[], &lexicon());
        let parts: Vec<&str> = reading.units().iter().map(|u| &reading.letters()[u.letters.0..u.letters.1]).collect();
        parts.join(" ")
    }

    #[test]
    fn every_syllable_can_be_typed_in_every_scheme() {
        for scheme in [&XIAOHE, &ZIRANMA, &MICROSOFT] {
            for &syllable in VALID_PINYIN_SYLLABLES {
                let keys = scheme.keys_for(syllable).unwrap_or_else(|| panic!("{} 打不出 {syllable}", scheme.name));
                let on_pair = scheme.syllables(keys.as_bytes()[0], keys.as_bytes()[1]);
                assert!(on_pair.contains(&syllable), "{} {keys} 应为 {syllable}，实为 {on_pair:?}", scheme.name);
                // 一对键只有一个音节；唯一的例外是 luo 和 lo，两个都算，luo 在前
                if !matches!(syllable, "lo" | "luo") {
                    assert_eq!(on_pair, [syllable], "{} {keys}", scheme.name);
                }
            }
            assert_eq!(scheme.syllables(b'l', b'o'), ["luo", "lo"]);
        }
    }

    #[test]
    fn xiaohe_spells_the_syllables_that_used_to_be_wrong() {
        for (keys, syllable) in [
            ("bk", "bing"),
            ("dk", "ding"),
            ("xk", "xing"),
            ("gk", "guai"),
            ("vk", "zhuai"),
            ("aa", "a"),
            ("ah", "ang"),
            ("ee", "e"),
            ("eg", "eng"),
            ("er", "er"),
            ("oo", "o"),
            ("lv", "lv"),
            ("lt", "lve"),
            ("nt", "nve"),
            ("jt", "jue"),
            ("xs", "xiong"),
            ("vs", "zhong"),
            ("ul", "shuang"),
            ("xl", "xiang"),
            ("gx", "gua"),
            ("jx", "jia"),
            ("vv", "zhui"),
        ] {
            assert_eq!(units(&XIAOHE, keys), syllable, "{keys}");
            assert_eq!(XIAOHE.keys_for(syllable).as_deref(), Some(keys));
        }
        assert_eq!(XIAOHE.keys_for("lue").as_deref(), Some("lt"));
        assert_eq!(units(&MICROSOFT, "b;"), "bing");
        assert!(MICROSOFT.uses_key(b';') && !XIAOHE.uses_key(b';'));
    }

    #[test]
    fn key_labels_name_what_each_key_types() {
        let labels = XIAOHE.key_labels();
        let label = |key: char| {
            let (_, initial, finals) = labels.iter().find(|(k, _, _)| *k == key).unwrap();
            (*initial, finals.join(" "))
        };
        assert_eq!(labels.len(), 26);
        assert_eq!(label('v'), (Some("zh"), "ui ü".to_string()));
        assert_eq!(label('t'), (None, "ue".to_string()));
        assert_eq!(label('k'), (None, "ing uai".to_string()));
    }

    #[test]
    fn keys_are_read_in_pairs() {
        assert_eq!(units(&XIAOHE, "nihcuijp"), "ni hao shi jie");
        // 剩一个键：声母
        assert_eq!(units(&XIAOHE, "nihcu"), "ni hao sh");
        assert_eq!(units(&XIAOHE, "v"), "zh");
        // `'` 处断开，后面重新两个两个地数
        assert_eq!(units(&XIAOHE, "xi'an"), "xi an");
        assert_eq!(units(&XIAOHE, "xian"), "xi an");
        assert_eq!(units(&XIAOHE, "xm"), "xian");
        assert_eq!(units(&XIAOHE, "b'jk"), "b jing");
        assert_eq!(units(&XIAOHE, "bj''"), "ban");
        // 拼不成音节的一对键是两个声母，后面的不错位
        assert_eq!(units(&XIAOHE, "wm"), "w m");
        assert_eq!(units(&XIAOHE, "um"), "sh m");
        assert_eq!(units(&XIAOHE, "wmhc"), "w m hao");
        // 指定的位置断开（在句子中间删掉一个键以后）
        let reading = XIAOHE.read("nmfhc", &[1], &lexicon());
        assert_eq!(reading.letters(), "nmenhao");
        assert_eq!(reading.units()[1].keys, (1, 3));
        assert_eq!(reading.units()[1].letters, (1, 4));
    }

    #[test]
    fn english_is_only_read_where_shuangpin_does_not_fit() {
        // 夹在句子里的英文
        assert_eq!(units(&XIAOHE, "wozdysrustxpapi"), "wo zai yong rust xie api");
        // 整串是英文词
        assert_eq!(units(&XIAOHE, "github"), "github");
        assert_eq!(units(&XIAOHE, "gith"), "gith");
        assert_eq!(units(&XIAOHE, "python"), "python");
        // 能按双拼读通的不当英文
        assert_eq!(units(&XIAOHE, "code"), "cuo de");
        assert_eq!(units(&XIAOHE, "bug"), "bu g");
        // 大写字母是英文的开头
        assert_eq!(units(&XIAOHE, "wozdysRustxp"), "wo zai yong Rust xie");
        assert_eq!(units(&XIAOHE, "wozdysKubectl"), "wo zai yong Kubectl");
        // 大写的只到那个词为止
        assert_eq!(units(&XIAOHE, "yrAIxrci"), "yuan AI xuan ci");
        assert_eq!(units(&XIAOHE, "AI"), "AI");
        // 词表里没有的英文词
        assert_eq!(units(&XIAOHE, "kubectl"), "kubectl");
        assert_eq!(units(&XIAOHE, "wozdysaseprite"), "wo zai yong aseprite");
        // 已经定了是英文的一段，不再拆成音节
        let read = |english: &[(usize, usize)]| XIAOHE.read_with_english("wohatni", &[2, 5], english, &lexicon());
        assert_eq!((read(&[]).units().len(), read(&[(2, 5)]).units().len()), (4, 3));
        assert_eq!(read(&[(2, 5)]).units()[1].kind, UnitKind::English);
        // 敲错的不止一处，后面的也还是中文
        assert_eq!(units(&XIAOHE, "wobvnihcqmmazdfvuijp"), "wo b zh ni hao qian ma zai f zh shi jie");
    }

    #[test]
    fn two_letter_words_do_not_replace_initials() {
        // 两个都是声母键：只敲了声母（产品、没有、好吃），英文由会话层排在后面
        assert_eq!(units(&XIAOHE, "ip"), "ch p");
        assert_eq!(units(&XIAOHE, "my"), "m y");
        assert_eq!(units(&XIAOHE, "hi"), "h ch");
        // 有一个不是声母键：只能是英文
        assert_eq!(units(&XIAOHE, "ok"), "ok");
        assert_eq!(units(&XIAOHE, "we"), "we");
        // 句子里的
        assert_eq!(units(&XIAOHE, "okmwwfti"), "ok mei wen ti");
        assert_eq!(units(&XIAOHE, "hinihc"), "hi ni hao");
    }

    #[test]
    fn words_of_initials_keep_both_readings() {
        // sql、wmd 可能是英文，也可能是只敲声母：照声母读，但字母原样，还能拿去对英文词
        let reads_both = |keys: &str| {
            let reading = XIAOHE.read(keys, &[], &lexicon());
            reading.letters() == keys
                && reading.units().iter().all(Unit::is_open)
                && reading.typed().may_be_english(0, keys.len())
        };
        assert!(reads_both("sql") && reads_both("html") && reads_both("gpt"));
        assert_eq!(units(&XIAOHE, "git"), "git");
        let reading = XIAOHE.read("wozdyssqlxp", &[], &lexicon());
        assert_eq!(reading.letters(), "wozaiyongsqlxie");
        assert!(reading.typed().may_be_english(9, 12) && !reading.typed().may_be_english(2, 5));
    }

    #[test]
    fn positions_convert_both_ways() {
        let reading = XIAOHE.read("vsgo'rust", &[], &lexicon());
        assert_eq!(reading.letters(), "zhongguorust");
        assert_eq!((reading.key_of_letter(0), reading.key_of_letter(5), reading.key_of_letter(8)), (0, 2, 5));
        // 音节中间的位置算到音节开头；英文里一个字母一个键
        assert_eq!(reading.key_of_letter(3), 0);
        assert_eq!(reading.key_of_letter(10), 7);
        assert_eq!((reading.key_end_of_letter(5), reading.key_end_of_letter(8), reading.key_end_of_letter(12)), (2, 4, 9));
        assert_eq!(reading.letters_of_keys(0, 4), Some((0, 8)));
        assert_eq!(reading.letters_of_keys(2, 9), Some((5, 12)));
        assert_eq!(reading.letters_of_keys(0, 5), Some((0, 8)), "带着后面的分隔符");
        assert_eq!(reading.letters_of_keys(1, 4), None);
        assert_eq!(reading.letters_of_keys(4, 5), None);
        // 光标：敲了 vs 的 v 时在 zh 后面，敲了 go 的 g 时在 g 后面
        let carets: Vec<usize> = (0..=9).map(|key| reading.letter_of_key(key)).collect();
        assert_eq!(carets, [0, 2, 5, 6, 8, 8, 9, 10, 11, 12]);
        // 末尾的 `'` 也算进去
        let reading = XIAOHE.read("ni'", &[], &lexicon());
        assert_eq!((reading.key_of_letter(2), reading.key_end_of_letter(2)), (3, 3));
        assert_eq!(reading.letters_of_keys(0, 3), Some((0, 2)));
    }

    #[test]
    fn records_have_to_match_the_syllables() {
        let mut dict = UserDict::new();
        dict.record_commit("xi'an", "西安", None);
        dict.record_commit("xian", "先", None);
        dict.record_commit("fang'an", "方案", None);
        dict.record_commit("women", "我们", None);
        dict.record_typed_word("women", None, true);
        dict.record_commit("wen'zhai'ji", "文摘集", None);
        dict.record_commit("xiong'han", "凶悍", None);
        let texts = |records: Vec<UserWordRecord>| -> Vec<String> {
            let mut texts: Vec<String> = records.into_iter().map(|r| r.text).collect();
            texts.sort();
            texts
        };
        let whole = |keys: &str| {
            let reading = XIAOHE.read(keys, &[], &lexicon());
            texts(reading.typed().user_records(&dict, &lexicon()))
        };
        assert_eq!(whole("xian"), ["西安"]);
        assert_eq!(whole("xm"), ["先"]);
        assert_eq!(whole("fhan"), ["方案"]);
        assert!(whole("fjgj").is_empty(), "反感和方案的字母一样，音节不一样");
        // 敲的不是 women，只是换成的全拼是
        assert_eq!(whole("womf"), ["我们"]);

        let reading = XIAOHE.read("w'v'j", &[], &lexicon());
        assert_eq!(texts(reading.typed().user_records_by_initials(&dict)), ["文摘集"]);
        let reading = XIAOHE.read("w'z'j", &[], &lexicon());
        assert!(reading.typed().user_records_by_initials(&dict).is_empty(), "z 不是 zh");
        let reading = XIAOHE.read("xsh", &[], &lexicon());
        assert_eq!(texts(reading.typed().user_records_by_beginning(&dict, &lexicon())), ["凶悍"]);
        assert_eq!(texts(reading.typed().recalled_records(&dict, &lexicon())), ["凶悍"]);
    }

    #[test]
    fn a_corrected_sentence_has_to_match_the_syllables() {
        let choice = SentenceChoice {
            text: "我先去西安".to_string(),
            segments: vec![(0, 2, 1), (2, 6, 1), (6, 8, 1), (8, 12, 2)],
            count: 1,
            seq: 1,
        };
        let fits = |keys: &str| {
            let reading = XIAOHE.read(keys, &[], &lexicon());
            assert_eq!(reading.letters(), "woxianquxian");
            reading.typed().fits_sentence(&choice, &lexicon())
        };
        assert!(fits("woxmquxian"));
        assert!(!fits("woxmquxm") && !fits("woxianquxm"));
        assert!(TypedPinyin::from("woxianquxian").fits_sentence(&choice, &lexicon()));
    }

    /// 单敲 `a` 选的「安」记在 `a` 下：只在又没敲完时算数，不拿去对敲全了的 a
    #[test]
    fn records_of_an_unfinished_syllable_only_fit_unfinished_keys() {
        let lexicon = lexicon();
        let mut dict = UserDict::new();
        for (code, text) in [("a", "安"), ("a", "啊"), ("zui'a", "最爱"), ("zui'a", "最啊"), ("w", "我"), ("ang", "安")] {
            dict.record_commit(code, text, None);
        }
        let texts = |typed: TypedPinyin<'_>| -> Vec<String> {
            let mut texts: Vec<String> = typed.user_records(&dict, &lexicon).into_iter().map(|r| r.text).collect();
            texts.sort();
            texts
        };
        let double = |keys: &str| texts(XIAOHE.read(keys, &[], &lexicon).typed());
        assert_eq!(double("a"), ["啊", "安"]);
        assert_eq!(double("aa"), ["啊"]);
        assert_eq!(double("zva"), ["最啊", "最爱"]);
        assert_eq!(double("zvaa"), ["最啊"]);
        assert_eq!(double("w"), ["我"]);
        assert_eq!(double("ah"), ["安"], "模糊音选的照旧");
        assert_eq!(texts("a".into()), ["啊"]);
        assert_eq!(texts("zuia".into()), ["最啊", "最爱"], "全拼不知道是不是敲完了");
        assert_eq!(texts("w".into()), ["我"]);
        assert_eq!(texts("ang".into()), ["安"]);

        // 改过的整句也一样
        let choice = SentenceChoice {
            text: "这是我的最爱".to_string(),
            segments: vec![(0, 6, 2), (6, 10, 2), (10, 14, 2)],
            count: 1,
            seq: 1,
        };
        let fits = |keys: &str| {
            let reading = XIAOHE.read(keys, &[], &lexicon);
            assert_eq!(reading.letters(), "zheshiwodezuia");
            reading.typed().fits_sentence(&choice, &lexicon)
        };
        assert!(fits("veuiwodezva") && !fits("veuiwodezvaa"));
    }

    /// 「字读不读 a、e、o」看词库的单字表：词库里的词，每个字都查得到
    #[test]
    fn every_word_in_the_lexicon_is_read_the_way_it_is_listed() {
        let lexicon = lexicon();
        for entry in lexicon.entries().filter(|e| e.syllable_key().split('\'').any(|s| s.len() == 1)) {
            let syllables = entry.syllable_key().split('\'');
            if syllables.clone().count() == entry.text().chars().count() {
                for (syllable, ch) in syllables.zip(entry.text().chars()) {
                    assert!(!is_only_begun(syllable, ch, &lexicon), "{} {}", entry.text(), entry.syllable_key());
                }
            }
        }
    }
}
