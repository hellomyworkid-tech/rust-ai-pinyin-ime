//! `decoder`: 中英混合 Viterbi + Beam Search 极速解码器
//!
//! 特性：
//! 1. 束搜索（Beam Search）多路径并行寻优，耗时 `< 1ms`
//! 2. 结合上文末尾词（Context Tail Word）的跨句 Bigram 转移加成
//! 3. 结合当前应用焦点场景（`AppScene`）的垂直领域权重加成
//! 4. 破碎度惩罚（Fragmentation Penalty）防止英文词被拆成单字母简拼
//! 5. 黄金第二候选位（Guaranteed 2nd Slot）解决中英重叠短词冲突
//! 6. 智能盘古之白（Auto-Spacing）中英文边界自动空格格式化

use crate::lattice::{BilingualLattice, EdgeKind, LatticeEdge};
use crate::user_dict::UserDict;
use ime_lexicon::{CompiledLexicon, DomainTag};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::rc::Rc;

mod coherence;
mod lex_classes;
mod pool;
mod span;
mod syntax;

pub use lex_classes::{
    contains_manner_question, is_classifier_phrase, is_countable_single_noun,
    is_locative_postposition, is_non_nominal_function_or_modal_word,
    is_prepredicate_modifier_adverb, is_ungrammatical_after_classifier, is_zai_locative_target,
};
pub(crate) use coherence::{active_line_before_cursor, effective_bigram_bonus, skip_adverbial_bigram_bonus};
pub(crate) use lex_classes::{
    head_morpheme_vo_support, is_non_copula_clause_final_modifier, is_separable_vo_verb_char,
    is_vo_duration_pair, is_vo_duration_unit_candidate, is_vo_intervening_mod,
    lookup_separable_vo_bonus, reading_emission_penalty, separable_vo_bonus_from_code,
};
pub(crate) use span::{split_edge_into_syllables, split_raw_pinyin_to_char_spans};
pub(crate) use syntax::{overlapping_subcompound_support, word_pair_collocation_bonus};

use coherence::{effective_bigram_bonus_with_ranges, extract_context_tail_words};
use lex_classes::{
    context_ends_with_ba_preposition, is_chinese_numeral_word, is_clause_final_modal_particle,
    is_common_sentence_particle, is_generic_modal_or_particle, is_multi_char_unit_word,
    is_numeral_measure_phrase, is_post_head_particle, is_semantic_split_secondary_reading,
    is_single_char_measure_word, paid_isolated_char_tax,
};
use syntax::grammar_transition_bonus;

/// 单次解码流程中跨阶段共享的只读上下文
pub(super) struct DecodeContext<'a> {
    pub(super) lattice: &'a BilingualLattice,
    pub(super) lexicon: &'a CompiledLexicon,
    pub(super) user_dict: &'a UserDict,
    pub(super) scene: AppScene,
    pub(super) surrounding_context: &'a str,
    pub(super) config: &'a DecoderConfig,
    pub(super) pinned_segments: &'a std::collections::HashMap<usize, (usize, String)>,
    pub(super) t9_soft_anchors: &'a std::collections::HashMap<usize, (usize, String)>,
    pub(super) active_context: &'a str,
    pub(super) n: usize,
    pub(super) is_t9: bool,
    pub(super) context_tail: Vec<String>,
    pub(super) has_exact_whole_word: bool,
    pub(super) has_common_exact_whole_word: bool,
    /// 敲的整串字母正好是一个英文词（`apple`）。这时更长的英文词（AppleWatch）只是猜测，不能排在它前面
    pub(super) typed_english_word: bool,
}

/// 当前焦点应用程序所属场景（由 L3 系统感知层或用户设定）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppScene {
    /// 通用日常场景
    General,
    /// 代码编辑器 / IDE / 终端（VS Code, RustRover, Cursor, Terminal）
    CodeEditor,
    /// 即时通讯聊天（微信, 飞书, QQ, Telegram）
    Chat,
    /// 数学/学术论文写作（LaTeX, Overleaf, MATLAB, Mathematica）
    Academic,
    /// 正式公文/办公文档（Word, Notion）
    Document,
}

impl AppScene {
    pub fn label(self) -> &'static str {
        match self {
            Self::General => "通用日常",
            Self::CodeEditor => "代码研发 (IDE/Terminal)",
            Self::Chat => "即时通讯 (聊天)",
            Self::Academic => "学术/数学写作",
            Self::Document => "公文/文档撰写",
        }
    }

    /// 根据当前焦点应用计算词条的领域匹配奖励分
    #[inline]
    pub fn domain_boost(self, domain: DomainTag, is_english: bool) -> f32 {
        match (self, domain) {
            (Self::CodeEditor, DomainTag::Tech) => {
                if is_english {
                    1.65
                } else {
                    1.15
                }
            }
            (Self::Academic, DomainTag::Academic) => 1.85,
            (Self::Chat, DomainTag::Chat) => 1.25,
            _ => 0.0,
        }
    }
}

/// 句子中单个分词片段的起止字节范围与文本（用于支持鼠标点击任意分词块进行局部换词修改）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SegmentSpan {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub code_key: String,
}

/// 解码输出的单个候选项
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    /// 最终上屏文本（已根据盘古之白策略格式化）
    pub text: String,
    /// 匹配的拼音/英文编码展示串
    pub preedit: String,
    /// 覆盖原始输入串的字节长度（等于 `input.len()` 代表整句完全匹配候选）
    pub consumed_len: usize,
    /// L1 图解码器综合得分（越小代表基础代价越低；为方便直观展示，同时记录转换后的置信度分）
    pub l1_cost: f32,
    /// L2 AI 语境重打分后的综合得分（越大越优先）
    pub final_score: f32,
    /// 是否由 AI 语境模型提权置顶
    pub ai_boosted: bool,
    /// 候选项说明标签（如 `"[整句]"`, `"[混输]"`, `"[简拼]"`, `"[英文]"`, `"[AI 优选]"`）
    pub tag: String,
    /// 常见易读错字词的正确读音提示（如输 `hundun` 出「馄饨」时提示 `"馄 (hun) 饨 (tun)"`）；常规词为 `None`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pronunciation_hint: Option<String>,
    /// 路径由哪些词组成
    pub segments: Vec<String>,
    /// 每个分词块对应的精确输入字节区间 `(start, end)`
    pub segment_spans: Vec<SegmentSpan>,
    /// 每个独立拼音音节/英文词对应的精确输入字节区间 `(start, end)`（用于预编辑栏音节光标移动与逐音节改词/改拼音）
    pub syllable_spans: Vec<SegmentSpan>,
    /// L1 解码路径上获得的直接语料统计搭配与确定性动宾/处所奖励（供 L2 大模型仲裁区分直接语料证据与纯一元词频优势）
    #[serde(skip)]
    pub l1_colloc_bonus: f32,
    /// L1 解码路径上获得的句尾构式或间接跨词桥接推测奖励（如跨谓前成分的二跳省略中心语，与直接证据分通道独立受限融合）
    #[serde(skip)]
    pub l1_inferred_colloc_bonus: f32,
    /// `l1_colloc_bonus` 里由句式规则加上的那部分（离合词拆开「游了半小时｜泳」、谓语前的状语「先｜编译」等，都经词库核实），
    /// 比「相邻两个词常一起出现」可靠得多，裁决时单独计权
    #[serde(skip)]
    pub l1_grammar_evidence: f32,
    /// L1 路径上因使用极端不对称多音词次要读音（如 `bian'yi` → 「便宜」）产生的贝叶斯发射先验罚分（自然对数刻度，供 L2 重排扣除）
    #[serde(skip)]
    pub l1_reading_penalty: f32,
    /// 可选的零拷贝三元语言模型对数概率得分（$\log_{10} P(W \mid \text{ctx})$ 含多音词读音先验），供首帧兜底与端侧大模型联合打分
    #[serde(skip)]
    pub trigram_score: Option<f32>,
}

