//! `trigram`: 零拷贝只读 `mmap` 中文三元语言模型格式（`AIMELM01`）与构建器
//!
//! 直接编译 Fcitx5 `libime` `lm_sc.arpa`（27.1 万一元、479 万二元、219 万三元，LGPL-2.1+）
//! 为约 52.8 MB 的定长位压缩 CSR 二进制文件：
//! - 加载时通过 `memmap2` 只读映射，**零堆内存分配**、微秒级启动、只读页不计入 iOS 键盘 177 MiB 内存红线；
//! - 词表按 UTF-8 字节序排序，二分查找 `word -> id` 无需堆哈希表；
//! - 二元/三元采用 CSR + 组内按后继词 ID 升序排列，支持 $O(\log d)$ 精确回退打分与毫秒级下一词概率预测；
//! - 可选附带多音词读音先验表（仅记录次要读音的 $\max(-4.0, \log_{10}(w / \sum w))$），对多音字与九宫格跨读音消歧至关重要。

use crate::{CompiledLexicon, LexiconError};
use memmap2::MmapOptions;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::Arc;

pub const TRIGRAM_MAGIC: &[u8; 8] = b"AIMELM01";
const HEADER_FIXED_LEN: usize = 64;
const SECTION_ENTRY_LEN: usize = 16;
const SECTION_COUNT: usize = 8;
const HEADER_LEN: usize = HEADER_FIXED_LEN + SECTION_ENTRY_LEN * SECTION_COUNT;

const SEC_WORD_OFFSETS: usize = 0;
const SEC_WORD_POOL: usize = 1;
const SEC_UNI_SCORES: usize = 2;
const SEC_UNI_BI_START: usize = 3;
const SEC_BIGRAMS: usize = 4;
const SEC_TRIGRAMS: usize = 5;
const SEC_READING_KEYS: usize = 6;
const SEC_READING_PENS: usize = 7;

const MAX_WORD_ID: usize = (1 << 19) - 1; // 524,287
const MAX_TRIGRAM_COUNT: usize = (1 << 22) - 1; // 4,194,303

const FNV64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV64_PRIME: u64 = 0x0000_0100_0000_01b3;
const FNV32_OFFSET: u32 = 0x811c_9dc5;
const FNV32_PRIME: u32 = 0x0100_0193;

#[inline]
fn le_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

#[inline]
fn le_u64(b: &[u8]) -> u64 {
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

#[inline]
fn le_i16(b: &[u8]) -> i16 {
    i16::from_le_bytes([b[0], b[1]])
}

#[inline]
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = FNV64_OFFSET;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(FNV64_PRIME);
    }
    h
}

#[inline]
fn fnv1a32_update(mut h: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        h ^= b as u32;
        h = h.wrapping_mul(FNV32_PRIME);
    }
    h
}

#[inline]
pub(crate) fn reading_key_hash_syllable_key(word: &str, syllable_key: &str) -> u64 {
    let mut h = FNV64_OFFSET;
    for &b in word.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(FNV64_PRIME);
    }
    h ^= b'\t' as u64;
    h = h.wrapping_mul(FNV64_PRIME);
    for &b in syllable_key.as_bytes() {
        if b == b'\'' {
            continue;
        }
        h ^= b as u64;
        h = h.wrapping_mul(FNV64_PRIME);
    }
    h
}

#[inline]
pub(crate) fn reading_key_hash(word: &str, flat_pinyin: &str) -> u64 {
    reading_key_hash_syllable_key(word, flat_pinyin)
}

#[inline]
fn pack_bigram(b: u32, tri_start: u32, prob: f32, bow: f32) -> u64 {
    let p_q = ((-prob * 500.0).round().clamp(0.0, 4095.0)) as u64;
    let bow_q = ((-bow * 250.0).round().clamp(0.0, 2047.0)) as u64;
    (b as u64 & 0x7_FFFF)
        | ((tri_start as u64 & 0x3F_FFFF) << 19)
        | ((p_q & 0xFFF) << 41)
        | ((bow_q & 0x7FF) << 53)
}

#[inline]
fn unpack_bigram(packed: u64) -> (u32, u32, f32, f32) {
    let b = (packed & 0x7_FFFF) as u32;
    let tri_start = ((packed >> 19) & 0x3F_FFFF) as u32;
    let p_q = ((packed >> 41) & 0xFFF) as f32;
    let bow_q = ((packed >> 53) & 0x7FF) as f32;
    (b, tri_start, -p_q / 500.0, -bow_q / 250.0)
}

