//! `trigram_decoder`: 基于零拷贝 `mmap` 三元语言模型（`AIMELM01`）与词典读音先验的整句解码器
//!
//! 职责边界（见整体优化方案第 5 节与附录 B）：
//! - 直接复用 [`CompiledLexicon::syllable_trie`] 走精确音节 DFS，零额外词典拷贝、零堆词表构建；
//! - 采用标准 ARPA 三元回退对数概率（`log10`）+ 多音词读音先验罚分（`max(-4.0, log10(w / sum_w))`）
//!   + OOV 基线 `-8.0` 做束搜索（`beam = 40`, `per_span = 20`），无手写语法规则；
//! - 不处理简拼、模糊音、错键、英文和个人词库（这些继续由 [`crate::BilingualDecoder`] 负责）；
//! - 同时服务于全拼与九宫格（T9），输出：
//!   1. 首帧补救候选（规则首选仍为默认，仅当三元首选领先规则首选 `>= 2.0` 时才替换）；
//!   2. 候选池补充（取去重后的三元前 4 整句并入大模型打分池，提升前排整句召回率）；
//!   3. 各候选的 `trigram_score`（供 `ime-ai` 与端侧大模型做联合打分，权重见 `apply_joint_trigram_eos_decision`）。

use crate::decoder::{
    active_line_before_cursor, reading_emission_penalty, split_edge_into_syllables, Candidate,
    SegmentSpan,
};
use crate::lattice::{EdgeKind, LatticeEdge};
use crate::pinyin::{extract_syllable_spans, FuzzyPinyinConfig, ShuangpinScheme, SpanOrigin, SyllableSpan};
use crate::t9::extract_t9_syllable_spans;
use ime_lexicon::{CompiledLexicon, DomainTag, TrigramLm};
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

/// 束宽（附录 B：从 200 缩至 40 后盲测首选几乎无损，Mac 全拼 1–2.5 ms、九宫格 ~3 ms）
pub(crate) const TRIGRAM_BEAM_WIDTH: usize = 40;
/// 每个跨度保留的最高一元分候选词上限（附录 B：`per = 20`）
pub(crate) const TRIGRAM_PER_SPAN_LIMIT: usize = 20;
/// 词典中存在但未登录三元词表的词条基础 OOV 对数概率（`log10`）
const TRIGRAM_OOV_SCORE: f32 = -8.0;
/// 首帧规则首选被三元首选替换所需的最小领先分差（`log10` 刻度，附录 B）
pub(crate) const TRIGRAM_FIRST_FRAME_MARGIN: f32 = 2.0;
/// 补充进大模型候选池的三元 Top-K 整句数（附录 B：补 4 条，平均候选池约 6.9 条）
pub(crate) const TRIGRAM_POOL_SUPPLEMENT_MAX: usize = 4;

const MAX_BFS_DEPTH: usize = 6;
const MAX_BFS_VISITS_PER_START: usize = 16_384;

#[derive(Default)]
struct FxHasher(u64);

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }
    #[inline]
    fn write_u64(&mut self, x: u64) {
        self.0 = (self.0.rotate_left(5) ^ x).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn write_u32(&mut self, x: u32) {
        self.write_u64(x as u64);
    }
    #[inline]
    fn write_u128(&mut self, x: u128) {
        self.write_u64(x as u64);
        self.write_u64((x >> 64) as u64);
    }
}

type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

#[inline]
fn hash_text(mut h: u64, s: &str) -> u64 {
    for c in s.chars() {
        h = (h ^ c as u64)
            .wrapping_mul(0x0100_0000_01b3)
            .rotate_left(7);
    }
    h
}

struct SpanWord<'a> {
    text: &'a str,
    code_key: &'a str,
    lm_id: u32,
    pen: f32,
    uni: f32,
    is_char: bool,
}

struct Hyp {
    s: f32,
    a: u32,
    b: u32,
    th: u64,
    prev: u32,
    /// `(span_key, word_idx)`；若 `span_key == u32::MAX` 表示跨越显式隔音符 `'` 的零代价边
    ent: (u32, u32),
}