impl Candidate {
    /// 候选是单独一个英文词时，它的完整拼写有几个字母：和敲的一样多是敲全的词，更多是猜的长词（`apple` → AppleWatch）
    pub fn english_word_len(&self) -> Option<usize> {
        (self.segments.len() == 1 && self.text.is_ascii()).then_some(self.preedit.len())
    }
}

#[derive(Debug, Clone)]
pub(super) struct BeamState {
    pub(super) edges: Vec<Rc<LatticeEdge>>,
    pub(super) cost: f32,
    pub(super) colloc_bonus: f32,
    /// `colloc_bonus` 里由句式规则加上的部分，见 [`Candidate::l1_grammar_evidence`]
    pub(super) grammar_evidence: f32,
}

impl BeamState {
    fn last_word(&self) -> Option<&str> {
        self.edges
            .iter()
            .rev()
            .find(|e| !e.text.is_empty())
            .map(|e| e.text.as_str())
    }
}

/// 解码配置项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecoderConfig {
    pub beam_size: usize,
    /// 是否在中英文之间自动插入半角空格（盘古之白）
    pub auto_space_cjk_ascii: bool,
    /// 是否启用中英重叠短词的“黄金第二候选位”保底
    pub golden_second_slot_english: bool,
}

impl Default for DecoderConfig {
    fn default() -> Self {
        Self {
            beam_size: 28,
            auto_space_cjk_ascii: true,
            golden_second_slot_english: true,
        }
    }
}

pub struct BilingualDecoder;

impl BilingualDecoder {
    /// 在中英统一晶格图上执行 Beam Search 并合成多样化候选列表
    pub fn decode(
        lattice: &BilingualLattice,
        lexicon: &CompiledLexicon,
        user_dict: &UserDict,
        scene: AppScene,
        surrounding_context: &str,
        config: &DecoderConfig,
    ) -> Vec<Candidate> {
        Self::decode_with_pins(
            lattice,
            lexicon,
            user_dict,
            scene,
            surrounding_context,
            config,
            &std::collections::HashMap::new(),
        )
    }

    /// 支持用户在长句中手动锁定某几个位置的分词选择 (`pinned_segments: start_pos -> (end_pos, text)`)
    pub fn decode_with_pins(
        lattice: &BilingualLattice,
        lexicon: &CompiledLexicon,
        user_dict: &UserDict,
        scene: AppScene,
        surrounding_context: &str,
        config: &DecoderConfig,
        pinned_segments: &std::collections::HashMap<usize, (usize, String)>,
    ) -> Vec<Candidate> {
        let empty_anchors = std::collections::HashMap::new();
        Self::decode_with_pins_and_soft_anchors(
            lattice,
            lexicon,
            user_dict,
            scene,
            surrounding_context,
            config,
            pinned_segments,
            &empty_anchors,
        )
    }

    /// 支持分词锁定与九宫格前缀软锚定读音偏好 (`t9_soft_anchors: start_pos -> (end_pos, canonical_syllable)`)
    #[allow(clippy::too_many_arguments)]
    pub fn decode_with_pins_and_soft_anchors(
        lattice: &BilingualLattice,
        lexicon: &CompiledLexicon,
        user_dict: &UserDict,
        scene: AppScene,
        surrounding_context: &str,
        config: &DecoderConfig,
        pinned_segments: &std::collections::HashMap<usize, (usize, String)>,
        t9_soft_anchors: &std::collections::HashMap<usize, (usize, String)>,
    ) -> Vec<Candidate> {
        let n = lattice.input.len();
        if n == 0 {
            return Vec::new();
        }
        let is_t9 = crate::t9::is_t9_input(&lattice.input);
        let active_context = active_line_before_cursor(surrounding_context).trim_end();
        let context_tail = extract_context_tail_words(surrounding_context);
        let has_exact_whole_word = pinned_segments.is_empty()
            && lattice.edges_from.first().is_some_and(|edges| {
                edges
                    .iter()
                    .any(|e| e.end == n && !e.is_fuzzy && e.kind == EdgeKind::ChineseWord)
            });
        let has_common_exact_whole_word = pinned_segments.is_empty()
            && lattice.edges_from.first().is_some_and(|edges| {
                edges.iter().any(|e| {
                    e.end == n
                        && !e.is_fuzzy
                        && e.kind == EdgeKind::ChineseWord
                        && e.base_cost < 13.0
                })
            });
        let typed_english_word = !is_t9
            && pinned_segments.is_empty()
            && lattice
                .edges_from
                .first()
                .is_some_and(|edges| edges.iter().any(|e| e.end == n && e.kind == EdgeKind::EnglishWord));
        let ctx = DecodeContext {
            lattice,
            lexicon,
            user_dict,
            scene,
            surrounding_context,
            config,
            pinned_segments,
            t9_soft_anchors,
            active_context,
            n,
            is_t9,
            context_tail,
            has_exact_whole_word,
            has_common_exact_whole_word,
            typed_english_word,
        };

        let full_states = run_beam_search(&ctx);
        let (mut candidates, mut seen_surface) = pool::collect_full_candidates(&ctx, full_states);
        coherence::apply_topic_predicate_coherence(&ctx, &mut candidates);
        let unpinned_start = pool::compute_unpinned_start(&ctx);
        let alt_sentences =
            pool::filter_and_diversify_sentences(&ctx, &mut candidates, &mut seen_surface);
        let (min_beam_score, max_beam_cost) = pool::append_prefix_and_fallback_candidates(
            &ctx,
            &mut candidates,
            &mut seen_surface,
            unpinned_start,
            alt_sentences,
        );
        pool::apply_post_ranking_policies(&ctx, &mut candidates, min_beam_score, max_beam_cost);
        candidates
    }
}