#[inline]
fn pack_trigram(c: u32, prob: f32) -> u32 {
    let p_q = ((-prob * 1000.0).round().clamp(0.0, 8191.0)) as u32;
    (c & 0x7_FFFF) | ((p_q & 0x1FFF) << 19)
}

#[inline]
fn unpack_trigram(packed: u32) -> (u32, f32) {
    let c = packed & 0x7_FFFF;
    let p_q = ((packed >> 19) & 0x1FFF) as f32;
    (c, -p_q / 1000.0)
}

enum Backing {
    Owned(Arc<[u8]>),
    Mmap(Arc<memmap2::Mmap>),
}

impl Clone for Backing {
    fn clone(&self) -> Self {
        match self {
            Backing::Owned(a) => Backing::Owned(Arc::clone(a)),
            Backing::Mmap(m) => Backing::Mmap(Arc::clone(m)),
        }
    }
}

impl Backing {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            Backing::Owned(a) => a,
            Backing::Mmap(m) => m,
        }
    }
}

/// 零拷贝只读中文三元语言模型视图（`AIMELM01`）
#[derive(Clone)]
pub struct TrigramLm {
    backing: Backing,
    sections: [(usize, usize); SECTION_COUNT],
    unigram_count: u32,
    bigram_count: u32,
    trigram_count: u32,
    bos_id: u32,
    unk_id: u32,
    reading_penalty_count: u32,
    content_checksum: u64,
}

impl std::fmt::Debug for TrigramLm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrigramLm")
            .field("unigram_count", &self.unigram_count)
            .field("bigram_count", &self.bigram_count)
            .field("trigram_count", &self.trigram_count)
            .field("reading_penalty_count", &self.reading_penalty_count)
            .field("is_mmap", &self.is_mmap())
            .finish()
    }
}

impl TrigramLm {
    /// 只读 `mmap` 加载 `AIMELM01` 二进制三元模型文件（微秒级，零堆内存拷贝）
    pub fn load_mmap<P: AsRef<Path>>(path: P) -> Result<Self, LexiconError> {
        let file = File::open(path)?;
        let mmap = unsafe { MmapOptions::new().map(&file)? };
        Self::from_backing(Backing::Mmap(Arc::new(mmap)))
    }

    /// 从内存字节加载（主要用于单元测试）
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, LexiconError> {
        Self::from_backing(Backing::Owned(Arc::from(bytes.into_boxed_slice())))
    }

    fn from_backing(backing: Backing) -> Result<Self, LexiconError> {
        let data = backing.as_slice();
        if data.len() < HEADER_LEN {
            return Err(LexiconError::CorruptedBinary(0));
        }
        if &data[0..8] != TRIGRAM_MAGIC {
            return Err(LexiconError::InvalidMagic);
        }
        let header_len = le_u32(&data[8..12]) as usize;
        let section_count = le_u32(&data[12..16]) as usize;
        if header_len != HEADER_LEN || section_count != SECTION_COUNT {
            return Err(LexiconError::CorruptedBinary(8));
        }
        let file_len = le_u64(&data[16..24]);
        if file_len != data.len() as u64 {
            return Err(LexiconError::SizeMismatch {
                expected: file_len,
                actual: data.len() as u64,
            });
        }
        let expected_hdr_crc = le_u32(&data[60..64]);
        let mut h = FNV32_OFFSET;
        h = fnv1a32_update(h, &data[0..60]);
        h = fnv1a32_update(h, &data[64..HEADER_LEN]);
        if h != expected_hdr_crc {
            return Err(LexiconError::CorruptedBinary(60));
        }

        let unigram_count = le_u32(&data[24..28]);
        let bigram_count = le_u32(&data[28..32]);
        let trigram_count = le_u32(&data[32..36]);
        let bos_id = le_u32(&data[36..40]);
        let unk_id = le_u32(&data[40..44]);
        let reading_penalty_count = le_u32(&data[44..48]);
        let content_checksum = le_u64(&data[48..56]);

        let mut sections = [(0usize, 0usize); SECTION_COUNT];
        for (i, slot) in sections.iter_mut().enumerate() {
            let off_pos = HEADER_FIXED_LEN + i * SECTION_ENTRY_LEN;
            let off = le_u64(&data[off_pos..off_pos + 8]) as usize;
            let len = le_u64(&data[off_pos + 8..off_pos + 16]) as usize;
            let end = off.checked_add(len).ok_or(LexiconError::CorruptedBinary(off_pos))?;
            if off < HEADER_LEN || end > data.len() {
                return Err(LexiconError::CorruptedBinary(off_pos));
            }
            *slot = (off, len);
        }

        // 校验定长分区字节数与计数严格一致
        let uni = unigram_count as usize;
        let bi = bigram_count as usize;
        let tri = trigram_count as usize;
        let rp = reading_penalty_count as usize;
        if sections[SEC_WORD_OFFSETS].1 != (uni + 1) * 4
            || sections[SEC_UNI_SCORES].1 != uni * 4
            || sections[SEC_UNI_BI_START].1 != (uni + 1) * 4
            || sections[SEC_BIGRAMS].1 != (bi + 1) * 8
            || sections[SEC_TRIGRAMS].1 != tri * 4
            || sections[SEC_READING_KEYS].1 != rp * 8
            || sections[SEC_READING_PENS].1 != rp * 2
        {
            return Err(LexiconError::CorruptedBinary(HEADER_FIXED_LEN));
        }
        if uni == 0 || bos_id as usize >= uni || unk_id as usize >= uni {
            return Err(LexiconError::CorruptedBinary(36));
        }

        Ok(Self {
            backing,
            sections,
            unigram_count,
            bigram_count,
            trigram_count,
            bos_id,
            unk_id,
            reading_penalty_count,
            content_checksum,
        })
    }