#[derive(Debug, Clone)]
pub(crate) struct TrigramSegment {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub code_key: String,
    pub is_char: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct TrigramPath {
    pub text: String,
    pub score: f32,
    pub segments: Vec<TrigramSegment>,
}

#[derive(Debug, Clone)]
pub(crate) struct TrigramDecodeResult {
    /// 去重后按三元总分降序排列的 Top-N 整句路径
    pub candidates: Vec<TrigramPath>,
    /// 终态束中前 64 条去重整句的精确三元得分表，供快速标注规则候选
    pub score_by_text: HashMap<String, f32>,
    /// 未落入三元前列的候选兜底三元分（`min(top12) - 0.5`，与附录 B 对齐）
    pub floor_score: f32,
}

impl TrigramPath {
    /// 将三元解码路径转为与 `BilingualDecoder` 字段完全兼容的 [`Candidate`]
    pub(crate) fn into_candidate(
        &self,
        lexicon: &CompiledLexicon,
        input: &str,
        l1_cost: f32,
        tag: &str,
    ) -> Candidate {
        let mut preedit_parts = Vec::with_capacity(self.segments.len());
        let mut seg_texts = Vec::with_capacity(self.segments.len());
        let mut seg_spans = Vec::with_capacity(self.segments.len());
        let mut syl_spans = Vec::with_capacity(self.segments.len() * 2);
        let mut reading_penalty = 0.0f32;

        for seg in &self.segments {
            preedit_parts.push(seg.code_key.as_str());
            seg_texts.push(seg.text.clone());
            reading_penalty += reading_emission_penalty(lexicon, &seg.text, &seg.code_key);
            seg_spans.push(SegmentSpan {
                start: seg.start,
                end: seg.end,
                text: seg.text.clone(),
                code_key: seg.code_key.clone(),
            });
            let tmp_edge = LatticeEdge {
                start: seg.start,
                end: seg.end,
                text: seg.text.clone(),
                code_key: seg.code_key.clone(),
                kind: if seg.is_char {
                    EdgeKind::ChineseChar
                } else {
                    EdgeKind::ChineseWord
                },
                base_cost: l1_cost,
                domain: DomainTag::General,
                syllable_count: seg.code_key.split('\'').filter(|s| !s.is_empty()).count().max(1),
                is_fuzzy: false,
                pronunciation_hint: None,
            };
            syl_spans.extend(split_edge_into_syllables(input, &tmp_edge));
        }

        Candidate {
            text: self.text.clone(),
            preedit: preedit_parts.join(" "),
            consumed_len: input.len(),
            l1_cost,
            final_score: 100.0 - l1_cost,
            ai_boosted: false,
            tag: tag.to_string(),
            pronunciation_hint: None,
            segments: seg_texts,
            segment_spans: seg_spans,
            syllable_spans: syl_spans,
            l1_colloc_bonus: 0.0,
            l1_inferred_colloc_bonus: 0.0,
            l1_reading_penalty: reading_penalty,
            trigram_score: Some(self.score),
        }
    }
}

/// 用三元语言模型对当前活跃行光标前上文做最大似然分词，返回末尾两个词的 LM ID `(a, b)`。
/// 供三元整句解码与空闲态真实概率下一词预测共同复用。
pub(crate) fn context_tail_ids(lm: &TrigramLm, surrounding_context: &str) -> (u32, u32) {
    let active = active_line_before_cursor(surrounding_context);
    let chars: Vec<char> = active.chars().filter(|c| !c.is_whitespace()).collect();
    let tail = &chars[chars.len().saturating_sub(24)..];
    let bos = lm.bos_id();
    if tail.is_empty() {
        return (bos, bos);
    }
    let unk = lm.unk_id();
    let n = tail.len();
    let mut best: Vec<(f32, u32, u32)> = vec![(-1e9, unk, unk); n + 1];
    best[0] = (0.0, bos, bos);
    let mut buf = String::with_capacity(24);
    for i in 0..n {
        let (s, a, b) = best[i];
        if s < -1e8 {
            continue;
        }
        buf.clear();
        let max_j = (i + 6).min(n);
        for j in (i + 1)..=max_j {
            buf.push(tail[j - 1]);
            let id = match lm.word_id(&buf) {
                Some(x) => x,
                None if j == i + 1 => unk,
                None => continue,
            };
            let t = s + lm.score(a, b, id) - if id == unk { 2.0 } else { 0.0 };
            if t > best[j].0 {
                best[j] = (t, b, id);
            }
        }
    }
    (best[n].1, best[n].2)
}

/// 在给定零拷贝三元模型与主词库上执行精确拼音/九宫格三元束搜索解码
pub(crate) fn decode_trigram(
    lm: &TrigramLm,
    lexicon: &CompiledLexicon,
    input: &str,
    surrounding_context: &str,
    is_t9: bool,
    locked_syllables: &HashMap<usize, (usize, String)>,
    topn: usize,
) -> TrigramDecodeResult {
    let n = input.len();
    if n == 0 || topn == 0 {
        return TrigramDecodeResult {
            candidates: Vec::new(),
            score_by_text: HashMap::new(),
            floor_score: TRIGRAM_OOV_SCORE - 0.5,
        };
    }

    let raw_spans: Vec<SyllableSpan> = if is_t9 {
        extract_t9_syllable_spans(input, &FuzzyPinyinConfig::disabled(), locked_syllables)
    } else {
        extract_syllable_spans(input, &FuzzyPinyinConfig::disabled(), ShuangpinScheme::None)
    };
    let mut syls_at: Vec<Vec<&SyllableSpan>> = vec![Vec::new(); n + 1];
    for sp in &raw_spans {
        if !sp.is_abbrev && sp.origin == SpanOrigin::Exact && sp.start < n && sp.end <= n {
            syls_at[sp.start].push(sp);
        }
    }

    let bytes = input.as_bytes();
    let trie = lexicon.syllable_trie();
    let unk_id = lm.unk_id();
    let unk_uni = lm.unigram(unk_id).0;

    // 1) 从每个起始位置沿 `syllable_trie` 按音节层数做 1~6 音节零拷贝 BFS，收集每个跨度 [start..end] 的 Top-K 词。
    //    使用逐层 BFS 而非深度优先 DFS，防止九宫格高分支度下首音节深搜耗尽访问预算而饿死同起点的后续音节。
    let mut spans: Vec<Vec<(usize, Vec<SpanWord<'_>>)>> = (0..n).map(|_| Vec::new()).collect();
    let mut frontier: Vec<(usize, u32)> = Vec::with_capacity(256);
    let mut next_frontier: Vec<(usize, u32)> = Vec::with_capacity(256);
    for start_pos in 0..n {
        if bytes[start_pos] == b'\'' || syls_at[start_pos].is_empty() {
            continue;
        }
        let mut per_end: HashMap<usize, Vec<SpanWord<'_>>> = HashMap::new();
        let mut visits = 0usize;
        frontier.clear();
        frontier.push((start_pos, 0));

        for depth in 0..MAX_BFS_DEPTH {
            if frontier.is_empty() {
                break;
            }
            next_frontier.clear();
            let scan_cap = if depth == 0 { 128 } else { 64 };
            // 1~2 音节（单字与双字词）始终完整遍历不受访问预算截断，3 音节以上受预算保护
            let enforce_budget = depth >= 2;
            'layer: for &(pos, node) in &frontier {
                let mut cur = pos;
                if depth > 0 {
                    while cur < bytes.len() && bytes[cur] == b'\'' {
                        cur += 1;
                    }
                }
                if cur >= bytes.len() {
                    continue;
                }
                let base_node = if depth > 0 {
                    let Some(sep) = trie.advance_node(node, "'") else {
                        continue;
                    };
                    sep
                } else {
                    node
                };
                for sp in &syls_at[cur] {
                    if enforce_budget && visits >= MAX_BFS_VISITS_PER_START {
                        break 'layer;
                    }
                    let Some(next_node) = trie.advance_node(base_node, &sp.syllable) else {
                        continue;
                    };
                    visits += 1;
                    let exact = trie.exact_entries(next_node);
                    if !exact.is_empty() {
                        let bucket = per_end.entry(sp.end).or_default();
                        for id in exact.iter().take(scan_cap) {
                            let entry = lexicon.entry(id);
                            if entry.is_english() {
                                continue;
                            }
                            let text = entry.text();
                            if text.is_empty() {
                                continue;
                            }
                            let syl_key = entry.syllable_key();
                            let read_pen = lm.reading_penalty_syllable_key(text, syl_key);
                            let (lm_id, pen) = match lm.word_id(text) {
                                Some(wid) => (wid, read_pen),
                                None => {
                                    let raw_w = entry.raw_weight().max(1.0);
                                    (
                                        unk_id,
                                        read_pen
                                            + TRIGRAM_OOV_SCORE
                                            - unk_uni
                                            + ((raw_w.log10() as f32) - 2.0) * 0.25,
                                    )
                                }
                            };
                            let uni = lm.unigram(lm_id).0 + pen;
                            bucket.push(SpanWord {
                                text,
                                code_key: syl_key,
                                lm_id,
                                pen,
                                uni,
                                is_char: entry.syllable_count() <= 1,
                            });
                        }
                    }
                    if depth + 1 < MAX_BFS_DEPTH && sp.end < bytes.len() {
                        next_frontier.push((sp.end, next_node));
                    }
                }
            }
            std::mem::swap(&mut frontier, &mut next_frontier);
        }

        let mut end_entries: Vec<(usize, Vec<SpanWord<'_>>)> = Vec::with_capacity(per_end.len());
        for (end_pos, mut words) in per_end {
            words.sort_by(|x, y| y.uni.total_cmp(&x.uni).then_with(|| x.text.cmp(y.text)));
            // 同一跨度同一表面文本只保留最高分读音（九宫格与多音字去重）
            let mut deduped: Vec<SpanWord<'_>> = Vec::with_capacity(words.len().min(TRIGRAM_PER_SPAN_LIMIT));
            for w in words {
                if !deduped.iter().any(|d| d.text == w.text) {
                    deduped.push(w);
                    if deduped.len() >= TRIGRAM_PER_SPAN_LIMIT {
                        break;
                    }
                }
            }
            if !deduped.is_empty() {
                end_entries.push((end_pos, deduped));
            }
        }
        end_entries.sort_by_key(|(end_pos, _)| *end_pos);
        spans[start_pos] = end_entries;
    }

    // 2) 三元束搜索前向 DP（状态键 `(b, c, text_hash)`，与参考原型一致）
    let (ctx_a, ctx_b) = context_tail_ids(lm, surrounding_context);
    let mut arena: Vec<Hyp> = Vec::with_capacity(2048);
    let mut ends: Vec<Vec<u32>> = vec![Vec::new(); n + 1];
    arena.push(Hyp {
        s: 0.0,
        a: ctx_a,
        b: ctx_b,
        th: 0,
        prev: u32::MAX,
        ent: (u32::MAX, 0),
    });
    ends[0].push(0);

    // key = (prev_word_id, cur_word_id, text_hash) -> (score, prev_hyp, span_key, word_idx, text_hash)
    let mut buckets: Vec<FxMap<u128, (f32, u32, u32, u32, u64)>> =
        (0..=n).map(|_| FxMap::default()).collect();

    for i in 0..n {
        if i > 0 {
            let mut v: Vec<_> = buckets[i].drain().collect();
            if v.is_empty() {
                continue;
            }
            let cut = v.len().min(TRIGRAM_BEAM_WIDTH);
            if v.len() > cut {
                v.select_nth_unstable_by(cut - 1, |x, y| y.1 .0.total_cmp(&x.1 .0));
                v.truncate(cut);
            }
            for (k, (s, prev, sp, en, th)) in v {
                let a = (k >> 96) as u32;
                let b = (k >> 64) as u32;
                let id = arena.len() as u32;
                arena.push(Hyp { s, a, b, th, prev, ent: (sp, en) });
                ends[i].push(id);
            }
        }
        let hs = std::mem::take(&mut ends[i]);
        if hs.is_empty() {
            continue;
        }
        if bytes[i] == b'\'' {
            for &h in &hs {
                let hy = &arena[h as usize];
                let key = (hy.a as u128) << 96 | (hy.b as u128) << 64 | hy.th as u128;
                let slot = buckets[i + 1]
                    .entry(key)
                    .or_insert((f32::NEG_INFINITY, 0, u32::MAX, 0, 0));
                if hy.s > slot.0 {
                    *slot = (hy.s, h, u32::MAX, 0, hy.th);
                }
            }
            ends[i] = hs;
            continue;
        }
        for (si, (end_pos, words)) in spans[i].iter().enumerate() {
            let span_key = ((i as u32) << 16) | (si as u32);
            for (ei, w) in words.iter().enumerate() {
                for &h in &hs {
                    let hy = &arena[h as usize];
                    let s = hy.s + lm.score(hy.a, hy.b, w.lm_id) + w.pen;
                    let th = hash_text(hy.th, w.text);
                    let key = (hy.b as u128) << 96 | (w.lm_id as u128) << 64 | th as u128;
                    let slot = buckets[*end_pos]
                        .entry(key)
                        .or_insert((f32::NEG_INFINITY, 0, 0, 0, 0));
                    if s > slot.0 {
                        *slot = (s, h, span_key, ei as u32, th);
                    }
                }
            }
        }
        ends[i] = hs;
    }

    // 3) 终态回溯、去重并提取 Top-N 整句与终态分数索引表
    let mut fin: Vec<(f32, u32, u32, u32, u64)> = buckets[n]
        .drain()
        .map(|(_, v)| v)
        .collect();
    fin.sort_by(|x, y| y.0.total_cmp(&x.0));

    let mut candidates = Vec::with_capacity(topn);
    let mut score_by_text: HashMap<String, f32> = HashMap::with_capacity(64);
    let mut seen_th: FxMap<u64, ()> = FxMap::default();
    let mut seen_text: HashSet<String> = HashSet::with_capacity(64);

    for (score, prev_hyp, sp_key, en_idx, th) in fin {
        if score_by_text.len() >= 64 && candidates.len() >= topn {
            break;
        }
        if seen_th.insert(th, ()).is_some() {
            continue;
        }
        let mut segs: Vec<TrigramSegment> = Vec::new();
        let mut cur = (prev_hyp, sp_key, en_idx);
        loop {
            if cur.1 != u32::MAX {
                let start = (cur.1 >> 16) as usize;
                let si = (cur.1 & 0xFFFF) as usize;
                let (end, ref words) = spans[start][si];
                let w = &words[cur.2 as usize];
                segs.push(TrigramSegment {
                    start,
                    end,
                    text: w.text.to_string(),
                    code_key: w.code_key.to_string(),
                    is_char: w.is_char,
                });
            }
            if cur.0 == u32::MAX {
                break;
            }
            let h = &arena[cur.0 as usize];
            if h.prev == u32::MAX {
                break;
            }
            cur = (h.prev, h.ent.0, h.ent.1);
        }
        segs.reverse();
        if segs.is_empty() {
            continue;
        }
        let text: String = segs.iter().map(|s| s.text.as_str()).collect();
        if !seen_text.insert(text.clone()) {
            continue;
        }
        score_by_text.insert(text.clone(), score);
        if candidates.len() < topn {
            candidates.push(TrigramPath {
                text,
                score,
                segments: segs,
            });
        }
    }

    let floor_score = candidates
        .iter()
        .map(|c| c.score)
        .fold(f32::INFINITY, f32::min);
    let floor_score = if floor_score.is_finite() {
        floor_score - 0.5
    } else {
        TRIGRAM_OOV_SCORE - 0.5
    };

    TrigramDecodeResult {
        candidates,
        score_by_text,
        floor_score,
    }
}