/// 在晶格图上执行前向拓扑序 Beam Search，返回到达句尾 `ctx.n` 的全部完整路径状态
fn run_beam_search(ctx: &DecodeContext<'_>) -> Vec<BeamState> {
    let lattice = ctx.lattice;
    let typed = lattice.typed();
    let lexicon = ctx.lexicon;
    let user_dict = ctx.user_dict;
    let scene = ctx.scene;
    let config = ctx.config;
    let pinned_segments = ctx.pinned_segments;
    let n = ctx.n;
    let is_t9 = ctx.is_t9;
    let context_tail = &ctx.context_tail;
    let has_exact_whole_word = ctx.has_exact_whole_word;
    let has_common_exact_whole_word = ctx.has_common_exact_whole_word;
    let eff_beam_size = if is_t9 {
        if n > 14 {
            config.beam_size.max(40)
        } else {
            config.beam_size.max(48)
        }
    } else {
        config.beam_size
    };
    // T9 模式下，同一字节区间可能对应多个完全不同的拼音读音（如 `62226` 同属 `na'ban[那般]` 与 `na'bao[拿包]`），
    // 按 `(start, end, code_key)` 建表查询“当前读音自身是否有高频精确整词”，杜绝其他重码读音误关本读音的语法与搭配补偿
    let t9_common_word_keys: HashSet<(usize, usize, String)> = if is_t9 {
        let mut set = HashSet::new();
        for (s, edges) in lattice.edges_from.iter().enumerate() {
            for e in edges {
                if !e.is_fuzzy && e.kind == EdgeKind::ChineseWord && e.base_cost < 13.0 {
                    set.insert((s, e.end, e.code_key.clone()));
                }
            }
        }
        set
    } else {
        HashSet::new()
    };
    let context_has_ba = context_ends_with_ba_preposition(&context_tail);
    let mut beams: Vec<Vec<BeamState>> = vec![Vec::new(); n + 1];
    let mut beam_best_cost: Vec<f32> = vec![f32::INFINITY; n + 1];
    beams[0].push(BeamState {
        edges: Vec::new(),
        cost: 0.0,
        colloc_bonus: 0.0,
        grammar_evidence: 0.0,
    });
    beam_best_cost[0] = 0.0;

    for i in 0..n {
        if beams[i].is_empty() {
            continue;
        }
        // 在拓扑序到达位置 i 时，对 beams[i] 执行一次排序 + 提前终止去重剪枝：
        // 收满 eff_beam_size 条去重路径即刻停止，避免为数千条被丢弃的尾部路径做无意义的 String 拼接与哈希
        if beams[i].len() > 1 {
            beams[i].sort_by(|a, b| {
                a.cost
                    .partial_cmp(&b.cost)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            // 记录每个表面前缀已保留的首条路径末词音节数：
            // 默认按表面前缀去重（避免双字词「去那」被拆成双单字「去+那」后借 `pair_relief` 反超正常双字词「去拿糖」）；
            // 仅当首条路径末尾是 ≥3 音节预组短语（如 `["他", "不想让"]`、`["我", "是", "不想让"]`）时，
            // 额外保留 1 条末词为单音节的组合路径（`["他不想", "让"]`、`["我是", "不想", "让"]`），
            // 防止预组三字词或次优二音节尾（`["他不", "想让"]`）抹杀末尾单字动词的马尔可夫搭配状态（如 `bg("让", "娃") = 2.07`）。
            let mut surface_first_last_syls: std::collections::HashMap<String, usize> =
                std::collections::HashMap::with_capacity(eff_beam_size * 2);
            let mut kept: Vec<BeamState> = Vec::with_capacity(eff_beam_size + 4);
            if is_t9 {
                // T9 两级读音多样化剪枝（零堆分配 FNV-1a 复合键）：
                // - 第一级（每读音键前 2/3 席）优先入束直至 `eff_beam_size`，保证不同读音路径都能至少拿到席位
                //   （如 `gai` 同时保留「该/改」，`za` 保留「咋」，不被高频读音饿死）；
                // - 第二级（单字第二级上限 6 席、多字 5 席）按代价补满 `eff_beam_size`，仍不足再用 `deferred` 补齐；
                // - 满束后额外允许最多 `T9_NEAR_BEST_EXTRA` 条距最优代价在 `T9_NEAR_BEST_MARGIN` 内的剩余 `tier2` 状态入束，
                //   在严格保留第一级全部读音多样性的前提下，救回被高代价生僻读音挤出束的低代价同音单字（如「帮我带+杯」）；
                // - 单音节边把前驱非空边的 `(prev.start, prev.code_key)` 纳入复合键，防止句中/句末单字单桶坍缩。
                let mut per_reading: std::collections::HashMap<(usize, usize, u64), u8> =
                    std::collections::HashMap::with_capacity(eff_beam_size * 2);
                let mut tier2: Vec<BeamState> = Vec::with_capacity(eff_beam_size);
                let mut deferred: Vec<BeamState> = Vec::new();
                for st in beams[i].drain(..) {
                    let mut rev_ne = st.edges.iter().rev().filter(|e| !e.text.is_empty());
                    let last_non_empty = rev_ne.next();
                    let prev_non_empty = rev_ne.next();
                    let last_syls = last_non_empty.map_or(0, |e| e.syllable_count);
                    let joined: String = st.edges.iter().map(|e| e.text.as_str()).collect();
                    match surface_first_last_syls.get(&joined).copied() {
                        None => {
                            surface_first_last_syls.insert(joined, last_syls);
                        }
                        Some(first_syls)
                            if last_syls == 1
                                && (first_syls >= 3
                                    || (first_syls == 2
                                        && joined.chars().count() >= 3
                                        && prev_non_empty.is_some_and(|pe| pe.syllable_count >= 2))) =>
                        {
                            surface_first_last_syls.insert(joined, 0);
                        }
                        Some(_) => continue,
                    }
                    let (key, tier1_cap, cap) = match last_non_empty {
                        Some(e) if e.syllable_count <= 1 => {
                            let (ps, pk) = prev_non_empty
                                .map_or((0usize, ""), |pe| (pe.start, pe.code_key.as_str()));
                            ((ps, e.start, fnv1a_pair(pk, &e.code_key)), 2u8, 6u8)
                        }
                        Some(e) => ((0usize, e.start, fnv1a_pair("", &e.code_key)), 3u8, 5u8),
                        None => ((0usize, 0usize, 0u64), 2u8, 4u8),
                    };
                    let cnt = per_reading.entry(key).or_insert(0);
                    if *cnt < tier1_cap {
                        *cnt += 1;
                        kept.push(st);
                        if kept.len() >= eff_beam_size {
                            break;
                        }
                    } else if *cnt < cap {
                        *cnt += 1;
                        if tier2.len() < eff_beam_size {
                            tier2.push(st);
                        }
                    } else if deferred.len() < eff_beam_size {
                        deferred.push(st);
                    }
                }
                let take = eff_beam_size.saturating_sub(kept.len()).min(tier2.len());
                let rest_tier2 = tier2.split_off(take);
                if take > 0 {
                    kept.extend(tier2);
                }
                if kept.len() < eff_beam_size && !deferred.is_empty() {
                    kept.extend(deferred.into_iter().take(eff_beam_size - kept.len()));
                }
                if !kept.is_empty() && !rest_tier2.is_empty() {
                    const T9_NEAR_BEST_MARGIN: f32 = 4.5;
                    const T9_NEAR_BEST_EXTRA: usize = 4;
                    let best = kept.iter().map(|s| s.cost).fold(f32::INFINITY, f32::min);
                    let mut extra: Vec<BeamState> = rest_tier2
                        .into_iter()
                        .filter(|s| s.cost <= best + T9_NEAR_BEST_MARGIN)
                        .collect();
                    extra.sort_by(|a, b| {
                        a.cost
                            .partial_cmp(&b.cost)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    kept.extend(extra.into_iter().take(T9_NEAR_BEST_EXTRA));
                }
                kept.sort_by(|a, b| {
                    a.cost
                        .partial_cmp(&b.cost)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            } else {
                for st in beams[i].drain(..) {
                    let last_syls = st
                        .edges
                        .iter()
                        .rev()
                        .find(|e| !e.text.is_empty())
                        .map_or(0, |e| e.syllable_count);
                    let joined: String = st.edges.iter().map(|e| e.text.as_str()).collect();
                    let accept = match surface_first_last_syls.get(&joined).copied() {
                        None => {
                            surface_first_last_syls.insert(joined, last_syls);
                            true
                        }
                        Some(first_syls)
                            if last_syls == 1
                                && (first_syls >= 3
                                    || (first_syls == 2
                                        && joined.chars().count() >= 3
                                        && st
                                            .edges
                                            .iter()
                                            .rev()
                                            .filter(|e| !e.text.is_empty())
                                            .nth(1)
                                            .is_some_and(|pe| pe.syllable_count >= 2))) =>
                        {
                            surface_first_last_syls.insert(joined, 0);
                            true
                        }
                        Some(_) => false,
                    };
                    if accept {
                        kept.push(st);
                        if kept.len() >= eff_beam_size {
                            break;
                        }
                    }
                }
            }
            beams[i] = kept;
        }
        let current_states = std::mem::take(&mut beams[i]);
        let pin_at_i = pinned_segments.get(&i);
        if let Some(&(pin_end, ref pin_text)) = pin_at_i {
            if pin_end > i && pin_end <= n {
                // 优先复用晶格图中同起止区间的带音节分隔符 code_key（如 "shi'yong"）；
                // 单字锁定（如在长句 `dongyue` 中锁定单字「岳」）绝不能借用双音节强拆边 `yu'e` 的 code_key
                let pin_char_cnt = pin_text.chars().count();
                let matched_code_key = lattice.edges_from[i]
                    .iter()
                    .find(|e| e.end == pin_end && e.text == *pin_text)
                    .or_else(|| {
                        (!pin_text.is_ascii() && pin_char_cnt >= 2).then(|| {
                            lattice.edges_from[i].iter().find(|e| {
                                e.end == pin_end
                                    && e.code_key.contains('\'')
                                    && e.syllable_count == pin_char_cnt
                            })
                        })?
                    })
                    .map(|e| e.code_key.clone())
                    .unwrap_or_else(|| lattice.input[i..pin_end].to_string());

                let is_ascii = pin_text.is_ascii();
                let pinned_edge = Rc::new(LatticeEdge {
                    start: i,
                    end: pin_end,
                    text: pin_text.clone(),
                    code_key: matched_code_key,
                    syllable_count: if is_ascii { 1 } else { ((pin_end - i) / 2).max(1) },
                    kind: if is_ascii {
                        EdgeKind::EnglishWord
                    } else {
                        EdgeKind::ChineseWord
                    },
                    domain: DomainTag::General,
                    base_cost: 0.1,
                    is_fuzzy: false,
                    pronunciation_hint: None,
                });
                for state in &current_states {
                    let mut next_edges = state.edges.clone();
                    next_edges.push(Rc::clone(&pinned_edge));
                    let new_cost = state.cost + 0.1;
                    if new_cost < beam_best_cost[pin_end] {
                        beam_best_cost[pin_end] = new_cost;
                    }
                    beams[pin_end].push(BeamState {
                        edges: next_edges,
                        cost: new_cost,
                        colloc_bonus: state.colloc_bonus,
                        grammar_evidence: state.grammar_evidence,
                    });
                }
                continue;
            }
        }

        // 合并该位置 i 的静态晶格边与用户记忆自造词边
        let mut edges_at_i = lattice.edges_from[i].clone();
        if i == 0 && !context_tail.is_empty() {
            crate::lattice::rescue_start_edges_with_context(
                typed,
                lexicon,
                &context_tail,
                &mut edges_at_i,
            );
        }

        if !is_t9 && !user_dict.records.is_empty() {
            for end_pos in (i + 1)..=n.min(i + 24) {
                let raw_slice = &lattice.input[i..end_pos];
                // 单音节记忆（如曾在某句中把 `de` 选成「得」）只在用户单独输入该音节时生效，
                // 绝不注入到长句中间，否则会把所有句子里的「的」都替换成「得」
                let is_whole_input = i == 0 && end_pos == n;
                if !is_whole_input && typed.is_lone_syllable(i, end_pos) {
                    continue;
                }
                let Some(typed_slice) = typed.slice(i, end_pos) else {
                    continue;
                };
                let mut user_recs = typed_slice.user_records(user_dict);
                if is_whole_input {
                    let initial_count = typed.initial_count();
                    for jrec in typed
                        .user_records_by_initials(user_dict)
                        .into_iter()
                        // 晶格图仅注入与简拼长度一致的精确简拼词（如 `wzj -> 文摘集`）；
                        // 更长词组的简拼前缀联想（如 `ssm -> 是什么印章`、`wzj -> 文摘集合`）交由末尾以 `[记忆联想]` 温和补位，绝不抢占首位或破坏音节切分
                        .filter(|r| r.text.is_ascii() || r.text.chars().count() == initial_count)
                        // 敲的已经是完整的英文词：以前用过的更长的词（敲 `git`，用过 GitHub）不当成敲的这个词，
                        // 由 `apply_post_ranking_policies` 放在后面
                        .chain(
                            typed
                                .user_records_by_beginning(user_dict)
                                .into_iter()
                                .filter(|r| !(ctx.typed_english_word && r.text.is_ascii())),
                        )
                    {
                        if !user_recs.iter().any(|r| r.text == jrec.text) {
                            user_recs.push(jrec);
                        }
                    }
                }
                if user_recs.is_empty() {
                    continue;
                }
                // 普通英文词只管敲全的那串字母，由 `apply_post_ranking_policies` 排到首位
                for urec in user_recs.into_iter().filter(|r| !r.typed_word).take(4) {
                    let char_cnt = urec.text.chars().count();
                    let matched_code_key = (!urec.text.is_ascii() && char_cnt >= 2)
                        .then(|| {
                            edges_at_i
                                .iter()
                                .find(|e| {
                                    e.end == end_pos
                                        && e.code_key.contains('\'')
                                        && e.syllable_count == char_cnt
                                })
                                .map(|e| e.code_key.clone())
                        })
                        .flatten()
                        .unwrap_or_else(|| raw_slice.to_string());
                    // 晶格图内部仅注入 <= 4 字的词汇级用户记忆（如人名「武增吉」、专有名词「文摘集」），
                    // 5 字及以上的长短语/整句交由末尾 User Memory Top Promotion 处理，避免将多段整句坍缩成单段而丢失递进前缀候选
                    if char_cnt > 4 && !urec.text.is_ascii() {
                        continue;
                    }
                    // 长句内部（`!is_whole_input`）仅将用户主动改选/自造的词条（`explicit_count > 0`）作为 `base_cost = 4.8` 子词边注入，
                    // 防止用户仅按默认展示顺手点选过的两段前缀（如 `尾部偶尔`，`explicit_count == 0`）变身 4.8 分超强整词锁死后续长句。
                    if !is_whole_input && urec.explicit_count == 0 {
                        continue;
                    }
                    if urec.dynamic_score >= 4.5
                        || urec.commit_count >= 2
                        || (is_whole_input && urec.code_key != raw_slice && urec.commit_count >= 1)
                    {
                        // 若晶格图中该区间已存在同名非纠错边（如常用词「怎么」「时候」「选词」已在词库中），
                        // 绝不重复塞入 `base_cost = 0.15` 的幽灵边（否则再叠加下方 `user_boost` 会产生负数代价，
                        // 导致两个被用过的 2 字词拼出负数代价而压垮 4 字成语/词组如「怎么回事」）。
                        if edges_at_i
                            .iter()
                            .any(|e| !e.is_fuzzy && e.end == end_pos && e.text == urec.text)
                        {
                            continue;
                        }
                        let is_ascii = urec.text.is_ascii();
                        let hint = crate::corrector::lookup_hint_flat(raw_slice, &urec.text);
                        edges_at_i.push(LatticeEdge {
                            start: i,
                            end: end_pos,
                            text: urec.text,
                            code_key: matched_code_key.clone(),
                            kind: if is_ascii {
                                EdgeKind::EnglishWord
                            } else if char_cnt >= 2 || urec.code_key.len() > 3 {
                                EdgeKind::ChineseWord
                            } else {
                                EdgeKind::ChineseChar
                            },
                            base_cost: if is_whole_input { 3.2 } else { 4.8 },
                            domain: DomainTag::General,
                            syllable_count: if is_ascii { 1 } else { char_cnt.max(1) },
                            is_fuzzy: false,
                            pronunciation_hint: hint,
                        });
                    }
                }
            }
        }

        // 预计算当前位置 i 各路径末词的 0a2 音节 Trie 前缀节点（≤ 40 项），避免对每条后继边重复从根节点走 2 次 Trie
        let syl_trie = lexicon.syllable_trie();
        let mut prev_0a2_sep: std::collections::HashMap<&str, Option<u32>> =
            std::collections::HashMap::with_capacity(current_states.len());
        for st in &current_states {
            if let Some(prev_e) = st.edges.iter().rev().find(|e| !e.text.is_empty()) {
                if !prev_e.is_fuzzy
                    && prev_e.kind == EdgeKind::ChineseWord
                    && prev_e.syllable_count == 2
                    && !prev_e.text.is_ascii()
                {
                    let prev_code = prev_e.code_key.trim_matches('\'');
                    if !prev_code.is_empty() {
                        prev_0a2_sep.entry(prev_code).or_insert_with(|| {
                            syl_trie
                                .advance_node(0, prev_code)
                                .and_then(|nd1| syl_trie.advance_node(nd1, "'"))
                        });
                    }
                }
            }
        }
        // 将 current_states 中全部不重复的 prev_word（通常仅 10–25 个）映射为稠密下标 0..U，
        // 一次性预计算各自的二元区间与词类标签，并用扁平 Vec 缓存替代内层 4 个 SipHash HashMap（100% 等价，零精度损失）
        struct PrevWordMeta<'a> {
            word: &'a str,
            bg_range: std::ops::Range<u32>,
            is_prepred: bool,
            is_numeral: bool,
            is_num_meas: bool,
            is_single_meas: bool,
        }
        let mut prev_metas: Vec<PrevWordMeta<'_>> = Vec::with_capacity(current_states.len());
        let mut prev_bg_ranges: std::collections::HashMap<&str, std::ops::Range<u32>> =
            std::collections::HashMap::with_capacity(current_states.len() * 2);
        let mut state_prev_id: Vec<Option<usize>> = Vec::with_capacity(current_states.len());
        for st in &current_states {
            let pw = st.last_word().unwrap_or("");
            if pw.is_empty() {
                state_prev_id.push(None);
                continue;
            }
            let uid = if let Some(pos) = prev_metas.iter().position(|m| m.word == pw) {
                pos
            } else {
                let bg_range = if lexicon.bigram_count() > 0 {
                    let r = lexicon.bigram_range(pw);
                    prev_bg_ranges.insert(pw, r.clone());
                    if !pw.is_ascii() {
                        let mut it = pw.chars();
                        if let (Some(c1), Some(c2), None) = (it.next(), it.next(), it.next()) {
                            if matches!(c2, '了' | '过' | '完' | '着') {
                                let stem = &pw[..c1.len_utf8()];
                                prev_bg_ranges
                                    .entry(stem)
                                    .or_insert_with(|| lexicon.bigram_range(stem));
                            }
                            let tail = &pw[c1.len_utf8()..];
                            prev_bg_ranges
                                .entry(tail)
                                .or_insert_with(|| lexicon.bigram_range(tail));
                        } else if pw == "整" {
                            prev_bg_ranges
                                .entry("弄")
                                .or_insert_with(|| lexicon.bigram_range("弄"));
                            prev_bg_ranges
                                .entry("搞")
                                .or_insert_with(|| lexicon.bigram_range("搞"));
                        }
                    }
                    r
                } else {
                    0..0
                };
                let idx = prev_metas.len();
                prev_metas.push(PrevWordMeta {
                    word: pw,
                    bg_range,
                    is_prepred: is_prepredicate_modifier_adverb(pw),
                    is_numeral: is_chinese_numeral_word(pw),
                    is_num_meas: is_numeral_measure_phrase(pw),
                    is_single_meas: is_single_char_measure_word(pw),
                });
                idx
            };
            state_prev_id.push(Some(uid));
        }
        let num_prev = prev_metas.len();
        let mut edge_bg_slots: Vec<Option<(f32, f32)>> = vec![None; num_prev];
        let mut edge_user_bg_slots: Vec<Option<f32>> = vec![None; num_prev];
        let mut edge_colloc_slots: Vec<Option<f32>> = vec![None; num_prev];
        let mut edge_0a2_cache: std::collections::HashMap<(&str, &str), f32> =
            std::collections::HashMap::with_capacity(num_prev);
        let mut edge_0c2_cache: std::collections::HashMap<(&str, &str), Option<f32>> =
            std::collections::HashMap::with_capacity(num_prev);
        for edge_val in edges_at_i {
            let edge_rc = Rc::new(edge_val);
            let edge: &LatticeEdge = edge_rc.as_ref();
            // 禁止任何未锁定边跨越或侵入已锁定的区间 [p_start, p_end)
            let overlaps_pin = pinned_segments
                .iter()
                .any(|(&p_start, &(p_end, _))| edge.start < p_end && edge.end > p_start);
            if overlaps_pin {
                continue;
            }

            if edge.text.is_empty() {
                // 分隔符空边
                for state in &current_states {
                    if state.cost < beam_best_cost[edge.end] {
                        beam_best_cost[edge.end] = state.cost;
                    }
                    let mut next_edges = state.edges.clone();
                    next_edges.push(Rc::clone(&edge_rc));
                    beams[edge.end].push(BeamState {
                        edges: next_edges,
                        cost: state.cost,
                        colloc_bonus: state.colloc_bonus,
                        grammar_evidence: state.grammar_evidence,
                    });
                }
                continue;
            }

            edge_bg_slots.fill(None);
            edge_user_bg_slots.fill(None);
            edge_colloc_slots.fill(None);
            edge_0a2_cache.clear();
            edge_0c2_cache.clear();

            // 按边惰性缓存 (d) 话题前置逆序回退区间：仅在真触发逆序查询时定位一次，避免为未触发的边做无用全表二分
            let mut edge_rev_range_lazy: Option<Option<(&str, std::ops::Range<u32>)>> = None;
            let edge_is_multi_unit = is_multi_char_unit_word(&edge.text);
            let edge_is_single_meas = is_single_char_measure_word(&edge.text);

            // 预先计算仅依赖 edge 的静态与个人词频代价（无需在 28 个 BeamState 上重复计算 28 次）
            let mut edge_step_cost = edge.base_cost;

            // 个人动态记忆词频加成（Time-Decay User Boost）：
            // 1) 整串完全匹配的词条（`edge_is_whole`）享受完整个人记忆提权；
            // 2) 多段长句内部的局部子词块（`!edge_is_whole`）严格区分「主动改选记忆（`explicit_choice_count > 0`）」与
            //    「空格被动接受首选（`explicit_choice_count == 0`）」：日常按空格输入高频虚词（如「不是」「没有」「可以」「同时」）
            //    仅代表未反对默认首选，在长句内部只给温和熟词加权（`<= 0.85`），防止高频虚词凭累积 `4.5` 分被动习惯加成
            //    压垮语境实词（如「胃部偶尔不适」被压成「胃部偶尔不是」甚至将「不适」挤出大模型候选池）；
            //    而用户主动点选教过的专名/偏好词（如人名、特定同音词）在长句内部仍享受最高 `4.5` 分提权；
            // 3) 若整串本身已是词库中的精确词组（`has_exact_whole_word`，如 `zenmehuishi` -> `怎么回事`），
            //    同样严格限制内部局部子词块的历史词频加成；任何子词块扣减后的基础代价设有正数下界（`>= 1.2`）。
            let raw_input_slice = &lattice.input[edge.start..edge.end];
            let edge_is_whole = edge.start == 0 && edge.end == n;
            let (raw_boost, lookup_edge_code) = edge_user_boost(user_dict, edge, raw_input_slice, edge_is_whole, is_t9);
            if edge_is_whole {
                // T9 模式下区分单次语境改选与多次跨语境习惯：
                // 同一上文由 session 层的 `[记忆·上文]` 立即置顶；不同上文下仅给温和词频加权，不让单次改选强抢高频词
                // 分段输入时，刚接受过一次的默认整词不应压过新上文所需的组合。
                // 仅在有上文且确有记忆时查次数，主动改选和稳定习惯沿用原权重。
                let weak_accept = !is_t9
                    && !context_tail.is_empty()
                    && raw_boost > 0.0
                    && user_dict.commit_count(raw_input_slice, &edge.text) == 1
                    && user_dict.explicit_choice_count(raw_input_slice, &edge.text) == 0;
                let whole_cap = if weak_accept {
                    0.6
                } else if is_t9 && !context_tail.is_empty() {
                    let exp_cnt = user_dict.explicit_choice_count(&edge.code_key, &edge.text);
                    if exp_cnt >= 2 { WHOLE_WORD_MEMORY_MAX } else { 4.2 }
                } else {
                    WHOLE_WORD_MEMORY_MAX
                };
                let user_boost = raw_boost.min(whole_cap);
                edge_step_cost = (edge_step_cost - user_boost).max(0.15);
            } else if edge.syllable_count <= 1 && edge.kind == EdgeKind::ChineseChar {
                let user_boost = (raw_boost * 0.1).min(0.6);
                edge_step_cost = (edge_step_cost - user_boost).max(1.8);
            } else if has_exact_whole_word {
                let user_boost = (raw_boost * 0.2).min(0.9);
                edge_step_cost = (edge_step_cost - user_boost).max(2.2);
            } else {
                let user_boost = in_sentence_user_boost(
                    user_dict,
                    raw_input_slice,
                    &edge.code_key,
                    &edge.text,
                    lookup_edge_code,
                    raw_boost,
                );
                edge_step_cost = (edge_step_cost - user_boost).max(1.2);
            }

            // 应用焦点场景领域加成
            let is_eng = matches!(
                edge.kind,
                EdgeKind::EnglishWord
                    | EdgeKind::EnglishPrefixCompletion
                    | EdgeKind::EnglishRaw
            );
            edge_step_cost -= scene.domain_boost(edge.domain, is_eng);

            // 破碎度与跨步惩罚：每多切分一段施加微小的步长惩罚，鼓励长词整体匹配而非单字碎片拼接。
            // 对长句中非虚词/非语法助词的孤立单字（如「不能急+一」「载入+突」「可以+乐」）施加更高碎片惩罚，
            // 避免「3字词+孤立单字」抢占正常的「2字词+2字词」（如「不能+记忆」「在+如图」）。
            // 注意：若多音节词条实为无隔音符强拆单个合法音节（如 `jie -> ji'e 饥饿`、`yue -> yu'e 余额`），
            // 其在输入串上与单音节汉字跨越完全相同的区间，不能享受多音节跨步折扣（否则在 `sijie`/`dongyue` 中会反超单字 2.70 分）。
            let edge_splits_single_syl = edge.kind == EdgeKind::ChineseWord
                && edge.syllable_count >= 2
                && typed.is_single_syllable(edge.start, edge.end);
            let step_transition_penalty = match edge.kind {
                EdgeKind::ChineseWord if !edge_splits_single_syl => 0.55,
                EdgeKind::EnglishWord => 0.65,
                EdgeKind::ChineseChar | EdgeKind::ChineseWord => {
                    // 并列/转折连词（而/但/并/与/或）不能在句尾独立收束（杜绝 `*三体而`/`*哪吒而`/`*封神而` 凭虚词折扣压过 `三体二`/`哪吒二`）；
                    // 单独出现在句尾的孤立单字连词「而」无法独立成句，再补轻微句尾惩罚使「二」自然领先（句中「…而…」不受影响）。
                    let is_non_final_conj = edge.end == n
                        && edge.start > 0
                        && matches!(edge.text.as_str(), "而" | "但" | "并" | "与" | "或");
                    let allow_particle_discount = is_common_sentence_particle(&edge.text)
                        && !is_non_final_conj
                        && !(edge.start == 0
                            && edge.end < n
                            && (is_clause_final_modal_particle(&edge.text)
                                || (context_tail.is_empty() && is_post_head_particle(&edge.text))));
                    if edge_is_whole || allow_particle_discount {
                        1.75
                    } else if edge.end == n && edge.start > 0 && edge.text == "而" {
                        4.70
                    } else {
                        3.25
                    }
                }
                EdgeKind::AbbrevPinyin => 1.50,
                EdgeKind::EnglishPrefixCompletion => 1.20,
                EdgeKind::EnglishRaw => 1.60,
            };
            edge_step_cost += step_transition_penalty;
            if is_t9 && !ctx.t9_soft_anchors.is_empty() {
                edge_step_cost += t9_soft_anchor_penalty(&lattice.input, edge, ctx.t9_soft_anchors);
            }

            let t9_prune_limit = if is_t9
                && edge.end < n
                && beams[edge.end].len() >= eff_beam_size
                && beam_best_cost[edge.end].is_finite()
            {
                // 保守下界剪枝：current_states 已按 state.cost 升序排列；单步最大可能语法+搭配奖励不超过 16.0，
                // 若即使加上 16.0 仍落后该位置最优路径 12.0 分以上，后续更贵的 state 同样不可能入束
                Some(beam_best_cost[edge.end] + 28.0)
            } else {
                None
            };

            for (st_idx, state) in current_states.iter().enumerate() {
                if let Some(limit) = t9_prune_limit {
                    if state.cost + edge_step_cost > limit {
                        break;
                    }
                }
                let prev_uid = state_prev_id[st_idx];
                let prev_meta = prev_uid.map(|u| &prev_metas[u]);
                let prev_word = prev_meta
                    .map(|m| m.word)
                    .or_else(|| {
                        context_tail
                            .iter()
                            .find(|ctx_w| word_pair_collocation_bonus(ctx_w, edge) != 0.0)
                            .or_else(|| context_tail.last())
                            .map(|s| s.as_str())
                    })
                    .unwrap_or("");

                // 跨词/跨语种二元语法加成（含光标前上文末尾词对当前句首词的转移加成；按稠密 prev_uid 扁平缓存，零 SipHash）
                let user_bg = if user_dict.user_bigrams.is_empty() || prev_word.is_empty() {
                    0.0
                } else {
                    let raw_ubg = if let Some(uid) = prev_uid {
                        if let Some(v) = edge_user_bg_slots[uid] {
                            v
                        } else {
                            let v = user_dict.bigram_boost(prev_word, &edge.text);
                            edge_user_bg_slots[uid] = Some(v);
                            v
                        }
                    } else {
                        user_dict.bigram_boost(prev_word, &edge.text)
                    };
                    if has_exact_whole_word && !edge_is_whole {
                        (raw_ubg * 0.25).min(0.8)
                    } else {
                        raw_ubg
                    }
                };
                // 异音异义型极端不对称多音词的次要生僻读音（如 `da'zhao` → 「打着」、`bian'yi` → 「便宜」）：
                // 仅按汉字索引的静态词库二元表反映的是主读音搭配（`dǎ zhe`、`pián yi`），绝不授予错误读音 L1/L2 二元加分。
                let edge_is_semantic_split_sec = !edge.is_fuzzy
                    && is_semantic_split_secondary_reading(&edge.text, &edge.code_key);
                let (raw_lex_bg, direct_lex_bg) = if edge_is_semantic_split_sec {
                    (0.0, 0.0)
                } else if state.edges.is_empty() {
                    (
                        if prev_word.is_empty() {
                            0.0
                        } else {
                            lexicon.bigram_bonus(prev_word, &edge.text)
                        },
                        0.0,
                    )
                } else if let Some(uid) = prev_uid {
                    if let Some(cached) = edge_bg_slots[uid] {
                        cached
                    } else {
                        let raw = lexicon.bigram_bonus_in_range(
                            &prev_metas[uid].bg_range,
                            prev_word.len(),
                            &edge.text,
                        );
                        let eff = effective_bigram_bonus_with_ranges(
                            lexicon,
                            prev_word,
                            &edge.text,
                            raw,
                            Some(&prev_bg_ranges),
                            &mut edge_rev_range_lazy,
                            edge.end == n,
                        );
                        let pair = (raw, eff);
                        edge_bg_slots[uid] = Some(pair);
                        pair
                    }
                } else {
                    (0.0, 0.0)
                };
                let mut bg_bonus = direct_lex_bg + user_bg;
                let mut step_colloc = if is_generic_modal_or_particle(prev_word) {
                    0.0
                } else {
                    direct_lex_bg
                };
                // T9 下按「当前路径自身读音」判定是否存在覆盖整串的高频整词，避免重码整词（写到/麻烦/那般/没钱）
                // 误杀另一读音的组合短语（这单/那单/拿包/拿票/没票/游了半小时泳/麻烦死了）
                let effective_has_common_whole = if is_t9 {
                    if has_common_exact_whole_word
                        && edge.end == n
                        && !state.edges.is_empty()
                        && state.edges.len() <= 5
                    {
                        let mut combined_key = String::new();
                        for pe in &state.edges {
                            if pe.text.is_empty() {
                                continue;
                            }
                            if !combined_key.is_empty() {
                                combined_key.push('\'');
                            }
                            combined_key.push_str(pe.code_key.trim_matches('\''));
                        }
                        if !combined_key.is_empty() {
                            combined_key.push('\'');
                        }
                        combined_key.push_str(edge.code_key.trim_matches('\''));
                        t9_common_word_keys.contains(&(0, n, combined_key))
                    } else {
                        false
                    }
                } else {
                    has_common_exact_whole_word
                };
                if state.edges.is_empty() && !edge_is_semantic_split_sec {
                    let mut best_ctx_colloc = 0.0f32;
                    for ctx_w in context_tail {
                        let raw_ctx_bg = effective_bigram_bonus(lexicon, ctx_w, &edge.text);
                        // 当上文长度 >= 2 字时，1 字窗口 `ctx_w` 可能是从双字词末尾撕裂出的黏着语素
                        // （如上文「随便」切出单字「便」撞上古白话 `bg("便", "杀") = 1.266`）：
                        // 对「撕裂单字尾 -> 句首单字边」做温和折减，避免越过 1.2 阈值误触发单字步长减免，
                        // 同时保留「尾款 -> 付」（2 字窗口）与「晚饭吃 -> 菜花」（双字词边）的完整加成。
                        let ctx_bg = if edge.kind == EdgeKind::ChineseChar
                            && ctx_w.chars().count() == 1
                            && context_tail.len() >= 2
                        {
                            raw_ctx_bg * 0.45
                        } else {
                            raw_ctx_bg
                        };
                        bg_bonus = bg_bonus.max(ctx_bg);
                        // 与句内路径保持完全一致：纯情态/虚词/结构助词窗口（如 `需要/可以/的/了`）参与 L1 转移代价，
                        // 但不作为直接搭配护盾渗入 L2 `l1_colloc_bonus`（杜绝连打与分段输入不一致）。
                        if !is_generic_modal_or_particle(ctx_w) {
                            best_ctx_colloc = best_ctx_colloc.max(ctx_bg);
                        }
                    }
                    step_colloc = step_colloc.max(best_ctx_colloc);
                } else if !effective_has_common_whole
                    && prev_meta.is_some_and(|m| m.is_prepred)
                {
                    // 跨谓词前状语副词（`S + Adv + P`，如「胃部 + 偶尔 + 不适」「身体 + 偶尔 + 不适」「睡眠 + 严重 + 不足」）
                    // 二元语法与四字复合词穿透：恢复被中间状语副词截断的主谓/偏正强统计搭配 `bg(S, P)`；
                    // 若相邻 `Adv -> P` 自身已有正二元加成（如 `已经 -> 完成`），按插值扣除重叠部分，杜绝双重计分。
                    let mut non_empty_rev = state.edges.iter().rev().filter(|e| !e.text.is_empty());
                    if let Some(adv_e) = non_empty_rev.next() {
                        let adv_full_pinyin = !adv_e.is_fuzzy
                            && adv_e.kind == EdgeKind::ChineseWord
                            && adv_e.code_key.bytes().filter(|&b| b != b'\'').count()
                                == adv_e.end.saturating_sub(adv_e.start);
                        if adv_full_pinyin {
                            let mut skip_bg = 0.0f32;
                            if let Some(earlier_e) = non_empty_rev.next() {
                                let earlier_full = !earlier_e.is_fuzzy
                                    && earlier_e.kind == EdgeKind::ChineseWord
                                    && earlier_e.code_key.bytes().filter(|&b| b != b'\'').count()
                                        == earlier_e.end.saturating_sub(earlier_e.start);
                                if earlier_full {
                                    skip_bg = skip_adverbial_bigram_bonus(
                                        lexicon,
                                        &earlier_e.text,
                                        Some(&earlier_e.code_key),
                                        &adv_e.text,
                                        edge,
                                    );
                                }
                            } else {
                                for ctx_w in context_tail {
                                    skip_bg = skip_bg.max(skip_adverbial_bigram_bonus(
                                        lexicon,
                                        ctx_w,
                                        None,
                                        &adv_e.text,
                                        edge,
                                    ));
                                }
                            }
                            let skip_excess = (skip_bg - direct_lex_bg * 0.70).max(0.0);
                            bg_bonus += skip_excess;
                            step_colloc += skip_excess;
                        }
                    }
                }
                // RC2 步长惩罚豁免：
                // 1) 无隔音符强拆合法单音节的双字词（如 `jie -> 饥饿`、`yue -> 余额`、`xian -> 西安`）受真实统计 Bigram 支撑时
                //    （`bg_bonus >= 0.8`），恢复常规多字词步长（豁免 2.70 拆音节碎片罚分，而无搭配的 `那余额` 仍受抑制）；
                // 2) 受强统计 Bigram 支撑（`bg_bonus >= 1.2`）的单字实词，无论当前步（`这把+伞`）还是前一步句首动词（`戴+耳钉`），
                //    将其 3.25 孤立单字惩罚回落至 1.75；
                // 3) 两个精确单字由强统计词库 Bigram 紧密结合（`raw_lex_bg >= 1.5`，如 `你+娃`、`我+娃`）且不覆盖常见整词时，
                //    退还双单字路径相对 2 字整词的冗余步长税与 0.7× PMI 折减差额，避免低频生僻词（如 `泥洼`）凭结构税压死常用双字组合。
                if !edge.is_fuzzy {
                    if edge_splits_single_syl && bg_bonus >= 0.8 {
                        bg_bonus += 2.70;
                    } else if bg_bonus >= 1.2 {
                        if edge.kind == EdgeKind::ChineseChar && step_transition_penalty >= 3.0 {
                            bg_bonus += 1.50;
                        } else if edge.kind == EdgeKind::ChineseWord
                            && state
                                .edges
                                .last()
                                .is_some_and(|pe| !pe.is_fuzzy && paid_isolated_char_tax(pe))
                        {
                            bg_bonus += 1.50;
                        }
                    }
                    if raw_lex_bg >= 1.15
                        && paid_isolated_char_tax(edge)
                        && !is_clause_final_modal_particle(&edge.text)
                    {
                        if let Some(pe) = state.edges.last() {
                            if pe.kind == EdgeKind::ChineseChar && !pe.is_fuzzy {
                                // 区分「无中高频 2 字整词」（`best_homophone_cost >= 13.0`，沿用既有 `raw_lex_bg >= 1.5` 完整退税，
                                // 兼容 `你+娃` vs 生僻 `泥洼`、`没+饭` vs 低频 `没饭 14.62`、`再+充` vs 低频 `再充 13.97`）
                                // 与「区间存在异字中高频同音 2 字词」（如 `在演 12.71` vs `在+研`、`在手 10.36` vs `在+售`）：
                                // 仅当不存在同字中高频整词（`base_cost < 13.0`，如 `这样/三天/怎么`）且为体貌标记 `在 + 实义单字` 时，
                                // 给予严格钳位（始终落后同音高频词 >= 2.20 分）的入池平权退税，绝不单靠 L1 抢占首选。
                                let mut span_has_common_same_surface = false;
                                let mut best_homophone_cost = f32::INFINITY;
                                if is_t9 {
                                    let pair_key = format!(
                                        "{}'{}",
                                        pe.code_key.trim_matches('\''),
                                        edge.code_key.trim_matches('\'')
                                    );
                                    if t9_common_word_keys.contains(&(pe.start, edge.end, pair_key)) {
                                        best_homophone_cost = 0.0;
                                    }
                                } else {
                                    for w in &lattice.edges_from[pe.start] {
                                        if w.end == edge.end
                                            && !w.is_fuzzy
                                            && w.kind == EdgeKind::ChineseWord
                                        {
                                            if w.base_cost < 13.0
                                                && w.text.len() == pe.text.len() + edge.text.len()
                                                && w.text.starts_with(&pe.text)
                                                && w.text.ends_with(&edge.text)
                                            {
                                                span_has_common_same_surface = true;
                                            }
                                            if w.base_cost < best_homophone_cost {
                                                best_homophone_cost = w.base_cost;
                                            }
                                        }
                                    }
                                }
                                if best_homophone_cost >= 13.0 {
                                    if raw_lex_bg >= 1.5 {
                                        let pair_relief = (4.10 + raw_lex_bg * 0.55).min(5.40);
                                        bg_bonus += pair_relief;
                                    }
                                } else if !is_t9
                                    && !span_has_common_same_surface
                                    && pe.text == "在"
                                {
                                    let pe_step = if paid_isolated_char_tax(pe) { 3.25 } else { 1.75 };
                                    let pair_local_cost = (pe.base_cost + pe_step)
                                        + (edge.base_cost + step_transition_penalty)
                                        - bg_bonus;
                                    let homophone_local_cost = best_homophone_cost + 0.55;
                                    let max_safe_relief = (pair_local_cost
                                        - (homophone_local_cost + 2.20))
                                        .clamp(0.0, 5.80);
                                    let desired = 5.30 + (raw_lex_bg - 1.15) * 0.65;
                                    bg_bonus += desired.min(max_safe_relief);
                                }
                            }
                        }
                    }
                }
                let pair_colloc = if let Some(uid) = prev_uid {
                    if let Some(v) = edge_colloc_slots[uid] {
                        v
                    } else {
                        let v = word_pair_collocation_bonus(prev_word, edge);
                        edge_colloc_slots[uid] = Some(v);
                        v
                    }
                } else {
                    word_pair_collocation_bonus(prev_word, edge)
                };
                let (p_num, p_num_meas, p_single_meas) = match prev_meta {
                    Some(m) => (m.is_numeral, m.is_num_meas, m.is_single_meas),
                    None => (
                        is_chinese_numeral_word(prev_word),
                        is_numeral_measure_phrase(prev_word),
                        is_single_char_measure_word(prev_word),
                    ),
                };
                let trans = grammar_transition_bonus(
                    lexicon,
                    state,
                    prev_word,
                    ctx.active_context,
                    edge,
                    n,
                    effective_has_common_whole,
                    context_has_ba,
                    direct_lex_bg,
                    pair_colloc,
                    p_num,
                    p_num_meas,
                    p_single_meas,
                    edge_is_multi_unit,
                    edge_is_single_meas,
                    &prev_0a2_sep,
                    &mut edge_0a2_cache,
                    &mut edge_0c2_cache,
                );
                bg_bonus += trans.cost_relief;
                step_colloc += trans.direct_evidence;

                let new_cost = state.cost + edge_step_cost - bg_bonus;
                if is_t9
                    && edge.end < n
                    && beams[edge.end].len() >= eff_beam_size
                    && new_cost > beam_best_cost[edge.end] + 15.0
                {
                    continue;
                }
                if new_cost < beam_best_cost[edge.end] {
                    beam_best_cost[edge.end] = new_cost;
                }
                let mut next_edges = Vec::with_capacity(state.edges.len() + 1);
                next_edges.extend(state.edges.iter().cloned());
                next_edges.push(Rc::clone(&edge_rc));
                beams[edge.end].push(BeamState {
                    edges: next_edges,
                    cost: new_cost,
                    colloc_bonus: state.colloc_bonus + step_colloc,
                    grammar_evidence: state.grammar_evidence + trans.direct_evidence,
                });
            }
        }
    }


    std::mem::take(&mut beams[n])
}

#[inline]
pub(super) fn fnv1a_pair(a: &str, b: &str) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &byte in a.as_bytes() {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x100000001b3);
    }
    h ^= 0xff;
    h = h.wrapping_mul(0x100000001b3);
    for &byte in b.as_bytes() {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// 九宫格前缀软锚定偏离罚分：当用户在长句中点选修正了中间某个错音节（`start > 0`），
/// 此前展示的前缀各音节记为软锚定偏好；保留原读音的边（含跨锚点的同读音多字词如 `放柜子`）零罚分，
/// 推翻前缀原读音的竞争词（如 `当归`、`刺激`、`老是`、`还`）按偏离锚点数施加温和软罚分，
/// 既防止修正中间错音导致前缀汉字漂移，又绝不会在无锚定匹配路径时产生死路。
fn t9_soft_anchor_penalty(
    input: &str,
    edge: &LatticeEdge,
    anchors: &std::collections::HashMap<usize, (usize, String)>,
) -> f32 {
    if anchors.is_empty() || edge.text.is_empty() {
        return 0.0;
    }
    let bytes = input.as_bytes();
    let mut penalty = 0.0f32;
    let mut edge_syls: Option<Vec<(usize, usize, &str)>> = None;
    for (&as_start, &(as_end, ref as_syl)) in anchors {
        if edge.start >= as_end || edge.end <= as_start {
            continue;
        }
        if edge.start == as_start && edge.end == as_end {
            if crate::pinyin::canonical_syllable(edge.code_key.trim_matches('\'')) != as_syl {
                penalty += 6.5;
            }
        } else {
            let syls = edge_syls.get_or_insert_with(|| {
                let mut out = Vec::new();
                let mut pos = edge.start;
                for part in edge.code_key.trim_matches('\'').split('\'') {
                    if part.is_empty() {
                        continue;
                    }
                    while pos < edge.end && bytes.get(pos) == Some(&b'\'') {
                        pos += 1;
                    }
                    let end = (pos + part.len()).min(edge.end);
                    out.push((pos, end, crate::pinyin::canonical_syllable(part)));
                    pos = end;
                }
                out
            });
            let matched = syls
                .iter()
                .any(|&(s, e, sy)| s == as_start && e == as_end && sy == as_syl);
            if !matched {
                penalty += 6.5;
            }
        }
    }
    penalty
}

/// 候选正好是敲的整串字母时，个人记忆最多让它便宜多少
pub const WHOLE_WORD_MEMORY_MAX: f32 = 6.0;

/// 小写的英文词（women）。中文、大写开头的专名、带数字符号的都不是
#[inline]
pub(crate) fn is_lowercase_english(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_lowercase())
}

/// 个人记忆给一个词的加分，还没按它在句子里的位置封顶；第二个返回值是有没有按词自己的完整拼写查
/// （九宫格敲的是数字，没敲全的补全敲的只是前几个字母）。解码器、候选池与前缀选词共用。
///
/// 小写英文词的记忆只在它就是敲的整串字母时算数，它和拼音长得一样，放宽就会带歪别的输入：
/// 选过 women，`womenqu` 仍然是「我们去」；选过 shouting，`shout` 仍然先出「手套」
#[inline]
pub(crate) fn edge_user_boost(
    user_dict: &UserDict,
    edge: &LatticeEdge,
    raw_input_slice: &str,
    is_whole: bool,
    is_t9: bool,
) -> (f32, bool) {
    let is_completion = edge.code_key.bytes().filter(|&b| b != b'\'').count() > raw_input_slice.len();
    let lookup_edge_code = is_t9 || is_completion;
    if is_lowercase_english(&edge.text) && (!is_whole || is_completion) {
        return (0.0, lookup_edge_code);
    }
    let mut boost = user_dict.user_boost(raw_input_slice, &edge.text);
    if lookup_edge_code {
        boost = boost.max(user_dict.user_boost(&edge.code_key, &edge.text));
    }
    (boost, lookup_edge_code)
}

/// 句内子词块（非整串精确匹配）的个人学习加分（全工程唯一实现，供解码器、候选池与前缀选词共用）：
/// - 主动改选按次数递增封顶：1 次 ≤ 2.0、2 次 ≤ 3.0、≥ 3 次 ≤ 4.0（防止偶选一次同音词如「海事」「事件」在后续句子里长期压过常用词「还是」「时间」）；
/// - 仅按空格被动接受首选（`explicit_choice_count == 0`）：1 次为 0，≥ 2 次给予温和上限 0.65。
#[inline]
pub(crate) fn in_sentence_user_boost(
    user_dict: &UserDict,
    raw_input_slice: &str,
    code_key: &str,
    text: &str,
    lookup_edge_code: bool,
    raw_boost: f32,
) -> f32 {
    if raw_boost <= 0.0 {
        return 0.0;
    }
    let exp_cnt = user_dict.explicit_choice_count(raw_input_slice, text).max(
        if lookup_edge_code {
            user_dict.explicit_choice_count(code_key, text)
        } else {
            0
        },
    );
    if exp_cnt > 0 {
        let cap = match exp_cnt {
            1 => 2.0,
            2 => 3.0,
            _ => 4.0,
        };
        raw_boost.min(cap)
    } else {
        let commits = user_dict.commit_count(raw_input_slice, text).max(
            if lookup_edge_code {
                user_dict.commit_count(code_key, text)
            } else {
                0
            },
        );
        if commits <= 1 {
            0.0
        } else {
            ((raw_boost - 2.8).max(0.0) * 0.15).min(0.65)
        }
    }
}