    pub fn verify(&self) -> Result<(), LexiconError> {
        let data = self.backing.as_slice();
        let actual = fnv1a64(&data[HEADER_LEN..]);
        if actual != self.content_checksum {
            return Err(LexiconError::CorruptedBinary(48));
        }
        Ok(())
    }

    #[inline]
    pub fn is_mmap(&self) -> bool {
        matches!(self.backing, Backing::Mmap(_))
    }

    #[inline]
    pub fn unigram_count(&self) -> usize {
        self.unigram_count as usize
    }

    #[inline]
    pub fn bigram_count(&self) -> usize {
        self.bigram_count as usize
    }

    #[inline]
    pub fn trigram_count(&self) -> usize {
        self.trigram_count as usize
    }

    #[inline]
    pub fn bos_id(&self) -> u32 {
        self.bos_id
    }

    #[inline]
    pub fn unk_id(&self) -> u32 {
        self.unk_id
    }

    #[inline]
    fn sec(&self, idx: usize) -> &[u8] {
        let (off, len) = self.sections[idx];
        &self.backing.as_slice()[off..off + len]
    }

    /// 按词 ID 读取 UTF-8 字符串切片（零拷贝）
    #[inline]
    pub fn word_str(&self, id: u32) -> Option<&str> {
        let i = id as usize;
        if i >= self.unigram_count as usize {
            return None;
        }
        let offs = self.sec(SEC_WORD_OFFSETS);
        let start = le_u32(&offs[i * 4..i * 4 + 4]) as usize;
        let end = le_u32(&offs[(i + 1) * 4..(i + 1) * 4 + 4]) as usize;
        let pool = self.sec(SEC_WORD_POOL);
        let slice = pool.get(start..end)?;
        std::str::from_utf8(slice).ok()
    }

    /// 零分配二分查找词 ID（词表已按 UTF-8 字节序严格升序排列）
    #[inline]
    pub fn word_id(&self, word: &str) -> Option<u32> {
        let target = word.as_bytes();
        let offs = self.sec(SEC_WORD_OFFSETS);
        let pool = self.sec(SEC_WORD_POOL);
        let mut lo = 0usize;
        let mut hi = self.unigram_count as usize;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let start = le_u32(&offs[mid * 4..mid * 4 + 4]) as usize;
            let end = le_u32(&offs[(mid + 1) * 4..(mid + 1) * 4 + 4]) as usize;
            let Some(cur) = pool.get(start..end) else {
                return None;
            };
            match cur.cmp(target) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(mid as u32),
            }
        }
        None
    }

    /// 查询一元 `(log10_prob, log10_bow)`
    #[inline]
    pub fn unigram(&self, id: u32) -> (f32, f32) {
        let i = (id as usize).min((self.unigram_count as usize).saturating_sub(1));
        let s = self.sec(SEC_UNI_SCORES);
        let p = le_i16(&s[i * 4..i * 4 + 2]) as f32 / 1000.0;
        let bow = le_i16(&s[i * 4 + 2..i * 4 + 4]) as f32 / 1000.0;
        (p, bow)
    }

    /// 查找二元 `(a, b)` 在 `bigrams` 分区中的下标及解包值 `(idx, tri_start, tri_end, prob, bow)`
    #[inline]
    fn find_bigram(&self, a: u32, b: u32) -> Option<(usize, u32, u32, f32, f32)> {
        if a >= self.unigram_count {
            return None;
        }
        let starts = self.sec(SEC_UNI_BI_START);
        let ai = a as usize;
        let mut lo = le_u32(&starts[ai * 4..ai * 4 + 4]) as usize;
        let mut hi = le_u32(&starts[(ai + 1) * 4..(ai + 1) * 4 + 4]) as usize;
        let bi_bytes = self.sec(SEC_BIGRAMS);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let packed = le_u64(&bi_bytes[mid * 8..mid * 8 + 8]);
            let mid_b = (packed & 0x7_FFFF) as u32;
            match mid_b.cmp(&b) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let (_, tri_start, prob, bow) = unpack_bigram(packed);
                    let next_packed = le_u64(&bi_bytes[(mid + 1) * 8..(mid + 1) * 8 + 8]);
                    let tri_end = ((next_packed >> 19) & 0x3F_FFFF) as u32;
                    return Some((mid, tri_start, tri_end, prob, bow));
                }
            }
        }
        None
    }

    /// 在三元区间 `[tri_start..tri_end)` 内二分查找后继词 `c` 的 `log10 P(c | a, b)`
    #[inline]
    fn find_trigram_in(&self, tri_start: u32, tri_end: u32, c: u32) -> Option<f32> {
        let mut lo = tri_start as usize;
        let mut hi = (tri_end as usize).min(self.trigram_count as usize);
        let tri_bytes = self.sec(SEC_TRIGRAMS);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let packed = le_u32(&tri_bytes[mid * 4..mid * 4 + 4]);
            let mid_c = packed & 0x7_FFFF;
            match mid_c.cmp(&c) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(unpack_trigram(packed).1),
            }
        }
        None
    }

    /// 计算标准 ARPA 三元回退对数概率 $\log_{10} P(c \mid a, b)$
    #[inline]
    pub fn score(&self, a: u32, b: u32, c: u32) -> f32 {
        let mut bo = 0.0f32;
        if let Some((_, ts, te, _, bow_ab)) = self.find_bigram(a, b) {
            if ts < te {
                if let Some(p3) = self.find_trigram_in(ts, te, c) {
                    return p3;
                }
            }
            bo += bow_ab;
        }
        if let Some((_, _, _, p2, _)) = self.find_bigram(b, c) {
            return bo + p2;
        }
        bo += self.unigram(b).1;
        bo + self.unigram(c).0
    }

    /// 查询多音词读音先验罚分（$\max(-4.0, \log_{10}(w / \sum w)) \le 0$）；单音词或主读音返回 `0.0`
    #[inline]
    pub fn reading_penalty(&self, word: &str, flat_pinyin: &str) -> f32 {
        self.reading_penalty_hash(reading_key_hash(word, flat_pinyin))
    }

    /// 零分配版本：直接接收带 `'` 分隔符的 `syllable_key`（如 `"bian'yi"`），跳过 `'` 哈希后查询读音先验罚分
    #[inline]
    pub fn reading_penalty_syllable_key(&self, word: &str, syllable_key: &str) -> f32 {
        self.reading_penalty_hash(reading_key_hash_syllable_key(word, syllable_key))
    }

    #[inline]
    fn reading_penalty_hash(&self, target: u64) -> f32 {
        let n = self.reading_penalty_count as usize;
        if n == 0 {
            return 0.0;
        }
        let keys = self.sec(SEC_READING_KEYS);
        let mut lo = 0usize;
        let mut hi = n;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let k = le_u64(&keys[mid * 8..mid * 8 + 8]);
            match k.cmp(&target) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let pens = self.sec(SEC_READING_PENS);
                    return le_i16(&pens[mid * 2..mid * 2 + 2]) as f32 / 1000.0;
                }
            }
        }
        0.0
    }

    /// 检索给定上文 `(a, b)` 之后按真实三元/二元回退概率排序的 Top-K 后续词（供空闲态下一词预测使用）
    pub fn top_followers(&self, a: Option<u32>, b: u32, limit: usize) -> Vec<(&str, f32)> {
        if limit == 0 || b >= self.unigram_count {
            return Vec::new();
        }
        let mut best_by_id: HashMap<u32, f32> = HashMap::with_capacity(64);
        let mut bow_ab = 0.0f32;

        // 1) 三元直接命中 (a, b, c)
        if let Some(a_id) = a {
            if let Some((_, ts, te, _, bow)) = self.find_bigram(a_id, b) {
                bow_ab = bow;
                let tri_bytes = self.sec(SEC_TRIGRAMS);
                let end = (te as usize).min(self.trigram_count as usize);
                for idx in (ts as usize)..end {
                    let (c_id, p3) = unpack_trigram(le_u32(&tri_bytes[idx * 4..idx * 4 + 4]));
                    if c_id == self.bos_id || c_id == self.unk_id {
                        continue;
                    }
                    best_by_id.insert(c_id, p3);
                }
            }
        }

        // 2) 二元回退命中 (b, c)（得分 = bow_ab + p2）
        let starts = self.sec(SEC_UNI_BI_START);
        let bi = b as usize;
        let b_start = le_u32(&starts[bi * 4..bi * 4 + 4]) as usize;
        let b_end = le_u32(&starts[(bi + 1) * 4..(bi + 1) * 4 + 4]) as usize;
        let bi_bytes = self.sec(SEC_BIGRAMS);
        for idx in b_start..b_end {
            let (c_id, _, p2, _) = unpack_bigram(le_u64(&bi_bytes[idx * 8..idx * 8 + 8]));
            if c_id == self.bos_id || c_id == self.unk_id {
                continue;
            }
            best_by_id.entry(c_id).or_insert(bow_ab + p2);
        }

        let mut scored: Vec<(u32, f32)> = best_by_id.into_iter().collect();
        if scored.len() > limit * 2 {
            let cut = limit * 2;
            scored.select_nth_unstable_by(cut, |x, y| y.1.total_cmp(&x.1));
            scored.truncate(cut);
        }
        scored.sort_by(|x, y| y.1.total_cmp(&x.1).then_with(|| x.0.cmp(&y.0)));

        let mut out = Vec::with_capacity(limit);
        for (cid, score) in scored {
            if let Some(w) = self.word_str(cid) {
                if !w.is_empty() && !w.starts_with('<') {
                    out.push((w, score));
                    if out.len() >= limit {
                        break;
                    }
                }
            }
        }
        out
    }

    /// 从 ARPA 文本（及可选 `CompiledLexicon` 多音词读音权重）编译 `AIMELM01` 二进制字节流
    pub fn build_from_arpa(
        arpa_path: &Path,
        lexicon: Option<&CompiledLexicon>,
    ) -> Result<Vec<u8>, LexiconError> {
        let file = File::open(arpa_path)?;
        let reader = BufReader::with_capacity(1 << 20, file);

        // Pass 1: 解析 1-gram、2-gram、3-gram
        let mut raw_words: Vec<String> = Vec::with_capacity(280_000);
        let mut raw_uni: Vec<(f32, f32)> = Vec::with_capacity(280_000);
        let mut raw_id: HashMap<String, u32> = HashMap::with_capacity(280_000);
        let mut raw_bi: Vec<(u32, u32, f32, f32)> = Vec::with_capacity(4_800_000);
        let mut raw_tri: Vec<(u32, u32, u32, f32)> = Vec::with_capacity(2_200_000);

        let mut sec = 0u8;
        for line in reader.lines() {
            let line = line?;
            if line.starts_with('\\') {
                sec = match line.trim() {
                    "\\1-grams:" => 1,
                    "\\2-grams:" => 2,
                    "\\3-grams:" => 3,
                    _ => 0,
                };
                continue;
            }
            if sec == 0 || line.is_empty() {
                continue;
            }
            let mut it = line.split('\t');
            let Some(p_str) = it.next() else { continue };
            let Some(w_str) = it.next() else { continue };
            let Ok(p) = p_str.parse::<f32>() else { continue };
            let bow = it
                .next()
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(0.0);
            match sec {
                1 => {
                    let id = raw_words.len() as u32;
                    raw_id.insert(w_str.to_string(), id);
                    raw_words.push(w_str.to_string());
                    raw_uni.push((p, bow));
                }
                2 => {
                    let mut parts = w_str.split(' ');
                    if let (Some(wa), Some(wb)) = (parts.next(), parts.next()) {
                        if let (Some(&a), Some(&b)) = (raw_id.get(wa), raw_id.get(wb)) {
                            raw_bi.push((a, b, p, bow));
                        }
                    }
                }
                3 => {
                    let mut parts = w_str.split(' ');
                    if let (Some(wa), Some(wb), Some(wc)) =
                        (parts.next(), parts.next(), parts.next())
                    {
                        if let (Some(&a), Some(&b), Some(&c)) =
                            (raw_id.get(wa), raw_id.get(wb), raw_id.get(wc))
                        {
                            raw_tri.push((a, b, c, p));
                        }
                    }
                }
                _ => {}
            }
        }

        let uni_count = raw_words.len();
        if uni_count == 0 || uni_count > MAX_WORD_ID {
            return Err(LexiconError::Unencodable(
                "unigram count out of range for AIMELM01 (max 524287)",
            ));
        }

        // 将词表按 UTF-8 字节序重排并生成 old_id -> new_id 映射
        let mut order: Vec<u32> = (0..uni_count as u32).collect();
        order.sort_unstable_by(|&i, &j| raw_words[i as usize].as_bytes().cmp(raw_words[j as usize].as_bytes()));
        let mut remap = vec![0u32; uni_count];
        for (new_id, &old_id) in order.iter().enumerate() {
            remap[old_id as usize] = new_id as u32;
        }
        let unk_id = raw_id.get("<unk>").map(|&old| remap[old as usize]).unwrap_or(0);
        let bos_id = raw_id.get("<s>").map(|&old| remap[old as usize]).unwrap_or(unk_id);

        // 重映射二元并按 (a, b) 升序排序
        for item in &mut raw_bi {
            item.0 = remap[item.0 as usize];
            item.1 = remap[item.1 as usize];
        }
        raw_bi.sort_unstable_by_key(|&(a, b, _, _)| ((a as u64) << 32) | (b as u64));
        raw_bi.dedup_by_key(|item| (item.0, item.1));

        // 重映射三元并按 (a, b, c) 升序排序
        for item in &mut raw_tri {
            item.0 = remap[item.0 as usize];
            item.1 = remap[item.1 as usize];
            item.2 = remap[item.2 as usize];
        }
        raw_tri.sort_unstable_by_key(|&(a, b, c, _)| {
            ((a as u128) << 64) | ((b as u128) << 32) | (c as u128)
        });
        raw_tri.dedup_by_key(|item| (item.0, item.1, item.2));

        // 仅保留父二元 (a, b) 存在的三元，同时统计每个二元对应的三元起止区间
        let mut bi_tri_starts: Vec<u32> = Vec::with_capacity(raw_bi.len() + 1);
        let mut packed_trigrams: Vec<u32> = Vec::with_capacity(raw_tri.len());
        let mut t_idx = 0usize;
        for &(a, b, _, _) in &raw_bi {
            while t_idx < raw_tri.len() && (raw_tri[t_idx].0, raw_tri[t_idx].1) < (a, b) {
                t_idx += 1;
            }
            bi_tri_starts.push(packed_trigrams.len() as u32);
            while t_idx < raw_tri.len() && raw_tri[t_idx].0 == a && raw_tri[t_idx].1 == b {
                packed_trigrams.push(pack_trigram(raw_tri[t_idx].2, raw_tri[t_idx].3));
                t_idx += 1;
            }
        }
        if packed_trigrams.len() > MAX_TRIGRAM_COUNT {
            return Err(LexiconError::Unencodable(
                "trigram count out of range for AIMELM01 (max 4194303)",
            ));
        }
        bi_tri_starts.push(packed_trigrams.len() as u32);

        // 构建一元 -> 二元 CSR 起点与打包二元数组（末尾多 1 个哨兵）
        let mut uni_bi_start: Vec<u32> = vec![0; uni_count + 1];
        let mut packed_bigrams: Vec<u64> = Vec::with_capacity(raw_bi.len() + 1);
        let mut b_idx = 0usize;
        for a in 0..uni_count as u32 {
            uni_bi_start[a as usize] = b_idx as u32;
            while b_idx < raw_bi.len() && raw_bi[b_idx].0 == a {
                let (_, b, p, bow) = raw_bi[b_idx];
                packed_bigrams.push(pack_bigram(b, bi_tri_starts[b_idx], p, bow));
                b_idx += 1;
            }
        }
        uni_bi_start[uni_count] = b_idx as u32;
        packed_bigrams.push(pack_bigram(0, packed_trigrams.len() as u32, 0.0, 0.0));

        // 编码词池与一元分表
        let mut word_offsets: Vec<u32> = Vec::with_capacity(uni_count + 1);
        let mut word_pool: Vec<u8> = Vec::with_capacity(uni_count * 9);
        let mut uni_scores: Vec<u8> = Vec::with_capacity(uni_count * 4);
        for &old_id in &order {
            word_offsets.push(word_pool.len() as u32);
            word_pool.extend_from_slice(raw_words[old_id as usize].as_bytes());
            let (p, bow) = raw_uni[old_id as usize];
            let p_q = (p * 1000.0).round().clamp(-32768.0, 32767.0) as i16;
            let bow_q = (bow * 1000.0).round().clamp(-32768.0, 32767.0) as i16;
            uni_scores.extend_from_slice(&p_q.to_le_bytes());
            uni_scores.extend_from_slice(&bow_q.to_le_bytes());
        }
        word_offsets.push(word_pool.len() as u32);

        // 若提供 CompiledLexicon，计算所有多音中文词的次要读音 log10 先验罚分（最低 -4.0）
        let mut reading_pairs: Vec<(u64, i16)> = Vec::new();
        if let Some(lex) = lexicon {
            let mut per_word: HashMap<&str, Vec<(String, f64)>> = HashMap::new();
            for entry in lex.entries() {
                if entry.is_english() {
                    continue;
                }
                let text = entry.text();
                let flat = entry.flat_key();
                if flat.is_empty() {
                    continue;
                }
                let w = entry.raw_weight().max(1.0);
                let list = per_word.entry(text).or_default();
                if let Some(existing) = list.iter_mut().find(|(k, _)| k.as_str() == flat.as_ref()) {
                    if w > existing.1 {
                        existing.1 = w;
                    }
                } else {
                    list.push((flat.into_owned(), w));
                }
            }
            for (word, readings) in per_word {
                if readings.len() < 2 {
                    continue;
                }
                let total: f64 = readings.iter().map(|(_, w)| *w).sum();
                if total <= 0.0 {
                    continue;
                }
                for (flat, w) in readings {
                    let pen = ((w / total).log10() as f32).max(-4.0);
                    if pen < -0.005 {
                        let q = (pen * 1000.0).round().clamp(-4000.0, 0.0) as i16;
                        reading_pairs.push((reading_key_hash(word, &flat), q));
                    }
                }
            }
            reading_pairs.sort_unstable_by_key(|&(k, _)| k);
            // 极罕见哈希碰撞时保守保留绝对值较小者
            reading_pairs.dedup_by(|a, b| {
                if a.0 == b.0 {
                    if a.1 > b.1 {
                        b.1 = a.1;
                    }
                    true
                } else {
                    false
                }
            });
        }

        // 将各分区字节化并 8 字节对齐拼装为 AIMELM01 文件
        let mut sec_bytes: [Vec<u8>; SECTION_COUNT] = Default::default();
        sec_bytes[SEC_WORD_OFFSETS] = Vec::with_capacity(word_offsets.len() * 4);
        for v in &word_offsets {
            sec_bytes[SEC_WORD_OFFSETS].extend_from_slice(&v.to_le_bytes());
        }
        sec_bytes[SEC_WORD_POOL] = word_pool;
        sec_bytes[SEC_UNI_SCORES] = uni_scores;
        sec_bytes[SEC_UNI_BI_START] = Vec::with_capacity(uni_bi_start.len() * 4);
        for v in &uni_bi_start {
            sec_bytes[SEC_UNI_BI_START].extend_from_slice(&v.to_le_bytes());
        }
        sec_bytes[SEC_BIGRAMS] = Vec::with_capacity(packed_bigrams.len() * 8);
        for v in &packed_bigrams {
            sec_bytes[SEC_BIGRAMS].extend_from_slice(&v.to_le_bytes());
        }
        sec_bytes[SEC_TRIGRAMS] = Vec::with_capacity(packed_trigrams.len() * 4);
        for v in &packed_trigrams {
            sec_bytes[SEC_TRIGRAMS].extend_from_slice(&v.to_le_bytes());
        }
        sec_bytes[SEC_READING_KEYS] = Vec::with_capacity(reading_pairs.len() * 8);
        sec_bytes[SEC_READING_PENS] = Vec::with_capacity(reading_pairs.len() * 2);
        for &(k, q) in &reading_pairs {
            sec_bytes[SEC_READING_KEYS].extend_from_slice(&k.to_le_bytes());
            sec_bytes[SEC_READING_PENS].extend_from_slice(&q.to_le_bytes());
        }

        let mut offsets = [(0u64, 0u64); SECTION_COUNT];
        let mut cursor = HEADER_LEN as u64;
        for i in 0..SECTION_COUNT {
            cursor = (cursor + 7) & !7;
            offsets[i] = (cursor, sec_bytes[i].len() as u64);
            cursor += sec_bytes[i].len() as u64;
        }
        let file_len = cursor;

        let mut out = vec![0u8; file_len as usize];
        for i in 0..SECTION_COUNT {
            let (off, _) = offsets[i];
            out[off as usize..off as usize + sec_bytes[i].len()].copy_from_slice(&sec_bytes[i]);
        }
        let content_checksum = fnv1a64(&out[HEADER_LEN..]);

        out[0..8].copy_from_slice(TRIGRAM_MAGIC);
        out[8..12].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
        out[12..16].copy_from_slice(&(SECTION_COUNT as u32).to_le_bytes());
        out[16..24].copy_from_slice(&file_len.to_le_bytes());
        out[24..28].copy_from_slice(&(uni_count as u32).to_le_bytes());
        out[28..32].copy_from_slice(&(raw_bi.len() as u32).to_le_bytes());
        out[32..36].copy_from_slice(&(packed_trigrams.len() as u32).to_le_bytes());
        out[36..40].copy_from_slice(&bos_id.to_le_bytes());
        out[40..44].copy_from_slice(&unk_id.to_le_bytes());
        out[44..48].copy_from_slice(&(reading_pairs.len() as u32).to_le_bytes());
        out[48..56].copy_from_slice(&content_checksum.to_le_bytes());
        out[56..60].copy_from_slice(&0u32.to_le_bytes());
        for (i, &(off, len)) in offsets.iter().enumerate() {
            let p = HEADER_FIXED_LEN + i * SECTION_ENTRY_LEN;
            out[p..p + 8].copy_from_slice(&off.to_le_bytes());
            out[p + 8..p + 16].copy_from_slice(&len.to_le_bytes());
        }
        let mut h = FNV32_OFFSET;
        h = fnv1a32_update(h, &out[0..60]);
        h = fnv1a32_update(h, &out[64..HEADER_LEN]);
        out[60..64].copy_from_slice(&h.to_le_bytes());

        Ok(out)
    }

    /// 原子写出 `AIMELM01` 二进制文件
    pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), LexiconError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let tmp = path.with_extension("bin.tmp");
        {
            let mut f = File::create(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn roundtrip_arpa_backoff_and_top_followers() {
        let arpa = "\
\\data\\
ngram 1=6
ngram 2=4
ngram 3=2

\\1-grams:
-6.000\t<unk>
-2.000\t<s>\t-0.500
-1.800\t我们\t-0.400
-2.200\t今天\t-0.300
-2.500\t开会\t-0.200
-3.000\t吃饭

\\2-grams:
-0.800\t<s> 我们\t-0.250
-0.700\t我们 今天\t-0.350
-0.900\t今天 开会
-1.500\t今天 吃饭

\\3-grams:
-0.400\t<s> 我们 今天
-0.300\t我们 今天 开会

\\end\\
";
        let dir = std::env::temp_dir().join(format!("ime-tri-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let arpa_path = dir.join("mini.arpa");
        File::create(&arpa_path).unwrap().write_all(arpa.as_bytes()).unwrap();

        let bytes = TrigramLm::build_from_arpa(&arpa_path, None).unwrap();
        let lm = TrigramLm::from_bytes(bytes).unwrap();
        lm.verify().unwrap();

        let bos = lm.bos_id();
        let wo = lm.word_id("我们").unwrap();
        let jt = lm.word_id("今天").unwrap();
        let kh = lm.word_id("开会").unwrap();
        let cf = lm.word_id("吃饭").unwrap();

        // 直接命中三元
        assert!((lm.score(wo, jt, kh) - (-0.300)).abs() < 0.005);
        // 回退二元: bow(我们, 今天)=-0.350 + p2(今天, 吃饭)=-1.500 = -1.850
        assert!((lm.score(wo, jt, cf) - (-1.850)).abs() < 0.01);
        // 回退一元: bow(<s>, 我们)=-0.250 + bow(我们)=-0.400 + p1(吃饭)=-3.000 = -3.650
        assert!((lm.score(bos, wo, cf) - (-3.650)).abs() < 0.01);

        // 下一词概率预测：上文 (我们, 今天) -> 「开会」(-0.300) > 「吃饭」(-1.850)
        let followers = lm.top_followers(Some(wo), jt, 5);
        assert_eq!(followers.len(), 2);
        assert_eq!(followers[0].0, "开会");
        assert_eq!(followers[1].0, "吃饭");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
