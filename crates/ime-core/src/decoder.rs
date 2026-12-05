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
}

#[derive(Debug, Clone)]
struct BeamState {
    edges: Vec<LatticeEdge>,
    cost: f32,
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
        let n = lattice.input.len();
        if n == 0 {
            return Vec::new();
        }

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
        let mut beams: Vec<Vec<BeamState>> = vec![Vec::new(); n + 1];
        beams[0].push(BeamState {
            edges: Vec::new(),
            cost: 0.0,
        });

        for i in 0..n {
            if beams[i].is_empty() {
                continue;
            }
            // 在拓扑序到达位置 i 时，仅对 beams[i] 执行一次去重与 Top-K 剪枝（避免 O(n^2) 重复排序与字符串拼接）
            if beams[i].len() > 1 {
                beams[i].sort_by(|a, b| {
                    a.cost
                        .partial_cmp(&b.cost)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                let mut seen_texts = HashSet::with_capacity(beams[i].len());
                beams[i].retain(|st| {
                    let joined: String = st.edges.iter().map(|e| e.text.as_str()).collect();
                    seen_texts.insert(joined)
                });
                if beams[i].len() > config.beam_size {
                    beams[i].truncate(config.beam_size);
                }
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
                    let pinned_edge = LatticeEdge {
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
                    };
                    for state in &current_states {
                        let mut next_edges = state.edges.clone();
                        next_edges.push(pinned_edge.clone());
                        beams[pin_end].push(BeamState {
                            edges: next_edges,
                            cost: state.cost + 0.1,
                        });
                    }
                    continue;
                }
            }

            // 合并该位置 i 的静态晶格边与用户记忆自造词边
            let mut edges_at_i = lattice.edges_from[i].clone();
            if i == 0 && !context_tail.is_empty() {
                crate::lattice::rescue_start_edges_with_context(
                    &lattice.input,
                    lexicon,
                    &context_tail,
                    &mut edges_at_i,
                );
            }

            if !user_dict.records.is_empty() {
                for end_pos in (i + 1)..=n.min(i + 24) {
                    let raw_slice = &lattice.input[i..end_pos];
                    // 单音节记忆（如曾在某句中把 `de` 选成「得」）只在用户单独输入该音节时生效，
                    // 绝不注入到长句中间，否则会把所有句子里的「的」都替换成「得」
                    let is_whole_input = i == 0 && end_pos == n;
                    if !is_whole_input && (crate::pinyin::is_valid_syllable(raw_slice) || raw_slice.len() <= 1) {
                        continue;
                    }
                    let mut user_recs = user_dict.top_user_records(raw_slice);
                    if is_whole_input {
                        for jrec in user_dict
                            .top_jianpin_records(raw_slice)
                            .into_iter()
                            .chain(user_dict.top_prefix_records(raw_slice))
                        {
                            if !user_recs.iter().any(|r| r.text == jrec.text) {
                                user_recs.push(jrec);
                            }
                        }
                    }
                    if user_recs.is_empty() {
                        continue;
                    }
                    for urec in user_recs.into_iter().take(4) {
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

            for edge in &edges_at_i {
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
                        let mut next_edges = state.edges.clone();
                        next_edges.push(edge.clone());
                        beams[edge.end].push(BeamState {
                            edges: next_edges,
                            cost: state.cost,
                        });
                    }
                    continue;
                }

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
                let code_exceeds_raw =
                    edge.code_key.bytes().filter(|&b| b != b'\'').count() > raw_input_slice.len();
                let code_boost = if code_exceeds_raw {
                    user_dict.user_boost(&edge.code_key, &edge.text)
                } else {
                    0.0
                };
                let raw_boost = user_dict
                    .user_boost(raw_input_slice, &edge.text)
                    .max(code_boost);
                let edge_is_whole = edge.start == 0 && edge.end == n;
                if edge_is_whole {
                    let user_boost = raw_boost.min(6.0);
                    edge_step_cost = (edge_step_cost - user_boost).max(0.15);
                } else if edge.syllable_count <= 1 && edge.kind == EdgeKind::ChineseChar {
                    let user_boost = (raw_boost * 0.1).min(0.6);
                    edge_step_cost = (edge_step_cost - user_boost).max(1.8);
                } else if has_exact_whole_word {
                    let user_boost = (raw_boost * 0.2).min(0.9);
                    edge_step_cost = (edge_step_cost - user_boost).max(2.2);
                } else {
                    let is_explicit = user_dict.explicit_choice_count(raw_input_slice, &edge.text) > 0
                        || (code_exceeds_raw
                            && user_dict.explicit_choice_count(&edge.code_key, &edge.text) > 0);
                    let user_boost = if is_explicit {
                        raw_boost.min(4.5)
                    } else {
                        (raw_boost * 0.20).min(0.85)
                    };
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
                    && crate::pinyin::is_unapostrophed_single_syllable(raw_input_slice);
                let step_transition_penalty = match edge.kind {
                    EdgeKind::ChineseWord if !edge_splits_single_syl => 0.55,
                    EdgeKind::EnglishWord => 0.65,
                    EdgeKind::ChineseChar | EdgeKind::ChineseWord => {
                        let allow_particle_discount = is_common_sentence_particle(&edge.text)
                            && !(edge.start == 0
                                && edge.end < n
                                && (is_clause_final_modal_particle(&edge.text)
                                    || (context_tail.is_empty() && is_post_head_particle(&edge.text))));
                        if edge_is_whole || allow_particle_discount {
                            1.75
                        } else {
                            3.25
                        }
                    }
                    EdgeKind::AbbrevPinyin => 1.50,
                    EdgeKind::EnglishPrefixCompletion => 1.20,
                    EdgeKind::EnglishRaw => 1.60,
                };
                edge_step_cost += step_transition_penalty;

                for state in &current_states {
                    let prev_word = state
                        .last_word()
                        .or_else(|| {
                            context_tail
                                .iter()
                                .find(|ctx_w| word_pair_collocation_bonus(ctx_w, edge) != 0.0)
                                .or_else(|| context_tail.last())
                                .map(|s| s.as_str())
                        })
                        .unwrap_or("");

                    // 跨词/跨语种二元语法加成（含光标前上文末尾词对当前句首词的转移加成）
                    let user_bg = if has_exact_whole_word && !edge_is_whole {
                        (user_dict.bigram_boost(prev_word, &edge.text) * 0.25).min(0.8)
                    } else {
                        user_dict.bigram_boost(prev_word, &edge.text)
                    };
                    let raw_lex_bg = lexicon.bigram_bonus(prev_word, &edge.text);
                    let direct_lex_bg = if state.edges.is_empty() {
                        0.0
                    } else {
                        effective_bigram_bonus(lexicon, prev_word, &edge.text)
                    };
                    let mut bg_bonus = direct_lex_bg + user_bg;
                    if state.edges.is_empty() {
                        for ctx_w in &context_tail {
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
                        }
                    } else if !has_common_exact_whole_word && is_prepredicate_modifier_adverb(prev_word) {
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
                                    for ctx_w in &context_tail {
                                        skip_bg = skip_bg.max(skip_adverbial_bigram_bonus(
                                            lexicon,
                                            ctx_w,
                                            None,
                                            &adv_e.text,
                                            edge,
                                        ));
                                    }
                                }
                                bg_bonus += (skip_bg - direct_lex_bg * 0.70).max(0.0);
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
                                && state.edges.last().is_some_and(|pe| {
                                    pe.kind == EdgeKind::ChineseChar
                                        && !pe.is_fuzzy
                                        && !is_common_sentence_particle(&pe.text)
                                })
                            {
                                bg_bonus += 1.50;
                            }
                        }
                        if raw_lex_bg >= 1.5
                            && edge.kind == EdgeKind::ChineseChar
                            && !is_common_sentence_particle(&edge.text)
                            && !is_clause_final_modal_particle(&edge.text)
                        {
                            if let Some(pe) = state.edges.last() {
                                if pe.kind == EdgeKind::ChineseChar && !pe.is_fuzzy {
                                    // 若区间 `pe.start..edge.end` 已存在中高频精确 2 字整词（`base_cost < 13.0`，如 `这样`、`三天`、`怎么`），
                                    // 绝不把整词强拆成双单字（否则会破坏词级语法搭配与动宾离合词识别）；
                                    // 仅在无中高频整词覆盖时（如 `我+娃`、`你+娃` 对比生僻词 `泥洼`），退还双单字相对 2 字整词的结构税。
                                    let span_has_common_word = lattice.edges_from[pe.start].iter().any(|w| {
                                        w.end == edge.end
                                            && !w.is_fuzzy
                                            && w.kind == EdgeKind::ChineseWord
                                            && w.base_cost < 13.0
                                    });
                                    if !span_has_common_word {
                                        let pair_relief = (4.10 + raw_lex_bg * 0.55).min(5.40);
                                        bg_bonus += pair_relief;
                                    }
                                }
                            }
                        }
                    }
                    let context_has_ba = context_ends_with_ba_preposition(&context_tail);
                    bg_bonus += grammar_transition_bonus(
                        lexicon,
                        state,
                        prev_word,
                        edge,
                        n,
                        has_common_exact_whole_word,
                        context_has_ba,
                    );

                    let mut next_edges = state.edges.clone();
                    next_edges.push(edge.clone());
                    beams[edge.end].push(BeamState {
                        edges: next_edges,
                        cost: state.cost + edge_step_cost - bg_bonus,
                    });
                }
            }
        }

        let mut candidates: Vec<Candidate> = Vec::new();
        let mut seen_surface: HashSet<String> = HashSet::new();

        // 收集到达句尾 N 的完整整句/整词候选路径
        let mut full_states = beams[n].clone();
        full_states.sort_by(|a, b| {
            a.cost
                .partial_cmp(&b.cost)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        for st in full_states {
            let formatted = format_segments(&st.edges, config.auto_space_cjk_ascii);
            if formatted.is_empty() || !seen_surface.insert(formatted.clone()) {
                continue;
            }
            // 若多段拼接路径的表面文本恰好就是词库中覆盖整串 [0..n] 的单个精确词条（如「怎么回事」「不在意了」），
            // 则归一为单段词库词条，防止后续 `candidates.retain` 将其误判为多段整句而剔除。
            let whole_lex_edge = if st.edges.len() > 1 && pinned_segments.is_empty() {
                lattice.edges_from.first().and_then(|edges| {
                    edges.iter().find(|e| {
                        e.end == n
                            && !e.is_fuzzy
                            && e.kind == EdgeKind::ChineseWord
                            && e.text == formatted
                    })
                })
            } else {
                None
            };
            let effective_edges: Vec<LatticeEdge> = if let Some(lex_e) = whole_lex_edge {
                vec![lex_e.clone()]
            } else {
                st.edges
            };

            let preedit = effective_edges
                .iter()
                .filter(|e| !e.text.is_empty())
                .map(|e| e.code_key.as_str())
                .collect::<Vec<_>>()
                .join(" ");

            let has_en = effective_edges.iter().any(|e| {
                matches!(
                    e.kind,
                    EdgeKind::EnglishWord
                        | EdgeKind::EnglishPrefixCompletion
                        | EdgeKind::EnglishRaw
                )
            });
            let has_cn = effective_edges
                .iter()
                .any(|e| matches!(e.kind, EdgeKind::ChineseWord | EdgeKind::ChineseChar | EdgeKind::AbbrevPinyin));
            let has_fuzzy = effective_edges.iter().any(|e| e.is_fuzzy);

            let non_empty_edges: Vec<&LatticeEdge> = effective_edges
                .iter()
                .filter(|e| !e.text.is_empty())
                .collect();
            let pronunciation_hint = if non_empty_edges.len() == 1 {
                non_empty_edges[0].pronunciation_hint.map(str::to_string)
            } else if formatted.chars().count() <= 6 {
                let mut hints = non_empty_edges.iter().filter_map(|e| e.pronunciation_hint);
                match (hints.next(), hints.next()) {
                    (Some(h), None) => Some(h.to_string()),
                    _ => None,
                }
            } else {
                None
            };

            let tag = if has_fuzzy {
                format!("[纠错 {}]", preedit)
            } else if non_empty_edges.len() == 1 && non_empty_edges[0].pronunciation_hint.is_some() {
                if crate::corrector::is_near_synonym_misread(&non_empty_edges[0].code_key, &formatted) {
                    "[错音·近义]".to_string()
                } else {
                    "[错音]".to_string()
                }
            } else if has_cn && has_en {
                "[中英混输]".to_string()
            } else if has_en {
                "[英文]".to_string()
            } else if effective_edges.iter().any(|e| e.kind == EdgeKind::AbbrevPinyin) {
                "[简拼]".to_string()
            } else if effective_edges.len() > 1 {
                "[整句]".to_string()
            } else {
                "[词库]".to_string()
            };

            let segments = effective_edges
                .iter()
                .filter(|e| !e.text.is_empty())
                .map(|e| e.text.clone())
                .collect();

            let segment_spans = effective_edges
                .iter()
                .filter(|e| !e.text.is_empty())
                .map(|e| SegmentSpan {
                    start: e.start,
                    end: e.end,
                    text: e.text.clone(),
                    code_key: e.code_key.clone(),
                })
                .collect();

            let syllable_spans = effective_edges
                .iter()
                .filter(|e| !e.text.is_empty())
                .flat_map(|e| split_edge_into_syllables(&lattice.input, e))
                .collect();

            candidates.push(Candidate {
                text: formatted,
                preedit,
                consumed_len: n,
                l1_cost: st.cost,
                final_score: 100.0 - st.cost,
                ai_boosted: false,
                tag,
                pronunciation_hint,
                segments,
                segment_spans,
                syllable_spans,
            });
        }

        // 分步选词候选（主流输入法逻辑）：计算从句首 0 起连续已手动锁定前缀之后的第一个未锁定位置 `unpinned_start`。
        // 已手动锁定的前缀（`0..unpinned_start`）绝不再重复出现在分步候选中。
        let mut unpinned_start = 0usize;
        while let Some((&_s, &(e, _))) = pinned_segments
            .iter()
            .find(|(&s, &(e, _))| s <= unpinned_start && unpinned_start < e)
        {
            if e > unpinned_start {
                unpinned_start = e.min(n);
            } else {
                break;
            }
        }

        while unpinned_start < n && lattice.input.as_bytes()[unpinned_start] == b'\'' {
            unpinned_start += 1;
        }

        // 整句候选只保留少量「真正可能」的版本：
        // - 覆盖全部输入的单一词条（如 `xuanci` → 选词/选此，`zenmehuishi` → 怎么回事/怎么会是）都是合法同音词，全部保留在最前；
        // - 多段拼接的整句：除第 1 名首选整句外，保留最多 7 条段级多样化的备选整句暂存至 `alt_sentences`（对齐 `SCORING_POOL_MAX = 8`）：
        //   既防止某一段的多个近分同音词（如「笑个/校歌/小格」）垄断全部备选槽而挤掉另一段的同音替换及双段联合替换（如「顺丰+小哥」「顺丰+标快」），
        //   又供 L2 端侧 AI / 大模型做语境重排（未夺冠的 `[整句备选]` 在 AI 重排后会被剔除，不挤占候选栏前缀词位置）。
        const MAX_BACKUP_SENTENCES: usize = 7;
        const SENTENCE_COST_MARGIN: f32 = 3.5;
        let mut alt_sentences: Vec<Candidate> = Vec::new();
        if let Some((best_cost, best_seg_cnt, best_syl_cnt, best_is_ascii, best_seg_spans)) =
            candidates.first().map(|c| {
                (
                    c.l1_cost,
                    c.segments.len(),
                    c.syllable_spans.len(),
                    c.text.is_ascii(),
                    c.segment_spans.clone(),
                )
            })
        {
            let first_exact_pos = if candidates.first().is_some_and(|c| c.tag.starts_with("[纠错")) {
                candidates
                    .iter()
                    .position(|c| !c.tag.starts_with("[纠错") && !c.text.is_ascii())
            } else {
                None
            };
            let best_exact = candidates
                .iter()
                .find(|c| !c.tag.starts_with("[纠错") && !c.text.is_ascii())
                .map(|c| (c.l1_cost, c.segments.len(), c.syllable_spans.len()));
            // 领头多字词保底（P1）：收集句首前 3 个高置信精确多字词（如 `weikuan` 的「位宽 / 尾款」、`shunfeng` 的「顺风 / 顺丰」、
            // `jiaoqing` 的「交情 / 矫情」），确保排在次位的合理首词至少保留 1 条最优精确整句进 `[整句备选]` 交给端侧大模型裁决，
            // 防止被首词的若干尾部同音变体占满全部 7 个备选槽或因轻微代价差被提前剪枝。
            let mut leading_anchors: Vec<(usize, String)> = Vec::new();
            if pinned_segments.is_empty() && n >= 6 && !best_is_ascii {
                let mut lead_edges: Vec<&LatticeEdge> = lattice.edges_from[0]
                    .iter()
                    .filter(|e| {
                        !e.is_fuzzy
                            && e.kind == EdgeKind::ChineseWord
                            && e.syllable_count >= 2
                            && e.end < n
                            && e.code_key.bytes().filter(|&b| b != b'\'').count() <= e.end
                    })
                    .collect();
                lead_edges.sort_by(|a, b| a.base_cost.total_cmp(&b.base_cost));
                if let Some(best_lead_cost) = lead_edges.first().map(|e| e.base_cost) {
                    let top_first_text = best_seg_spans.first().map(|s| s.text.as_str()).unwrap_or("");
                    for e in lead_edges {
                        if e.base_cost > best_lead_cost + 2.5 {
                            break;
                        }
                        if e.text == top_first_text
                            || leading_anchors.iter().any(|(_, t)| t == &e.text)
                        {
                            continue;
                        }
                        leading_anchors.push((e.end, e.text.clone()));
                        if leading_anchors.len() >= 2 {
                            break;
                        }
                    }
                }
            }
            let mut anchor_backups: Vec<Option<Candidate>> = vec![None; leading_anchors.len()];
            let mut has_diff_syl_backup = false;
            let mut standard_pool: Vec<Candidate> = Vec::new();
            let mut kept_two_syl_visible = 0usize;
            let mut idx = 0usize;
            candidates.retain(|c| {
                let cur_idx = idx;
                let is_first = cur_idx == 0;
                idx += 1;
                if is_first || Some(cur_idx) == first_exact_pos || c.segments.len() <= 1 {
                    return true;
                }
                if c.tag.starts_with("[纠错") {
                    return false;
                }
                let (ref_cost, ref_seg_cnt, ref_syl_cnt) =
                    best_exact.unwrap_or((best_cost, best_seg_cnt, best_syl_cnt));
                let is_pure_full_pinyin_cn = !best_is_ascii
                    && c.tag == "[整句]"
                    && c.segment_spans.iter().all(|sp| {
                        sp.code_key.bytes().filter(|&b| b != b'\'').count()
                            == sp.end.saturating_sub(sp.start)
                    })
                    && c.syllable_spans
                        .iter()
                        .all(|sy| crate::pinyin::is_valid_or_alias_syllable(&sy.code_key));
                // 双音节且无中高频精确整词时（如 `wowa`/`niwa`/`tawa`/`tache`/`wogou`/`womao`），
                // 在候选栏直接保留前 2 条高置信精确 2 字组合，避免被降为 `[整句备选]` 后在 UI 中彻底消失。
                if !has_common_exact_whole_word
                    && pinned_segments.is_empty()
                    && best_syl_cnt == 2
                    && is_pure_full_pinyin_cn
                    && c.segments.len() == 2
                    && c.l1_cost <= best_cost + 4.5
                    && kept_two_syl_visible < 2
                {
                    kept_two_syl_visible += 1;
                    return true;
                }
                // 检查该精确整句是否命中某个次优高频首词的保底锚点
                if is_pure_full_pinyin_cn
                    && c.segments.len() <= best_seg_cnt + 1
                    && c.l1_cost <= best_cost + 4.5
                {
                    if let Some(first_sp) = c.segment_spans.first() {
                        if let Some(ai) = leading_anchors.iter().position(|(end, txt)| {
                            first_sp.start == 0 && first_sp.end == *end && first_sp.text == *txt
                        }) {
                            if anchor_backups[ai].is_none() {
                                let mut backup = c.clone();
                                backup.tag = "[整句备选]".to_string();
                                anchor_backups[ai] = Some(backup);
                                return false;
                            }
                        }
                    }
                }
                let is_diff_syl_split = is_pure_full_pinyin_cn
                    && (c.syllable_spans.len() > best_syl_cnt
                        || c.syllable_spans.len() > ref_syl_cnt);
                let effective_margin = if is_pure_full_pinyin_cn && c.segments.len() <= best_seg_cnt {
                    4.5
                } else {
                    SENTENCE_COST_MARGIN
                };
                let standard_ok = c.segments.len() <= best_seg_cnt + 1
                    && c.l1_cost <= best_cost + effective_margin;
                // 跨音节元音拆分短语召回（如 `sijie -> 司机饿`、`sijiele -> 司机饿了`、`laosijie -> 老司机饿`）：
                // 1) 若同段数非纠错路径因首选是纠错词而被拉大差距（如 `sijiele` 首选纠错「世界了」，
                //    精确路径「司机饿了」与「四届了」代价接近），按非纠错基准 `ref_cost` 放行；
                // 2) 若高频多字词跨元音切分比单段整词多出 1 段（如 `sijie` 中「司机+饿」对比单段「四届」），
                //    多 1 段天然多计一次字频与步长惩罚；当其包含真实多字词、末段非语气叹词且单段均价足够低时，保留 1 个 `[分词备选]`。
                let split_phrase_ok = is_diff_syl_split
                    && !has_diff_syl_backup
                    && c.l1_cost <= best_cost + 13.5
                    && if c.segments.len() <= ref_seg_cnt {
                        c.l1_cost <= ref_cost + SENTENCE_COST_MARGIN
                    } else if c.segments.len() == ref_seg_cnt + 1 {
                        let has_multi_char_word = c
                            .segments
                            .iter()
                            .any(|w| w.chars().count() >= 2 && !w.is_ascii());
                        let ends_with_filler = c.segments.last().is_some_and(|w| {
                            matches!(
                                w.as_str(),
                                "啊" | "哦" | "喔" | "噢" | "呃" | "嗯" | "阿" | "呵"
                            )
                        });
                        has_multi_char_word
                            && !ends_with_filler
                            && c.l1_cost <= ref_cost + 10.5
                            && c.l1_cost / (c.segments.len() as f32) <= 11.3
                    } else {
                        false
                    };
                if split_phrase_ok {
                    has_diff_syl_backup = true;
                    let mut backup = c.clone();
                    backup.tag = "[分词备选]".to_string();
                    alt_sentences.push(backup);
                } else if standard_ok && standard_pool.len() < 24 {
                    let mut backup = c.clone();
                    backup.tag = "[整句备选]".to_string();
                    standard_pool.push(backup);
                }
                false
            });
            // 先落位领头词保底备选（至多 2 条），再按两轮段级去垄断挑选补满 7 条
            for anchor in anchor_backups.into_iter().flatten() {
                if alt_sentences.iter().filter(|c| c.tag == "[整句备选]").count() >= MAX_BACKUP_SENTENCES {
                    break;
                }
                if !alt_sentences.iter().any(|c| c.text == anchor.text) {
                    alt_sentences.push(anchor);
                }
            }
            // 两轮段级去垄断挑选：第一轮对「仅改变同一单段」的同音变体限流（每段最多占 2 席），
            // 让其他段的次选同音词与多段联合替换（`[A2, B2]`）稳进前 7 备选；不足 7 条时第二轮按代价补满。
            let mut single_seg_counts = [0u8; 16];
            let mut deferred_single_seg: Vec<Candidate> = Vec::new();
            for cand in standard_pool {
                if alt_sentences.iter().filter(|c| c.tag == "[整句备选]").count() >= MAX_BACKUP_SENTENCES {
                    break;
                }
                let single_diff_idx = if cand.segment_spans.len() == best_seg_spans.len()
                    && cand.segment_spans.len() <= 16
                    && cand
                        .segment_spans
                        .iter()
                        .zip(best_seg_spans.iter())
                        .all(|(a, b)| a.start == b.start && a.end == b.end)
                {
                    let mut diff_i = None;
                    let mut diff_cnt = 0usize;
                    for (si, (a, b)) in cand
                        .segment_spans
                        .iter()
                        .zip(best_seg_spans.iter())
                        .enumerate()
                    {
                        if a.text != b.text {
                            diff_cnt += 1;
                            diff_i = Some(si);
                        }
                    }
                    (diff_cnt == 1).then_some(diff_i).flatten()
                } else {
                    None
                };
                if let Some(si) = single_diff_idx {
                    if single_seg_counts[si] >= 2 {
                        deferred_single_seg.push(cand);
                        continue;
                    }
                    single_seg_counts[si] += 1;
                }
                alt_sentences.push(cand);
            }
            for cand in deferred_single_seg {
                if alt_sentences.iter().filter(|c| c.tag == "[整句备选]").count() >= MAX_BACKUP_SENTENCES {
                    break;
                }
                alt_sentences.push(cand);
            }
            // 同步清理 `seen_surface`：被 `candidates.retain` 剔除的多段整句不能继续占用 `seen_surface`，
            // 否则会阻塞后续 `word_edges` 推入同名词库词条。
            seen_surface.retain(|txt| candidates.iter().any(|c| &c.text == txt));
        }

        // 整句候选之后，严格按照主流输入法层次依次给出从 `unpinned_start` 起算的：
        //   1) 所有精确匹配的多字前缀词组（三字词/双字词排在单字之前，如 `nizaifansipaichayixia` → 你在 / 你再 / 拟在；`wzj` → 文章 / 网站 / 位置 / 我在 / 完整）
        //   2) 首音节全部同音单字（按字频排序，如 你 / 尼 / 泥 / 逆 / 拟 …；或简拼首字母单字 我 / 为 / 无 / 问 / 外 / 王 …）
        //   3) 模糊音/纠错词组与单字
        const MAX_PREFIX_WORDS: usize = 20;
        const MAX_PREFIX_CHARS: usize = 200;
        /// 拆短前缀音节（如 `jie` 里的 `ji`）的单字另算上限，只在单音节或句末仅剩一个音节时出现
        const MAX_SPLIT_PREFIX_CHARS: usize = 200;
        let prev_pinned_entry: Option<(usize, &str, &str)> = if unpinned_start > 0 {
            pinned_segments
                .iter()
                .filter(|(_, (end, _))| *end <= unpinned_start)
                .max_by_key(|(_, (end, _))| *end)
                .map(|(&start, &(end, ref txt))| (start, txt.as_str(), &lattice.input[start..end]))
        } else {
            context_tail.last().map(|s| (0usize, s.as_str(), ""))
        };
        let earlier_pinned_entry: Option<(&str, Option<&str>)> =
            prev_pinned_entry.and_then(|(p_start, pw, _)| {
                if !is_prepredicate_modifier_adverb(pw) {
                    return None;
                }
                if p_start > 0 {
                    pinned_segments
                        .iter()
                        .filter(|(_, (end, _))| *end <= p_start)
                        .max_by_key(|(_, (end, _))| *end)
                        .map(|(&s, &(e, ref txt))| (txt.as_str(), Some(&lattice.input[s..e])))
                } else if unpinned_start > 0 {
                    context_tail.last().map(|s| (s.as_str(), None))
                } else {
                    None
                }
            });
        let rank_cost = |e: &LatticeEdge| -> f32 {
            let raw = &lattice.input[e.start..e.end];
            let ctx_bonus = if let Some((_, pw, pw_raw)) = prev_pinned_entry {
                let lex_bg = if unpinned_start == 0 && e.kind == EdgeKind::ChineseChar {
                    // 句首无锁定词时 `pw` 来自上一句上文：对单字前缀只做温和精确正向参考，避免上一句打乱首音节常用字序
                    lexicon.bigram_bonus(pw, &e.text) * 0.35
                } else {
                    effective_bigram_bonus(lexicon, pw, &e.text)
                };
                let skip_bg = earlier_pinned_entry.map_or(0.0, |(ew, ec)| {
                    (skip_adverbial_bigram_bonus(lexicon, ew, ec, pw, e) - lex_bg * 0.70).max(0.0)
                });
                let copula_adj = if e.end == n
                    && e.start > 0
                    && !e.is_fuzzy
                    && e.kind == EdgeKind::ChineseWord
                    && e.code_key == "bu'shi"
                {
                    if e.text == "不是" && is_non_copula_clause_final_modifier(pw) {
                        -1.45
                    } else if e.text == "不时" {
                        if matches!(pw, "偶尔" | "经常" | "常常" | "反复" | "持续" | "不断") {
                            -4.85
                        } else {
                            -1.45
                        }
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                lex_bg
                    + skip_bg
                    + copula_adj
                    + user_dict.bigram_boost(pw, &e.text)
                    + word_pair_collocation_bonus(pw, e)
                    + separable_vo_bonus_from_code(lexicon, pw, pw_raw, e)
            } else {
                0.0
            };
            let code_exceeds = e.code_key.bytes().filter(|&b| b != b'\'').count() > raw.len();
            let code_boost = if code_exceeds {
                user_dict.user_boost(&e.code_key, &e.text)
            } else {
                0.0
            };
            let raw_u_boost = user_dict.user_boost(raw, &e.text).max(code_boost);
            let is_whole_seg = e.start == 0 && e.end == n;
            let u_boost = if is_whole_seg {
                raw_u_boost.min(6.0)
            } else {
                let is_explicit = user_dict.explicit_choice_count(raw, &e.text) > 0
                    || (code_exceeds && user_dict.explicit_choice_count(&e.code_key, &e.text) > 0);
                if is_explicit {
                    raw_u_boost.min(4.5)
                } else {
                    (raw_u_boost * 0.20).min(0.85)
                }
            };
            e.base_cost - u_boost - ctx_bonus + if e.is_fuzzy { 1.5 } else { 0.0 }
        };
        let prefix_edges = if unpinned_start < n {
            lattice
                .edges_from
                .get(unpinned_start)
                .map(|v| v.as_slice())
                .unwrap_or(&[])
        } else {
            &[]
        };
        // 判断从 `unpinned_start` 起是否存在全拼多字母音节或全拼词组；
        // 若不存在（例如用户输入 `wzj` 等纯简拼串），则允许局部前缀简拼词（如 `wz` -> 我在/文章/位置/完整）进入前缀候选
        let has_full_pinyin_at_start = prefix_edges.iter().any(|e| {
            !e.is_fuzzy
                && (e.kind == EdgeKind::ChineseWord
                    || (e.kind == EdgeKind::ChineseChar && e.end > unpinned_start + 1))
        });

        // 补齐首音节在词库中的全部同音单字（或简拼首字母对应的全部常用单字）
        let first_syl_end = candidates
            .first()
            .and_then(|c| {
                c.syllable_spans
                    .iter()
                    .find(|s| s.start == unpinned_start)
                    .map(|s| s.end)
            })
            .or_else(|| {
                prefix_edges
                    .iter()
                    .filter(|e| e.kind == EdgeKind::ChineseChar && !e.is_fuzzy)
                    .map(|e| e.end)
                    .max()
            });
        let mut extra_char_edges: Vec<LatticeEdge> = Vec::new();
        let mut split_char_edges: Vec<LatticeEdge> = Vec::new();
        if let Some(syl_end) = first_syl_end {
            if syl_end > unpinned_start && syl_end <= n {
                let lower_syl = lattice.input[unpinned_start..syl_end].to_ascii_lowercase();
                let canon_syl = crate::pinyin::canonical_syllable(&lower_syl);
                let exact = lexicon.syllable_trie().exact_lookup(canon_syl);
                let (lookup_ids, is_abbrev_initial) = if exact.is_empty() && lower_syl.len() == 1 {
                    (lexicon.abbrev_trie().exact_lookup(&lower_syl), true)
                } else {
                    (exact, false)
                };
                for id in lookup_ids {
                    let entry = lexicon.entry(id);
                    let entry_text = entry.text();
                    if entry.syllable_count() == 1
                        && !prefix_edges
                            .iter()
                            .any(|e| e.end == syl_end && e.text == entry_text)
                    {
                        extra_char_edges.push(LatticeEdge {
                            start: unpinned_start,
                            end: syl_end,
                            text: entry_text.to_string(),
                            code_key: if is_abbrev_initial {
                                lower_syl.clone()
                            } else {
                                entry.syllable_key().to_string()
                            },
                            kind: EdgeKind::ChineseChar,
                            base_cost: entry.cost(),
                            domain: entry.domain(),
                            syllable_count: 1,
                            is_fuzzy: false,
                            pronunciation_hint: None,
                        });
                    }
                }
                // 单输单个可元音拆分的音节（如 `jie`/`yue`/`xian`），或前面都已选定、只剩这一个音节（如 `sijie` 选「司」后的 `jie`），
                // 在完整单音节全部同音字之后补齐拆短前缀音节（如 `ji`/`yu`/`xi`）的全部同音单字兜底；
                // 长句中间的音节不补（几百个单字每次按键都要过一遍 AI 重排，且用户点该音节时由逐音节选词补齐）
                let gap_end = pinned_segments
                    .keys()
                    .copied()
                    .find(|&ps| ps > unpinned_start)
                    .unwrap_or(n);
                if syl_end == gap_end
                    && syl_end > unpinned_start + 1
                    && crate::pinyin::is_unapostrophed_single_syllable(
                        &lattice.input[unpinned_start..syl_end],
                    )
                {
                    for short_end in ((unpinned_start + 1)..syl_end).rev() {
                        let short_raw = &lattice.input[unpinned_start..short_end];
                        let rem_raw = &lattice.input[short_end..syl_end];
                        if !crate::pinyin::is_unapostrophed_single_syllable(short_raw)
                            || !crate::pinyin::is_unapostrophed_single_syllable(rem_raw)
                        {
                            continue;
                        }
                        for e in prefix_edges {
                            if e.kind == EdgeKind::ChineseChar
                                && !e.is_fuzzy
                                && e.end == short_end
                                && !e.text.is_empty()
                            {
                                split_char_edges.push(e.clone());
                            }
                        }
                        let short_canon = crate::pinyin::canonical_syllable(short_raw);
                        for id in lexicon.syllable_trie().exact_lookup(short_canon) {
                            let entry = lexicon.entry(id);
                            let entry_text = entry.text();
                            if entry.syllable_count() == 1
                                && !split_char_edges
                                    .iter()
                                    .any(|e| e.end == short_end && e.text == entry_text)
                            {
                                split_char_edges.push(LatticeEdge {
                                    start: unpinned_start,
                                    end: short_end,
                                    text: entry_text.to_string(),
                                    code_key: entry.syllable_key().to_string(),
                                    kind: EdgeKind::ChineseChar,
                                    base_cost: entry.cost(),
                                    domain: entry.domain(),
                                    syllable_count: 1,
                                    is_fuzzy: false,
                                    pronunciation_hint: None,
                                });
                            }
                        }
                    }
                }
            }
        }

        let next_pin_start = pinned_segments
            .keys()
            .copied()
            .find(|&ps| ps > unpinned_start)
            .unwrap_or(n);
        let best_syl_spans: Vec<SegmentSpan> = candidates
            .first()
            .map(|c| c.syllable_spans.clone())
            .unwrap_or_default();
        let best_unpinned_syl_cnt = best_syl_spans
            .iter()
            .filter(|s| s.start >= unpinned_start && s.end <= next_pin_start)
            .count();

        let split_backup_lead: Option<(usize, usize, String)> = alt_sentences
            .iter()
            .find(|c| c.tag == "[分词备选]")
            .and_then(|c| c.segment_spans.iter().find(|s| s.start >= unpinned_start))
            .map(|s| (s.start, s.end, s.text.clone()));
        let mut word_edges: Vec<&LatticeEdge> = Vec::new();
        let mut char_edges: Vec<&LatticeEdge> = Vec::new();
        for edge in prefix_edges.iter().chain(extra_char_edges.iter()) {
            if edge.text.is_empty() {
                continue;
            }
            if !pinned_segments.is_empty()
                && pinned_segments
                    .iter()
                    .any(|(&p_start, &(p_end, _))| edge.start < p_end && edge.end > p_start)
            {
                continue;
            }
            // 在全拼句子中过滤局部前缀简拼（`shi` 里的 s'h → 上海）、英文片段（`zairen…` 里的 Zaire）、
            // 以及把首选音节切碎的半音节词（如 `zaijia` 里的 `0..5 zai'ji -> 在即` 切碎了 `3..6 jia`）；
            // 但在纯简拼输入（`!has_full_pinyin_at_start`，如 `wzj`）中保留前缀简拼词（`wz` → 我在/文章/位置/完整）
            if edge.end < n {
                if matches!(
                    edge.kind,
                    EdgeKind::EnglishPrefixCompletion | EdgeKind::EnglishRaw
                ) || (edge.kind == EdgeKind::EnglishWord && has_full_pinyin_at_start)
                {
                    continue;
                }
                if edge.kind == EdgeKind::AbbrevPinyin
                    && (has_full_pinyin_at_start
                        || best_syl_spans
                            .iter()
                            .any(|s| s.start < edge.end && edge.end < s.end))
                {
                    continue;
                }
                if has_full_pinyin_at_start
                    && first_syl_end.is_some_and(|se| edge.end < se)
                {
                    // 禁止把首音节切碎的半音节元音强拆词（如 `mian` 里的 `0..3 mi'a -> 米啊`、`kuai` 里的 `0..3 ku'a -> 苦啊`）进入前缀词
                    continue;
                }
                if has_full_pinyin_at_start
                    && edge.syllable_count >= best_unpinned_syl_cnt
                    && best_syl_spans
                        .iter()
                        .any(|s| s.start < edge.end && edge.end < s.end)
                {
                    // 仅当该高频词恰好是已保留的跨音节 `[分词备选]` 整句的首个词块时放行（如 `sijie` 的「司机饿」→「司机」），
                    // 余下元音拼不成通顺短语的切分（如 `dalie` 里的「搭理+e」、`zaiguojia` 里的「在国际+a」）仍然过滤
                    let allows_common_vowel_split_prefix = !edge.is_fuzzy
                        && edge.kind == EdgeKind::ChineseWord
                        && edge.syllable_count >= 2
                        && edge.base_cost < 9.5
                        && split_backup_lead
                            .as_ref()
                            .is_some_and(|(s, e, t)| *s == edge.start && *e == edge.end && *t == edge.text);
                    if !allows_common_vowel_split_prefix {
                        continue;
                    }
                }
            }
            let is_single_cjk = edge.text.chars().count() == 1 && !edge.text.is_ascii();
            let splits_first_single_syl = edge.kind == EdgeKind::ChineseWord
                && edge.syllable_count >= 2
                && first_syl_end == Some(edge.end)
                && crate::pinyin::is_unapostrophed_single_syllable(
                    &lattice.input[edge.start..edge.end],
                );
            if is_single_cjk || splits_first_single_syl {
                if is_single_cjk {
                    if let Some(syl_end) = first_syl_end {
                        if has_full_pinyin_at_start && edge.end != syl_end {
                            continue;
                        }
                    }
                }
                char_edges.push(edge);
            } else {
                word_edges.push(edge);
            }
        }
        let is_incomplete_tail = |e: &LatticeEdge| -> bool {
            e.kind == EdgeKind::ChineseWord
                && e.code_key.bytes().filter(|&b| b != b'\'').count() > e.end.saturating_sub(e.start)
        };
        // 词组：精确拼音优先于纠错词与半音节补全词；覆盖音节数越多越靠前；同音节数按覆盖长度与词频（含个人记忆与上文搭配）排序
        word_edges.sort_by(|a, b| {
            a.is_fuzzy
                .cmp(&b.is_fuzzy)
                .then_with(|| is_incomplete_tail(a).cmp(&is_incomplete_tail(b)))
                .then_with(|| b.syllable_count.cmp(&a.syllable_count))
                .then_with(|| b.end.cmp(&a.end))
                .then_with(|| {
                    rank_cost(a)
                        .partial_cmp(&rank_cost(b))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });
        // 单字：精确拼音的单字优先于纠错单字，再按字频排序
        char_edges.sort_by(|a, b| {
            a.is_fuzzy.cmp(&b.is_fuzzy).then_with(|| {
                rank_cost(a)
                    .partial_cmp(&rank_cost(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        });
        split_char_edges.sort_by(|a, b| {
            rank_cost(a)
                .partial_cmp(&rank_cost(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let min_beam_score = candidates
            .iter()
            .map(|c| c.final_score)
            .fold(90.0_f32, f32::min);
        let max_beam_cost = candidates
            .iter()
            .map(|c| c.l1_cost)
            .fold(10.0_f32, f32::max);

        let mut rank = 0usize;
        let mut added_words = 0usize;

        // 1.0) 对齐微软拼音多段递进短语候选（如输入 `keyiyouhuadedif` 时，在首选整句「可以优化的地方」之后，
        //      依次提供递进前缀短语「可以优化的」「可以优化」，方便一键锁定前 N-1 / N-2 个词块）
        if has_full_pinyin_at_start {
            if let Some(best_cand) = candidates.first().cloned() {
                let unpinned_segs: Vec<SegmentSpan> = best_cand
                    .segment_spans
                    .iter()
                    .filter(|s| s.start >= unpinned_start && !s.text.is_empty())
                    .take_while(|s| {
                        !pinned_segments
                            .iter()
                            .any(|(&ps, &(pe, _))| s.start < pe && s.end > ps)
                    })
                    .cloned()
                    .collect();
                if unpinned_segs.len() >= 3 {
                    let max_prog = 2usize;
                    let mut added_prog = 0usize;
                    let max_k = unpinned_segs.len().min(5);
                    for k in (2..max_k).rev() {
                        if added_prog >= max_prog {
                            break;
                        }
                        let mut slice_segs = unpinned_segs[..k].to_vec();
                        // 当 `k == 2` 且第 2 个词块为单字「再」（如首选「现在再研究一下」的前两段 `["现在", "再"]`）时，
                        // 首选整句本身已包含「现在再」，此时将第 2 段替换为同音对比字「在」生成「现在在」，对齐微软拼音体验！
                        if k == 2 && slice_segs.get(1).is_some_and(|s| s.text == "再") {
                            slice_segs[1].text = "在".to_string();
                        }
                        let prog_start = slice_segs.first().unwrap().start;
                        let prog_end = slice_segs.last().unwrap().end;
                        let mut prog_text = String::new();
                        let mut prev_ascii: Option<bool> = None;
                        for sp in &slice_segs {
                            let cur_ascii = sp.text.is_ascii();
                            if let Some(pa) = prev_ascii {
                                if pa != cur_ascii || (pa && cur_ascii) {
                                    prog_text.push(' ');
                                }
                            }
                            prog_text.push_str(&sp.text);
                            prev_ascii = Some(cur_ascii);
                        }
                        if prog_text.is_empty() || !seen_surface.insert(prog_text.clone()) {
                            continue;
                        }
                        let prog_syls: Vec<SegmentSpan> = best_cand
                            .syllable_spans
                            .iter()
                            .filter(|s| s.start >= prog_start && s.end <= prog_end)
                            .cloned()
                            .collect();
                        let prog_preedit = prog_syls
                            .iter()
                            .map(|s| s.code_key.as_str())
                            .collect::<Vec<_>>()
                            .join("'");
                        candidates.push(Candidate {
                            text: prog_text.clone(),
                            preedit: prog_preedit,
                            consumed_len: prog_end.saturating_sub(prog_start),
                            l1_cost: max_beam_cost + 0.3 + rank as f32 * 0.05,
                            final_score: (min_beam_score - 1.0) - rank as f32 * 0.01,
                            ai_boosted: false,
                            tag: "[前缀选词]".to_string(),
                            pronunciation_hint: None,
                            segments: slice_segs.iter().map(|s| s.text.clone()).collect(),
                            segment_spans: slice_segs.clone(),
                            syllable_spans: prog_syls.clone(),
                        });
                        rank += 1;
                        added_prog += 1;

                        // 若该递进短语末尾词块含助词后缀（如「优化的」以「的/了/着/过」结尾），继续派生去除末尾助词的主干短语（如「可以优化」）；
                        // 若末尾词块为「再+双字动词」（如「现在 + 再研究」），同步派生前 3 音节同音对比前缀「现在在」，对齐微软拼音体验！
                        if added_prog < max_prog && prog_syls.len() >= 3 {
                            if let Some(last_seg) = slice_segs.last() {
                                if last_seg.text.chars().count() >= 2
                                    && last_seg.text.ends_with(['的', '了', '着', '过'])
                                {
                                    let stem_syls = prog_syls[..prog_syls.len() - 1].to_vec();
                                    let stem_end = stem_syls.last().unwrap().end;
                                    let last_char_len = last_seg.text.chars().last().unwrap().len_utf8();
                                    let stem_text = prog_text[..prog_text.len() - last_char_len].to_string();
                                    if !stem_text.is_empty()
                                        && stem_end > prog_start
                                        && seen_surface.insert(stem_text.clone())
                                    {
                                        let mut stem_segs = slice_segs.to_vec();
                                        if let Some(last_s) = stem_segs.last_mut() {
                                            last_s.end = stem_end;
                                            last_s.text = last_seg.text[..last_seg.text.len() - last_char_len].to_string();
                                        }
                                        let stem_preedit = stem_syls
                                            .iter()
                                            .map(|s| s.code_key.as_str())
                                            .collect::<Vec<_>>()
                                            .join("'");
                                        candidates.push(Candidate {
                                            text: stem_text,
                                            preedit: stem_preedit,
                                            consumed_len: stem_end.saturating_sub(prog_start),
                                            l1_cost: max_beam_cost + 0.3 + rank as f32 * 0.05,
                                            final_score: (min_beam_score - 1.0) - rank as f32 * 0.01,
                                            ai_boosted: false,
                                            tag: "[前缀选词]".to_string(),
                                            pronunciation_hint: None,
                                            segments: stem_segs.iter().map(|s| s.text.clone()).collect(),
                                            segment_spans: stem_segs,
                                            syllable_spans: stem_syls,
                                        });
                                        rank += 1;
                                        added_prog += 1;
                                    }
                                } else if (last_seg.text.chars().count() == 3
                                    && last_seg.text.starts_with(['再', '在']))
                                    || (slice_segs.first().is_some_and(|s0| {
                                        s0.text.chars().count() == 3
                                            && s0.text.ends_with(['再', '在'])
                                    }))
                                {
                                    let stem_syls = prog_syls[..3.min(prog_syls.len())].to_vec();
                                    let stem_end = stem_syls.last().unwrap().end;
                                    let first_two_chars: String =
                                        prog_text.chars().take(2).collect();
                                    let third_char = prog_text.chars().nth(2).unwrap_or('再');
                                    let alt_particle = if third_char == '再' { "在" } else { "再" };
                                    let stem_text = format!("{first_two_chars}{alt_particle}");
                                    let first_two_end = stem_syls
                                        .get(1)
                                        .map(|s| s.end)
                                        .unwrap_or(prog_start);
                                    let stem_segs = vec![
                                        SegmentSpan {
                                            start: prog_start,
                                            end: first_two_end,
                                            text: first_two_chars,
                                            code_key: stem_syls[..2.min(stem_syls.len())]
                                                .iter()
                                                .map(|s| s.code_key.as_str())
                                                .collect::<Vec<_>>()
                                                .join("'"),
                                        },
                                        SegmentSpan {
                                            start: first_two_end,
                                            end: stem_end,
                                            text: alt_particle.to_string(),
                                            code_key: stem_syls.last().unwrap().code_key.clone(),
                                        },
                                    ];
                                    if !stem_text.is_empty()
                                        && stem_end > prog_start
                                        && seen_surface.insert(stem_text.clone())
                                    {
                                        let stem_preedit = stem_syls
                                            .iter()
                                            .map(|s| s.code_key.as_str())
                                            .collect::<Vec<_>>()
                                            .join("'");
                                        candidates.push(Candidate {
                                            text: stem_text,
                                            preedit: stem_preedit,
                                            consumed_len: stem_end.saturating_sub(prog_start),
                                            l1_cost: max_beam_cost + 0.3 + rank as f32 * 0.05,
                                            final_score: (min_beam_score - 1.0) - rank as f32 * 0.01,
                                            ai_boosted: false,
                                            tag: "[前缀选词]".to_string(),
                                            pronunciation_hint: None,
                                            segments: stem_segs.iter().map(|s| s.text.clone()).collect(),
                                            segment_spans: stem_segs,
                                            syllable_spans: stem_syls,
                                        });
                                        rank += 1;
                                        added_prog += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut push_prefix = |edge: &LatticeEdge, rank: usize, candidates: &mut Vec<Candidate>| -> bool {
            if !seen_surface.insert(edge.text.clone()) {
                return false;
            }
            let is_full_input = edge.start == 0 && edge.end == n;
            let syl_spans = split_edge_into_syllables(&lattice.input, edge);
            let tag = if edge.is_fuzzy {
                format!("[纠错 {}]", edge.code_key)
            } else if is_full_input && edge.pronunciation_hint.is_some() {
                if crate::corrector::is_near_synonym_misread(&edge.code_key, &edge.text) {
                    "[错音·近义]".to_string()
                } else {
                    "[错音]".to_string()
                }
            } else if is_full_input {
                "[词库]".to_string()
            } else if edge.end == n {
                "[余下整句]".to_string()
            } else {
                "[前缀选词]".to_string()
            };
            candidates.push(Candidate {
                text: edge.text.clone(),
                preedit: edge.code_key.clone(),
                consumed_len: edge.end.saturating_sub(edge.start),
                l1_cost: (edge.base_cost + if is_full_input { 3.5 } else { 8.0 })
                    .max(max_beam_cost + 0.5 + rank as f32 * 0.05),
                // 分步候选与补齐单字的展示顺序由这里决定，且其分数必须严格低于所有整句/整词 Beam 候选，
                // 绝不允许第 13..30 个补齐的生僻单字反超前 12 个高频常用单字！
                final_score: (min_beam_score - 1.0) - rank as f32 * 0.01,
                ai_boosted: false,
                tag,
                pronunciation_hint: edge.pronunciation_hint.map(str::to_string),
                segments: vec![edge.text.clone()],
                segment_spans: vec![SegmentSpan {
                    start: edge.start,
                    end: edge.end,
                    text: edge.text.clone(),
                    code_key: edge.code_key.clone(),
                }],
                syllable_spans: syl_spans,
            });
            true
        };

        // 若当前为 3 字母及以上的纯简拼输入（如 `wzj`），将前 2 个最高频整词（如「为自己」「我自己」）保留在最前，
        // 随后立即穿插高频 2 字简拼前缀词（如「文章」「网站」「位置」「文字」「我在」「完整」），对齐微软拼音简拼体验；
        // 若当前为多音节全拼整词且无更短的多字前缀词（如双音节 `zaijia` 命中多个同音二字词），首屏保留前 3 个最高频同音整词（如「在家」「再加」「宅家」），
        // 随后穿插首音节最常用的前 2 个单字（如「在」「再」），确保第一页就能直接选前面的单字！
        let deferred_abbrev_full: Vec<Candidate> = if !has_full_pinyin_at_start && n >= 3 && candidates.len() > 2 {
            candidates.drain(2..).collect()
        } else {
            Vec::new()
        };
        let has_strict_prefix_words = best_unpinned_syl_cnt >= 3
            && word_edges
                .iter()
                .any(|e| !e.is_fuzzy && e.end < n && e.syllable_count < best_unpinned_syl_cnt);
        let deferred_beam_full: Vec<Candidate> = if has_full_pinyin_at_start
            && !has_strict_prefix_words
            && !char_edges.is_empty()
            && candidates.len() > 3
            && best_unpinned_syl_cnt >= 2
        {
            candidates.drain(3..).collect()
        } else {
            Vec::new()
        };

        // 1) 所有精确匹配的多字前缀词组（递进短语、三字词、双字词）排在单字之前；
        //    但若当前词组是覆盖整句末尾的同音整词（`edge.end >= n` 或双音节输入下的二字词），
        //    在首屏最多保留 3 个整词后先穿插首音节最常用的单字（如「在」「再」），确保第一页就能直接选前面的单字！
        let mut deferred_full_words: Vec<&LatticeEdge> = Vec::new();
        // 跨音节元音切分的高频前缀词（如 `sijie` 里的「司机」），与对应的 `[分词备选]` 整句一起放
        let mut split_prefix_words: Vec<&LatticeEdge> = Vec::new();
        let initial_full_count = candidates.iter().filter(|c| c.consumed_len >= n).count();
        let mut full_word_count = initial_full_count;
        let min_abbrev_prefix_syls: Option<usize> = if !has_full_pinyin_at_start {
            word_edges
                .iter()
                .filter(|e| !e.is_fuzzy && e.kind == EdgeKind::AbbrevPinyin && e.end < n)
                .map(|e| e.syllable_count)
                .min()
        } else {
            None
        };
        let mut abbrev_prefix_by_len: std::collections::HashMap<usize, usize> =
            std::collections::HashMap::new();
        for &edge in &word_edges {
            if edge.is_fuzzy {
                continue;
            }
            if added_words >= MAX_PREFIX_WORDS {
                break;
            }
            let is_strict_abbrev_prefix =
                !has_full_pinyin_at_start && edge.kind == EdgeKind::AbbrevPinyin && edge.end < n;
            if is_strict_abbrev_prefix
                && min_abbrev_prefix_syls.is_some_and(|m| edge.syllable_count > m)
                && abbrev_prefix_by_len
                    .get(&edge.syllable_count)
                    .copied()
                    .unwrap_or(0)
                    >= 6
            {
                continue;
            }
            let cuts_best_syl = edge.end < n
                && edge.syllable_count >= best_unpinned_syl_cnt
                && best_syl_spans
                    .iter()
                    .any(|s| s.start < edge.end && edge.end < s.end);
            if has_full_pinyin_at_start && cuts_best_syl {
                split_prefix_words.push(edge);
                continue;
            }
            let is_full_syl_word = edge.end >= n || !has_strict_prefix_words;
            if has_full_pinyin_at_start && is_full_syl_word && full_word_count >= 3 {
                deferred_full_words.push(edge);
                continue;
            }
            if push_prefix(edge, rank, &mut candidates) {
                rank += 1;
                added_words += 1;
                if is_strict_abbrev_prefix {
                    *abbrev_prefix_by_len.entry(edge.syllable_count).or_insert(0) += 1;
                }
                if is_full_syl_word {
                    full_word_count += 1;
                }
            }
        }
        // 1b) 追加其余完整简拼词条
        for mut cand in deferred_abbrev_full {
            cand.final_score = (min_beam_score - 1.0) - rank as f32 * 0.01;
            rank += 1;
            candidates.push(cand);
        }
        let (split_backups, same_syl_backups): (Vec<Candidate>, Vec<Candidate>) = alt_sentences
            .into_iter()
            .partition(|c| c.tag == "[分词备选]");
        // 2) 首音节精确匹配的单字候选（若存在延后的同音整词，则在穿插前 2 个最高频单字后立即补回同音整词；
        //    跨音节元音拆分的整句备选与前缀词（如「司机饿」「司机」「那余额」）在前 6 个常用单字之后呈现：
        //    不占候选栏前几位，展开候选的第一屏就能看到，无需翻过几十个生僻单字）
        const SPLIT_BACKUP_AFTER_CHARS: usize = 6;
        let mut added_chars = 0usize;
        let mut deferred_flushed = false;
        let mut split_backups_flushed = false;
        let mut split_backups_iter = split_backups.into_iter();
        let mut deferred_beam_iter = deferred_beam_full.into_iter();
        let flush_split = |rank: &mut usize, candidates: &mut Vec<Candidate>,
                               push_prefix: &mut dyn FnMut(&LatticeEdge, usize, &mut Vec<Candidate>) -> bool,
                               iter: &mut std::vec::IntoIter<Candidate>| {
            for mut alt in iter.by_ref() {
                alt.final_score = (min_beam_score - 1.0) - *rank as f32 * 0.01;
                *rank += 1;
                candidates.push(alt);
            }
            for &w_edge in &split_prefix_words {
                if push_prefix(w_edge, *rank, candidates) {
                    *rank += 1;
                }
            }
        };
        for &edge in &char_edges {
            if edge.is_fuzzy {
                continue;
            }
            if !deferred_flushed && added_chars >= 2 {
                deferred_flushed = true;
                for mut cand in deferred_beam_iter.by_ref() {
                    cand.final_score = (min_beam_score - 1.0) - rank as f32 * 0.01;
                    rank += 1;
                    candidates.push(cand);
                }
                for &w_edge in &deferred_full_words {
                    if added_words >= MAX_PREFIX_WORDS {
                        break;
                    }
                    if push_prefix(w_edge, rank, &mut candidates) {
                        rank += 1;
                        added_words += 1;
                    }
                }
            }
            if !split_backups_flushed && added_chars >= SPLIT_BACKUP_AFTER_CHARS {
                split_backups_flushed = true;
                flush_split(&mut rank, &mut candidates, &mut push_prefix, &mut split_backups_iter);
            }
            if added_chars >= MAX_PREFIX_CHARS {
                break;
            }
            if push_prefix(edge, rank, &mut candidates) {
                rank += 1;
                added_chars += 1;
            }
        }
        if !deferred_flushed {
            for mut cand in deferred_beam_iter {
                cand.final_score = (min_beam_score - 1.0) - rank as f32 * 0.01;
                rank += 1;
                candidates.push(cand);
            }
            for &w_edge in &deferred_full_words {
                if added_words >= MAX_PREFIX_WORDS {
                    break;
                }
                if push_prefix(w_edge, rank, &mut candidates) {
                    rank += 1;
                    added_words += 1;
                }
            }
        }
        if !split_backups_flushed {
            flush_split(&mut rank, &mut candidates, &mut push_prefix, &mut split_backups_iter);
        }
        // 2b) 其余同音节数备选整句保留原始 l1_cost 供 L2 端侧 AI / 大模型语境重排，未触发 AI 逆转时排在单字之后
        for mut alt in same_syl_backups {
            alt.final_score = (min_beam_score - 1.0) - rank as f32 * 0.01;
            rank += 1;
            candidates.push(alt);
        }
        // 3) 模糊音/纠错词组与单字放到最后兜底
        for &edge in word_edges.iter().chain(char_edges.iter()) {
            if !edge.is_fuzzy {
                continue;
            }
            if push_prefix(edge, rank, &mut candidates) {
                rank += 1;
            }
        }
        // 4) 单音节可合法拆短的前缀单字（如 `jie -> ji`、`yue -> yu`、`xian -> xi` 的全部单字）放在最末，
        //    不挤占原样音节单字与模糊音纠错（如 `xian` 的纠错「想/向」）的位置
        for edge in split_char_edges.iter().take(MAX_SPLIT_PREFIX_CHARS) {
            if push_prefix(edge, rank, &mut candidates) {
                rank += 1;
            }
        }

        let is_fuzzy_cand = |c: &Candidate| c.tag.starts_with("[纠错");

        // 正确输入优先保护（Exact-Input Protection）：
        // 若首选是纠错项，但存在用户原样拼音对应的整词、由真实多字词构成的精确整句或近分精确整句，则把原样精确结果放回首位。
        // 例：`sixiang` 必须是「思想」而不是纠错后的「实现」；`shengqisile` 必须是「生气死了」而不是纠错后的「圣骑士了」；
        // `chenxianzaiai` 必须是「趁现在 AI」而不是纠错后的「呈现再爱」。
        if candidates.first().is_some_and(|c| is_fuzzy_cand(c)) {
            let top_cost = candidates[0].l1_cost;
            let top_segs = candidates[0].segments.len();
            let top_has_single_char_seg = candidates[0]
                .segments
                .iter()
                .any(|s| s.chars().count() == 1 && !s.is_ascii());
            let clean_full = crate::pinyin::can_segment_as_clean_full_syllables(
                &lattice.input.to_ascii_lowercase(),
            );
            if let Some(pos) = candidates.iter().position(|c| {
                if c.consumed_len != n || is_fuzzy_cand(c) {
                    return false;
                }
                if c.segments.len() == 1 && c.l1_cost <= top_cost + 3.0 {
                    return true;
                }
                if !clean_full {
                    return false;
                }
                let all_multi_char_words = c.segments.len() >= 2
                    && c.segments.len() <= top_segs
                    && c.segments.iter().all(|s| s.chars().count() >= 2 && !s.is_ascii());
                if top_has_single_char_seg && all_multi_char_words && c.l1_cost <= top_cost + 2.4 {
                    return true;
                }
                c.segments.len() <= top_segs + 1 && c.l1_cost <= top_cost + 0.8
            }) {
                let top_score = candidates[0].final_score;
                let mut item = candidates.remove(pos);
                if item.tag == "[整句备选]" {
                    item.tag = "[整句]".to_string();
                }
                item.final_score = top_score + 0.05;
                candidates.insert(0, item);
            }
        }

        // 拼音纠错备选位（Fuzzy Error-Correction Slot）：
        // 只为「整串对应一个完整词语（≥2 字）」的纠错项保留 1 个第一页位置（第 3 位），
        // 不为长句或单字（含单个合法完整音节）纠错占位，避免把正确输入的同音字词挤出第一页。
        let whole_input_is_single_syl =
            crate::pinyin::is_unapostrophed_single_syllable(&lattice.input);
        let has_fuzzy_in_top3 = candidates
            .iter()
            .take(3)
            .any(|c| is_fuzzy_cand(c) || c.pronunciation_hint.is_some());
        if !whole_input_is_single_syl && !has_fuzzy_in_top3 && candidates.len() > 3 {
            if let Some(pos) = candidates.iter().skip(3).position(|c| {
                c.consumed_len == n
                    && is_fuzzy_cand(c)
                    && c.segments.len() == 1
                    && c.text.chars().count() >= 2
            }) {
                let pos = pos + 3;
                let slot_score = candidates[1].final_score.min(candidates[0].final_score) - 0.01;
                let mut item = candidates.remove(pos);
                item.final_score = slot_score;
                candidates.insert(2, item);
                // 若插入第 3 位后导致前 4 位全是整词（`consumed_len == n`），
                // 而紧随其后的是单字前缀候选（`consumed_len < n`），
                // 则将顺延到第 4 位的同音整词移到前 2 个单字候选之后（第 2 页首位），
                // 保证第 1 页同时包含前 3 个整词与前 2 个首音节高频单字（如 `zaijia` 第 1 页同时有「在」「再」）。
                if candidates.len() > 4
                    && candidates[3].consumed_len == n
                    && candidates[4].consumed_len < n
                {
                    let mut fourth_full = candidates.remove(3);
                    let insert_after_chars = candidates
                        .iter()
                        .enumerate()
                        .skip(3)
                        .take_while(|(_, c)| c.consumed_len < n)
                        .take(2)
                        .last()
                        .map(|(idx, _)| idx + 1)
                        .unwrap_or(3);
                    let ref_score = candidates[insert_after_chars - 1].final_score;
                    fourth_full.final_score = (ref_score - 0.02).min(89.8);
                    candidates.insert(insert_after_chars, fourth_full);
                }
            }
        }

        // 黄金第二候选位（Guaranteed 2nd Slot）：
        // 若整个输入串（3~12字母）恰好命中高频英文词表（如 `api`, `data`, `main`, `nice`, `bug`, `app`, `ssh`, `ssd`, `bilibili`）
        // 且第一候选为中文，则强制将该英文词提升至至多第 2 候选位（下标 1）
        if config.golden_second_slot_english && (3..=12).contains(&n) && candidates.len() >= 2 {
            let lower_key = lattice.input.to_ascii_lowercase();
            if let Some(eng_word) = crate::supplement::best_english_exact_text(lexicon, &lower_key) {
                if candidates[0].text != eng_word {
                    if let Some(pos) = candidates.iter().position(|c| c.text == eng_word) {
                        if pos > 1 {
                            let top_score = candidates[0].final_score;
                            let mut item = candidates.remove(pos);
                            item.tag = "[黄金英文位]".to_string();
                            item.final_score = top_score - 0.08;
                            candidates.insert(1, item);
                        }
                    }
                }
            }
        }

        // 原样英文候选兜底与大小写备选：
        // 1) 当首选是规范大小写英文专名（如 `iPhone`、`GitHub`、`ChatGPT`、`CPU`）而输入是小写 `iphone` 时，
        //    在全长候选之后附带原样 `iphone` 备选（对齐主流输入法 `1. iPhone  2. iphone` 体验，且 `final_score < 89.5` 不干扰大模型池）；
        // 2) 当整串输入具备显著非拼音英文特征（以 `i/u/v` 开头或含强英文辅音簇）且列表中尚无原样英文串时，确保提供原样英文候选兜底。
        if pinned_segments.is_empty()
            && (2..=28).contains(&n)
            && lattice.input.bytes().all(|b| b.is_ascii_alphanumeric())
            && lattice.input.bytes().any(|b| b.is_ascii_alphabetic())
            && !candidates.iter().any(|c| c.text == lattice.input)
        {
            let lower_key = lattice.input.to_ascii_lowercase();
            let top_is_cased_english = candidates
                .first()
                .is_some_and(|c| c.consumed_len == n && c.text.is_ascii() && c.text != lattice.input);
            let top_is_clean_bilingual = candidates
                .first()
                .is_some_and(|c| c.consumed_len == n && c.tag == "[中英混输]");
            let non_pinyin_english = n >= 3
                && !top_is_clean_bilingual
                && !crate::pinyin::can_segment_as_clean_full_syllables(&lower_key)
                && (matches!(lower_key.as_bytes()[0], b'i' | b'u' | b'v')
                    || crate::pinyin::PhonotacticDetector::global()
                        .english_cluster_score(&lower_key)
                        >= 2.0);
            if top_is_cased_english || non_pinyin_english {
                let raw_text = lattice.input.clone();
                let insert_pos = candidates
                    .iter()
                    .position(|c| c.consumed_len < n)
                    .unwrap_or(candidates.len())
                    .clamp(1, candidates.len());
                let raw_score = (min_beam_score - 0.95).min(89.2);
                candidates.insert(
                    insert_pos,
                    Candidate {
                        text: raw_text.clone(),
                        preedit: lower_key.clone(),
                        consumed_len: n,
                        l1_cost: max_beam_cost + 0.4,
                        final_score: raw_score,
                        ai_boosted: false,
                        tag: "[英文]".to_string(),
                        pronunciation_hint: None,
                        segments: vec![raw_text.clone()],
                        segment_spans: vec![SegmentSpan {
                            start: 0,
                            end: n,
                            text: raw_text,
                            code_key: lower_key.clone(),
                        }],
                        syllable_spans: vec![SegmentSpan {
                            start: 0,
                            end: n,
                            text: lattice.input.clone(),
                            code_key: lower_key,
                        }],
                    },
                );
            }
        }

        // 个人输入记忆首选晋升（User Memory Top Promotion）：
        // 若用户针对当前完整编码高频输入或主动选择过某个字词句，或输入简拼匹配到历史全拼输入过的词条，直接将其置顶！
        if pinned_segments.is_empty() {
            let mut user_recs = user_dict.top_user_records(&lattice.input);
            let mut jianpin_set = HashSet::new();
            for jrec in user_dict
                .top_jianpin_records(&lattice.input)
                .into_iter()
                .chain(user_dict.top_prefix_records(&lattice.input))
            {
                jianpin_set.insert(jrec.text.clone());
                if !user_recs.iter().any(|r| r.text == jrec.text) {
                    user_recs.push(jrec);
                }
            }
            for urec in user_recs.into_iter().take(4).rev() {
                let is_jp_recall = jianpin_set.contains(&urec.text);
                if urec.dynamic_score >= 4.5
                    || urec.commit_count >= 2
                    || (is_jp_recall && urec.commit_count >= 1)
                {
                    let mem_tag = format!("[记忆·{}次]", urec.commit_count);
                    if let Some(pos) = candidates.iter().position(|c| c.text == urec.text) {
                        let mut item = candidates.remove(pos);
                        item.tag = mem_tag;
                        item.final_score = 135.0 + urec.dynamic_score;
                        item.l1_cost = 0.05;
                        candidates.insert(0, item);
                    } else {
                        let split_syls =
                            split_raw_pinyin_to_char_spans(&lattice.input, 0, n, &urec.text);
                        let fallback_syls = split_syls.unwrap_or_else(|| {
                            candidates
                                .first()
                                .map(|c| c.syllable_spans.clone())
                                .unwrap_or_else(|| {
                                    vec![SegmentSpan {
                                        start: 0,
                                        end: n,
                                        text: urec.text.clone(),
                                        code_key: lattice.input.clone(),
                                    }]
                                })
                        });
                        let mem_hint = crate::corrector::lookup_hint_flat(&lattice.input, &urec.text)
                            .map(str::to_string);
                        candidates.insert(
                            0,
                            Candidate {
                                text: urec.text.clone(),
                                preedit: lattice.input.clone(),
                                consumed_len: n,
                                l1_cost: 0.05,
                                final_score: 135.0 + urec.dynamic_score,
                                ai_boosted: false,
                                tag: mem_tag,
                                pronunciation_hint: mem_hint,
                                segments: vec![urec.text.clone()],
                                segment_spans: vec![SegmentSpan {
                                    start: 0,
                                    end: n,
                                    text: urec.text,
                                    code_key: lattice.input.clone(),
                                }],
                                syllable_spans: fallback_syls,
                            },
                        );
                    }
                } else if urec.commit_count >= 1 && urec.dynamic_score >= 2.0 {
                    // 即使仅用空格确认过 1 次，若该词已排在首位，也打上个人记忆标识，防止被后台大模型误改
                    if let Some(first) = candidates.first_mut() {
                        if first.text == urec.text {
                            first.tag = format!("[记忆·{}次]", urec.commit_count);
                            first.final_score = 130.0 + urec.dynamic_score;
                        }
                    }
                }
            }
        }

        // 数据驱动的「限定词 + 量词」1 席高频搭配联想补全（例如 `zhedan` -> `这单生意`）：
        // 置于个人记忆晋升之后，使：
        // 1) 用户若将 `zhedan` 主动教会为非量词短语（如 `折单`），不再残留与首选无关的 `这单生意`；
        // 2) 用户若将次选量词短语（如 `zhebi -> 这笔`）教成首选，也能自然获得 `这笔交易` 补全。
        // 仅在最终首选是词库精确 2 字限定词量词短语、且 `bigram_bonus(W, N) >= 4.0` 时触发。
        if pinned_segments.is_empty()
            && (4..=12).contains(&n)
            && lattice.input.bytes().all(|b| b.is_ascii_lowercase())
        {
            let completion = candidates
                .first()
                .filter(|top| top.consumed_len == n && !is_fuzzy_cand(top))
                .and_then(|top| {
                    find_determiner_classifier_completion(lexicon, top)
                        .map(|(text, preedit)| (text, preedit, top.syllable_spans.clone()))
                });
            if let Some((colloc_text, colloc_preedit, base_syls)) = completion {
                if !candidates.iter().any(|c| c.text == colloc_text) {
                    let limit = 3.min(candidates.len());
                    let exact_full_end = candidates[..limit]
                        .iter()
                        .take_while(|c| {
                            c.consumed_len == n && !is_fuzzy_cand(c) && c.segments.len() == 1
                        })
                        .count();
                    let insert_pos = exact_full_end.clamp(1, limit);
                    let prev_score = candidates[insert_pos - 1].final_score;
                    let colloc_score = if let Some(next) = candidates.get(insert_pos) {
                        let mid = (prev_score + next.final_score) * 0.5;
                        if next.final_score < 90.0 {
                            mid.min(89.95)
                        } else {
                            mid
                        }
                    } else {
                        prev_score - 0.005
                    };
                    candidates.insert(
                        insert_pos,
                        Candidate {
                            text: colloc_text.clone(),
                            preedit: colloc_preedit.clone(),
                            consumed_len: n,
                            l1_cost: max_beam_cost + 0.35,
                            final_score: colloc_score,
                            ai_boosted: false,
                            tag: "[联想补全]".to_string(),
                            pronunciation_hint: None,
                            segments: vec![colloc_text.clone()],
                            segment_spans: vec![SegmentSpan {
                                start: 0,
                                end: n,
                                text: colloc_text,
                                code_key: colloc_preedit,
                            }],
                            syllable_spans: base_syls,
                        },
                    );
                }
            }
        }

        candidates
    }
}

/// 判断单字是否为现代汉语常见语法虚词/代词/介词/助词/方位词（在长句中合法独立成段，不施加孤立单字碎片惩罚）
#[inline]
fn is_common_sentence_particle(ch: &str) -> bool {
    matches!(
        ch,
        "的" | "了" | "在" | "是" | "有" | "和" | "与" | "或" | "但" | "而" | "把" | "被"
            | "给" | "让" | "向" | "从" | "到" | "对" | "于" | "上" | "下" | "中" | "里"
            | "内" | "外" | "前" | "后" | "不" | "没" | "很" | "更" | "最" | "也" | "都"
            | "就" | "才" | "又" | "再" | "还" | "吗" | "呢" | "吧" | "啊" | "呀" | "着"
            | "过" | "得" | "地" | "我" | "你" | "他" | "她" | "它" | "这" | "那" | "哪"
            | "谁" | "个" | "去" | "来" | "看" | "说" | "做" | "用" | "能" | "会" | "要"
            | "想" | "多" | "少" | "大" | "小" | "好" | "新" | "老" | "高" | "低"
    )
}

/// 仅在句末或分句尾合法的语气助词，绝不作为独立单字领起多音节句子（如 `*吗+烦死了`、`*吧+...`、`*呢+...`）
#[inline]
fn is_clause_final_modal_particle(ch: &str) -> bool {
    matches!(ch, "吗" | "呢" | "吧" | "啦" | "嘛" | "呗")
}

/// 需依附前词的结构/动态助词，在无上文句首时不作为独立单字享受虚词步长折扣（如 `*了+...`、`*的+...`）
#[inline]
fn is_post_head_particle(ch: &str) -> bool {
    matches!(ch, "的" | "了" | "着" | "过" | "地" | "得")
}

/// 判断前词是否为现代汉语「指代/数词/动词 + 量词」短语（如「这个」「这只」「这把」「那头」「一根」「换个」「三斤」），
/// 以生成式封闭类规则替代枚举表，自动覆盖全部指示词/数词 × 封闭量词组合。
#[inline]
pub fn is_classifier_phrase(w: &str) -> bool {
    let mut chars = w.chars();
    let (Some(first), Some(last), None) = (chars.next(), chars.next(), chars.next()) else {
        return matches!(w, "另一个" | "多半个") || is_numeral_measure_phrase(w);
    };
    if last == '个' && !matches!(w, "各个" | "挨个" | "逐个" | "真个" | "高个" | "大个" | "小个" | "矮个") {
        return true;
    }
    let is_det_prefix = matches!(
        first,
        '这' | '那' | '哪' | '每' | '某' | '各' | '上' | '下' | '前' | '后' | '同' | '单' | '首' | '好' | '另'
    ) || crate::lattice::is_pure_numeral_char(first);
    if is_det_prefix
        && matches!(
            last,
            '个' | '些' | '种' | '类' | '件' | '条' | '段' | '句' | '篇' | '页' | '行' | '项'
                | '次' | '场' | '套' | '批' | '群' | '位' | '家' | '版' | '张' | '本' | '块'
                | '台' | '部' | '首' | '座' | '层' | '间' | '只' | '头' | '匹' | '把' | '根'
                | '棵' | '朵' | '颗' | '辆' | '栋' | '瓶' | '杯' | '碗' | '盒' | '箱' | '袋'
                | '包' | '双' | '对' | '份' | '扇' | '艘' | '架' | '粒' | '滴'
        )
    {
        return true;
    }
    is_numeral_measure_phrase(w)
}

/// 判断是否为预组的「数词 + 实体度量/容器/个体量词」短语（如「三斤」「三亩」「四瓶」「两箱」「五盒」「两辆」「三张」）
#[inline]
fn is_numeral_measure_phrase(w: &str) -> bool {
    let Some(last_c) = w.chars().next_back() else {
        return false;
    };
    let prefix = &w[..w.len() - last_c.len_utf8()];
    !prefix.is_empty()
        && is_chinese_numeral_word(prefix)
        && matches!(
            last_c,
            '斤' | '两' | '克' | '吨' | '亩' | '升' | '尺' | '寸' | '丈' | '瓶' | '杯' | '碗'
                | '盘' | '盒' | '箱' | '袋' | '包' | '桶' | '罐' | '双' | '套' | '台' | '辆'
                | '本' | '篇' | '张' | '条' | '件' | '栋' | '座' | '间' | '棵' | '朵' | '颗'
                | '粒' | '滴' | '只' | '匹' | '艘' | '架' | '扇'
        )
}

/// 判断单字是否为不能跟在「这个/一个/那个」等量词短语后面的文言代词、语气词、连词、介词、粘着语素或纯动量词/度量词（如 `*这个此`、`*这个次`、`*这个子`、`*一个之`、`*那个着`）
#[inline]
pub fn is_ungrammatical_after_classifier(ch: &str) -> bool {
    matches!(
        ch,
        "此" | "之" | "乎" | "者" | "也" | "矣" | "焉" | "哉" | "着" | "了" | "过" | "吗"
            | "呢" | "吧" | "啊" | "呀" | "和" | "与" | "或" | "及" | "而" | "且" | "但"
            | "却" | "虽" | "若" | "如" | "因" | "以" | "于" | "由" | "从" | "自" | "向"
            | "往" | "在" | "再" | "又" | "都" | "就" | "才" | "还" | "更" | "最" | "很"
            | "太" | "不" | "没" | "未" | "非" | "勿" | "莫" | "是" | "有" | "被" | "把"
            | "给" | "让" | "我" | "你" | "他" | "她" | "它" | "咱" | "谁" | "这" | "那"
            | "哪" | "次" | "回" | "趟" | "遍" | "番" | "顿" | "阵" | "元" | "斤" | "吨"
            | "米" | "尺" | "寸" | "亩" | "升" | "岁" | "倍" | "成" | "只" | "匹" | "辆"
            | "艘" | "栋" | "扇" | "双" | "子" | "办" | "半" | "越" | "约" | "动" | "懂"
            | "曾" | "据" | "断" | "接" | "提" | "体"
    )
}

/// 判断单字是否为现代汉语常见可受量词修饰的单音节可数名词（如「这个词」「这个人」「这件事」「加个群」「换个字」）
#[inline]
pub fn is_countable_single_noun(ch: &str) -> bool {
    matches!(
        ch,
        "词" | "字" | "人" | "事" | "点" | "月" | "年" | "周" | "天" | "夜" | "国" | "家"
            | "店" | "厂" | "校" | "院" | "馆" | "站" | "局" | "处" | "科" | "室" | "部"
            | "群" | "班" | "队" | "组" | "团" | "会" | "社" | "党" | "派" | "省" | "市"
            | "县" | "区" | "镇" | "乡" | "村" | "州" | "岛" | "山" | "河" | "湖" | "海"
            | "版" | "包" | "表" | "库" | "键" | "页" | "行" | "列" | "项" | "段" | "句"
            | "章" | "节" | "篇" | "册" | "卷" | "本" | "书" | "题" | "课" | "图" | "画"
            | "歌" | "曲" | "片" | "剧" | "戏" | "号" | "码" | "名" | "姓" | "数" | "值"
            | "率" | "度" | "量" | "步" | "招" | "法" | "方" | "式" | "面" | "边" | "角"
            | "端" | "侧" | "头" | "尾" | "底" | "顶" | "心" | "口" | "眼" | "手" | "脚"
            | "腿" | "脸" | "嘴" | "耳" | "鼻" | "位" | "座" | "间" | "层" | "楼" | "门"
            | "窗" | "墙" | "房" | "屋" | "洞" | "坑" | "沟" | "槽" | "孔" | "盒" | "箱"
            | "袋" | "瓶" | "杯" | "盘" | "碗" | "锅" | "盆" | "桶" | "罐" | "球" | "车"
            | "船" | "机" | "灯" | "钟" | "镜" | "床" | "桌" | "椅" | "柜" | "架" | "菜"
            | "饭" | "汤" | "果" | "瓜" | "蛋" | "肉" | "鱼" | "鸟" | "猫" | "狗" | "马"
            | "牛" | "羊" | "猪" | "鸡" | "虫" | "花" | "草" | "树" | "木" | "叶" | "根"
            | "星" | "云" | "风" | "雨" | "雷" | "电" | "火" | "水" | "土" | "石" | "金"
            | "银" | "铜" | "铁" | "钢" | "网" | "线" | "绳" | "带" | "链" | "环" | "圈"
            | "弯" | "折" | "扣" | "结" | "印" | "痕" | "疤" | "病" | "症" | "癌" | "瘤"
            | "药" | "针" | "刀" | "枪" | "剑" | "炮" | "弹" | "箭" | "盾" | "牌" | "旗"
            | "徽" | "票" | "券" | "卡" | "证" | "照" | "信" | "件" | "帖" | "榜" | "单"
            | "档" | "案" | "例" | "谜" | "梦" | "愿" | "福" | "祸" | "灾" | "难" | "劫"
            | "关" | "坎" | "鬼" | "神" | "仙" | "妖" | "魔" | "怪" | "佛" | "王" | "帝"
            | "皇" | "官" | "将" | "兵" | "贼" | "敌" | "友" | "客" | "主" | "徒" | "师"
            | "匠" | "医" | "生" | "员"
    )
}

#[inline]
fn is_chinese_numeral_word(w: &str) -> bool {
    !w.is_empty() && w.chars().all(crate::lattice::is_pure_numeral_char)
}

#[inline]
fn is_multi_char_unit_word(w: &str) -> bool {
    matches!(
        w,
        "平方" | "平方米" | "平米" | "平方公里" | "平方千米" | "平方厘米" | "平方毫米"
            | "平方分米" | "平方英尺" | "平方英寸" | "平方英里" | "平方公尺" | "平方公分"
            | "立方" | "立方米" | "立方厘米" | "立方毫米" | "公里" | "千米" | "厘米" | "毫米"
            | "分米" | "微米" | "纳米" | "海里" | "英里" | "英尺" | "英寸" | "公尺" | "公分"
            | "光年" | "公顷" | "公斤" | "千克" | "毫克" | "微克" | "克拉" | "毫升" | "千升"
            | "加仑" | "盎司" | "小时" | "钟头" | "分钟" | "毫秒" | "微秒" | "星期" | "礼拜"
            | "个月" | "周年" | "世纪" | "季度" | "辈子" | "昼夜" | "块钱" | "毛钱" | "分钱"
            | "万元" | "千元" | "百元" | "亿元" | "美元" | "欧元" | "日元" | "港币" | "英镑"
            | "韩元" | "千瓦" | "兆瓦" | "吉瓦" | "毫安" | "赫兹" | "分贝" | "摄氏度" | "华氏度"
            | "百分点" | "成新" | "个人"
    )
}

#[inline]
fn is_strict_unit_word(w: &str) -> bool {
    matches!(
        w,
        "平方" | "平方米" | "平米" | "平方公里" | "平方千米" | "平方厘米" | "平方毫米"
            | "平方分米" | "立方" | "立方米" | "公里" | "千米" | "厘米" | "毫米" | "分米"
            | "公斤" | "千克" | "毫克" | "公顷" | "毫升" | "块钱" | "毛钱" | "分钱" | "千瓦"
            | "兆瓦" | "赫兹" | "摄氏度" | "百分点"
    )
}

#[inline]
fn is_single_char_measure_word(w: &str) -> bool {
    matches!(
        w,
        "词" | "字" | "页" | "行" | "列" | "项" | "段" | "句" | "章" | "节" | "篇" | "条"
            | "件" | "次" | "回" | "场" | "遍" | "趟" | "步" | "招" | "层" | "楼" | "门"
            | "间" | "位" | "名" | "家" | "人" | "天" | "月" | "年" | "周" | "岁" | "代"
            | "点" | "分" | "秒" | "倍" | "元" | "块" | "斤" | "米" | "度" | "级" | "等"
            | "类" | "种" | "样" | "款" | "版" | "期" | "届" | "批" | "群" | "组" | "队"
            | "班" | "套" | "份" | "本" | "部" | "台" | "辆" | "座" | "张" | "颗" | "关"
            | "轮" | "波" | "站" | "课" | "题" | "幕" | "集" | "亩" | "克" | "吨" | "升"
            | "寸" | "尺" | "毛" | "角" | "成" | "折" | "平" | "坪" | "栋" | "号" | "室"
            | "厅" | "卫" | "只" | "双" | "对" | "包" | "盒" | "箱" | "瓶" | "杯" | "碗"
            | "盘"
    )
}

#[inline]
fn is_aspectual_preverb_adverb(w: &str) -> bool {
    matches!(
        w,
        "刚" | "刚刚" | "先" | "快" | "已经" | "已" | "终于" | "总算" | "还没"
    )
}

#[inline]
fn is_telic_action_verb(w: &str) -> bool {
    matches!(
        w,
        "收拾" | "整理" | "处理" | "讨论" | "编译" | "构建" | "部署" | "测试" | "调试"
            | "排查" | "修改" | "优化" | "重构" | "检查" | "核对" | "统计" | "汇报"
            | "沟通" | "准备" | "研究" | "复习" | "预习" | "洗漱" | "洗澡" | "洗碗"
            | "洗衣" | "做饭" | "打扫" | "清洁" | "消毒" | "装修" | "搬家" | "打包"
            | "发货" | "派送" | "审批" | "报销" | "结算" | "对账" | "盘点" | "清点"
            | "录入" | "备份" | "更新" | "升级" | "安装" | "下载" | "上传" | "导出"
            | "导入" | "打印" | "复印" | "扫描" | "录制" | "剪辑" | "渲染" | "修图"
            | "排版" | "校对" | "翻译" | "阅读" | "交代" | "安排" | "布置" | "分配"
            | "协调" | "解决" | "回复" | "填写" | "签署" | "办理"
    )
}

#[inline]
fn is_place_or_play_prefix(w: &str) -> bool {
    matches!(
        w,
        "出去" | "出来" | "回来" | "过来" | "过去" | "下去" | "上去" | "进来" | "一起"
            | "一块" | "好好" | "陪你" | "带你" | "找你" | "到处" | "四处" | "怎么"
            | "这么" | "那么" | "很好" | "喜欢" | "开始" | "继续" | "公园" | "海边"
            | "家里" | "外面" | "游乐"
    ) || w.ends_with(['园', '院', '馆', '店', '场', '校', '家', '边', '外', '里'])
}

/// 计算相邻两词块（`prev_word` -> `edge`）的构词法与量词-名词搭配奖励，供整句 Beam Search 与逐段分步选词共同复用
pub(crate) fn word_pair_collocation_bonus(prev_word: &str, edge: &LatticeEdge) -> f32 {
    if prev_word.is_empty() {
        return 0.0;
    }
    let w = edge.text.as_str();
    let mut bonus = 0.0f32;

    // 1. 现代汉语高产单字前缀（反/超/非/无/抗/微/半/零/总/副/准/亚/伪/全/跨/免/防/耐）+ 双字词根构词（如「反+重力」「超+导体」「微+服务」）
    if prev_word == "反" {
        if matches!(
            w,
            "重力" | "引力" | "物质" | "粒子" | "作用" | "方向" | "比例" | "函数" | "矩阵"
                | "对称" | "垄断" | "腐败" | "欺诈" | "洗钱" | "间谍" | "倾销" | "补贴"
                | "制裁" | "人类" | "社会" | "常规" | "直觉" | "常识" | "传统" | "主流"
                | "教材" | "兴奋剂" | "恐"
        ) {
            bonus += 3.95;
        } else if edge.kind == EdgeKind::ChineseWord && edge.syllable_count == 2 && !edge.is_fuzzy {
            bonus += 1.65;
        }
    } else if matches!(prev_word, "超" | "微" | "零" | "无" | "失" | "抗" | "低" | "高")
        && matches!(
            w,
            "重力" | "引力" | "导体" | "流体" | "临界" | "自然" | "负荷" | "声速" | "音速"
                | "光速" | "清晰" | "广角" | "算力" | "延迟" | "并发" | "可用" | "性能"
                | "精度" | "强度" | "密度" | "维度" | "频段" | "功耗"
        )
    {
        bonus += 3.65;
    } else if matches!(
        prev_word,
        "超" | "非" | "无" | "抗" | "微" | "半" | "零" | "总" | "副" | "准" | "亚" | "伪"
            | "全" | "跨" | "免" | "防" | "耐"
    ) && edge.kind == EdgeKind::ChineseWord
        && edge.syllable_count == 2
        && !edge.is_fuzzy
    {
        bonus += 1.45;
    } else if matches!(prev_word, "纯" | "巨" | "贼" | "特" | "真" | "挺")
        && edge.kind == EdgeKind::ChineseWord
        && edge.syllable_count >= 2
        && !edge.is_fuzzy
    {
        bonus += 2.45;
    } else if matches!(
        prev_word,
        "吃" | "喝" | "买" | "卖" | "办" | "搞" | "开" | "拿" | "收" | "交" | "走" | "穿"
    ) && edge.kind == EdgeKind::ChineseWord
        && edge.syllable_count >= 2
        && !edge.is_fuzzy
    {
        bonus += 1.55;
    } else if is_aspectual_preverb_adverb(prev_word)
        && edge.kind == EdgeKind::ChineseWord
        && edge.syllable_count == 2
        && !edge.is_fuzzy
        && !is_chinese_numeral_word(w)
        && !is_strict_unit_word(w)
    {
        bonus += if is_telic_action_verb(w) { 3.15 } else { 1.85 };
    }

    // 1c. 动结式结果补语「动词 + 完」（如「收拾+完」「编译+完」「先整理+完」）
    let ends_with_telic_verb = is_telic_action_verb(prev_word)
        || (prev_word.chars().count() >= 3
            && ["刚刚", "已经", "终于", "总算", "还没", "刚", "先", "快", "已"]
                .iter()
                .find_map(|p| prev_word.strip_prefix(p))
                .is_some_and(is_telic_action_verb));
    if !edge.is_fuzzy && w == "完" && ends_with_telic_verb {
        bonus += 3.35;
    }

    // 1b. 现代汉语高产名词性类后缀（[多字实词] + 区/饭/费/群/店/馆/站/卡/券/感/圈/风/版/号/户/娃）构词补偿，
    //     消除单字后缀因未预组进词库而相对双字动词（如「夫人+去」）额外承受的步长与字频差
    if !edge.is_fuzzy && edge.syllable_count == 1 && prev_word.chars().count() >= 2 && !prev_word.is_ascii() {
        if w == "区" && !matches!(prev_word, "夫人" | "妇人" | "本人" | "别人" | "有人" | "没人" | "个人") {
            bonus += if prev_word.ends_with('人') { 3.65 } else { 2.35 };
        } else if matches!(
            w,
            "饭" | "费" | "群" | "店" | "馆" | "站" | "卡" | "券" | "感" | "圈" | "风" | "版" | "户" | "娃"
        ) && !prev_word.ends_with('的')
        {
            bonus += 2.35;
        }
    }
    if !edge.is_fuzzy && edge.syllable_count == 1 {
        if w == "户" && matches!(prev_word, "公" | "私" | "专" | "开" | "销" | "落" | "过" | "大" | "散") {
            bonus += 3.25;
        } else if w == "娃"
            && matches!(
                prev_word,
                "接" | "送" | "带" | "遛" | "溜" | "晒" | "哄" | "生" | "养" | "抱" | "陪" | "看" | "鸡" | "萌"
            )
        {
            bonus += 3.25;
        } else if w == "行" && matches!(prev_word, "私" | "公" | "支" | "分" | "总" | "同" | "外" | "内") {
            bonus += 2.65;
        }
    }

    // 2. 指代/数量/动词+量词短语（如「这个」「那个」「一个」「每个」「哪个」「几个」「这些」「这种」「换个」「加个」）+ 可数名词 vs 文言代词/虚词
    //    以及封闭类「数词 + 度量衡/单位词/量词」构式（如「四+平方」「七+公斤」「四+块钱」「二十+平方」「三+斤」「三+亩」）
    if is_chinese_numeral_word(prev_word) && is_multi_char_unit_word(w) {
        bonus += 3.45;
    } else if prev_word.chars().count() == 1
        && !is_chinese_numeral_word(prev_word)
        && !matches!(
            prev_word,
            "每" | "各" | "多" | "少" | "数" | "近" | "约" | "超" | "满" | "第" | "开" | "大"
                | "小" | "上" | "下" | "前" | "后" | "好" | "足"
        )
        && is_strict_unit_word(w)
    {
        bonus -= 1.85;
    }

    if matches!(
        prev_word,
        "翻了" | "涨了" | "翻" | "涨" | "增" | "高" | "多" | "快" | "大" | "强" | "贵"
    ) && w.chars().count() >= 2
        && w.ends_with('倍')
        && is_chinese_numeral_word(&w[..w.len() - '倍'.len_utf8()])
    {
        bonus += 3.25;
    }

    if is_classifier_phrase(prev_word) {
        if is_ungrammatical_after_classifier(w) || is_chinese_numeral_word(w) {
            bonus -= 2.65;
        } else if is_countable_single_noun(w) {
            bonus += 3.45;
        } else if edge.kind == EdgeKind::ChineseWord && edge.syllable_count >= 2 && !edge.is_fuzzy {
            bonus += 0.65;
        }
    } else if is_chinese_numeral_word(prev_word)
        || matches!(
            prev_word,
            "这一" | "那一" | "哪一" | "第一" | "第二" | "第三" | "第四" | "第五" | "上一"
                | "下一" | "前一" | "后一" | "另一" | "每一" | "某一" | "同一" | "唯一" | "这"
                | "那" | "哪" | "每" | "某" | "各" | "首" | "末"
        )
    {
        let is_two_char_det = prev_word.chars().count() >= 2 && !is_chinese_numeral_word(prev_word);
        if is_single_char_measure_word(w) {
            bonus += if is_two_char_det { 3.35 } else { 2.25 };
        } else if matches!(
            w,
            "此" | "之" | "乎" | "者" | "也" | "矣" | "焉" | "哉" | "不" | "业" | "曾" | "断"
                | "据" | "接" | "提"
        ) {
            bonus -= 2.45;
        }
    }

    // 3. 现代汉语固定口语/疑问习语「怎么回事/咋回事/一回事/两回事/当回事/这么回事/那么回事」vs 未完系词「会是」
    if matches!(w, "回事" | "一回事") {
        if matches!(
            prev_word,
            "怎么" | "咋" | "什么" | "哪" | "这" | "那" | "这么" | "那么" | "一" | "两" | "三"
                | "几" | "同一" | "另一" | "每" | "当" | "不当" | "没当" | "当成" | "当作"
                | "有" | "没" | "真有" | "确有" | "是" | "不是" | "算"
        ) {
            bonus += 3.85;
        }
    } else if w == "会是" {
        if matches!(
            prev_word,
            "怎么" | "咋" | "这么" | "那么" | "一" | "两" | "三" | "同一" | "另一" | "当"
                | "不当" | "没当" | "当成" | "当作"
        ) {
            bonus -= 1.95;
        }
    } else if matches!(w, "怎么回事" | "是怎么回事") {
        if matches!(
            prev_word,
            "到底" | "究竟" | "是" | "这是" | "那是" | "这" | "那" | "知道" | "不知道"
                | "看看" | "问问" | "说说" | "讲讲" | "搞清楚" | "弄清楚"
        ) {
            bonus += 2.45;
        }
    }
    if matches!(
        w,
        "他" | "她" | "它" | "你" | "我" | "谁" | "这样" | "那样" | "真的" | "假的"
    ) {
        if matches!(prev_word, "怎么会是" | "会是") {
            bonus += 2.65;
        } else if matches!(prev_word, "怎么回事" | "回事" | "一回事" | "两回事") {
            bonus -= 1.85;
        }
    }

    // 4. 固定对举习语「是真是假 / 半真半假」（其余余额/饥饿/受众/人设/痛点/馄饨/戴配件/快递品牌/钱款搭配均已交由百万级统计 Bigram 模型自然覆盖）
    if (prev_word == "是真" && w == "是假") || (prev_word == "半真" && w == "半假") {
        bonus += 3.5;
    }

    bonus
}

#[inline]
fn is_separable_vo_verb_char(c: char) -> bool {
    matches!(
        c,
        '交' | '缴' | '报' | '退' | '免' | '逃' | '补' | '付' | '收' | '汇' | '贷' | '存'
            | '取' | '还' | '借' | '赚' | '挣' | '赔' | '亏' | '花' | '省' | '罚' | '捐'
            | '充' | '续' | '欠' | '请' | '休' | '放' | '开' | '散' | '聚' | '赴' | '上'
            | '下' | '加' | '值' | '排' | '插' | '签' | '写' | '填' | '辞' | '离' | '结'
            | '求' | '订' | '办' | '领' | '挂' | '销' | '买' | '卖' | '打' | '刷' | '发'
            | '验' | '洗' | '泡' | '冲' | '睡' | '理' | '烫' | '染' | '剪' | '跑' | '跳'
            | '唱' | '游' | '吵' | '帮' | '吃' | '受' | '生' | '出' | '回' | '入' | '毕'
            | '创' | '停' | '超' | '租' | '住' | '搬' | '投' | '检' | '记' | '算' | '对'
            | '转'
    )
}

#[inline]
fn is_separable_vo_object_char(c: char) -> bool {
    matches!(
        c,
        '税' | '费' | '款' | '钱' | '账' | '单' | '票' | '价' | '货' | '假' | '班' | '会'
            | '课' | '学' | '业' | '职' | '差' | '婚' | '礼' | '澡' | '觉' | '脸' | '头'
            | '发' | '牙' | '步' | '舞' | '歌' | '泳' | '球' | '牌' | '架' | '警' | '名'
            | '号' | '队' | '卡' | '字' | '约' | '证' | '险' | '车' | '房' | '院' | '门'
            | '国' | '忙' | '亏' | '当' | '罪' | '气' | '火'
    )
}

#[inline]
pub(crate) fn is_vo_intervening_mod(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    matches!(
        s,
        "个" | "了个" | "过个" | "完个" | "一下" | "一会儿" | "半天" | "整天" | "很多"
            | "不少" | "几个" | "几天" | "好几" | "半小时" | "一小时" | "两小时"
    ) || crate::lattice::is_pure_numeral_char(first)
        || is_classifier_phrase(s)
}

pub(crate) fn lookup_separable_vo_bonus(
    lexicon: &CompiledLexicon,
    v_char: char,
    v_syl: &str,
    edge: &LatticeEdge,
) -> f32 {
    if edge.is_fuzzy || edge.syllable_count != 1 || edge.kind != EdgeKind::ChineseChar {
        return 0.0;
    }
    if !is_separable_vo_verb_char(v_char) {
        return 0.0;
    }
    let mut o_chars = edge.text.chars();
    let (Some(o_char), None) = (o_chars.next(), o_chars.next()) else {
        return 0.0;
    };
    if !is_separable_vo_object_char(o_char) {
        return 0.0;
    }
    let o_syl = edge.code_key.trim_matches('\'');
    if v_syl.is_empty() || o_syl.is_empty() {
        return 0.0;
    }
    let vo_key = format!("{v_syl}'{o_syl}");
    let vo_text = format!("{v_char}{o_char}");
    for id in lexicon.syllable_trie().exact_lookup(&vo_key) {
        let entry = lexicon.entry(id);
        if entry.text() == vo_text {
            let vo_cost = entry.cost();
            if vo_cost < 12.6 {
                let cond_cost = (vo_cost - 8.80).max(1.80);
                return (edge.base_cost + 2.70 - cond_cost).clamp(3.20, 11.80);
            }
            break;
        }
    }
    0.0
}

/// 现代汉语动宾离合词拆插还原（如「交了+税」←「交税」、「请个+假」←「请假」、「休两天+假」←「休假」、「辞了+职」←「辞职」）：
/// 直接在零拷贝词库 `lexicon` 中验证还原后的双字词 `VO` 是否为真实高频词条（`cost < 12.6`），
/// 无需手工穷举离合词表，同时自动排除非离合假搭配（如 `*交睡`、`*请加`、`*开回`、`*辞值` 均不在词库中）。
pub(crate) fn separable_vo_bonus_from_code(
    lexicon: &CompiledLexicon,
    prev_word: &str,
    prev_code: &str,
    edge: &LatticeEdge,
) -> f32 {
    if edge.is_fuzzy || edge.syllable_count != 1 || edge.kind != EdgeKind::ChineseChar {
        return 0.0;
    }
    let mut pw_chars = prev_word.chars();
    let Some(v_char) = pw_chars.next() else {
        return 0.0;
    };
    if !is_separable_vo_verb_char(v_char) {
        return 0.0;
    }
    let rest = &prev_word[v_char.len_utf8()..];
    if rest.is_empty() {
        return 0.0;
    }

    let clean_prev = prev_code.trim_matches('\'');
    let v_syl = if let Some((first, _)) = clean_prev.split_once('\'') {
        if rest.chars().count() == 1 {
            let asp_char = rest.chars().next().unwrap();
            if !matches!(asp_char, '了' | '过' | '完' | '着' | '个') {
                return 0.0;
            }
        } else {
            // 支持融合词块 `V + 修饰语`（如「休两天」「请半天」）以及 `V + 了/过/完/着 + 修饰语`（如「排了半天」「请了三天」）
            let mod_rest = rest
                .strip_prefix(['了', '过', '完', '着'])
                .filter(|s| !s.is_empty())
                .unwrap_or(rest);
            if !is_vo_intervening_mod(mod_rest) {
                return 0.0;
            }
        }
        first
    } else {
        let asp_suf = match rest {
            "了" => "le",
            "过" => "guo",
            "完" => "wan",
            "着" => "zhe",
            "个" => "ge",
            _ => return 0.0,
        };
        match clean_prev.strip_suffix(asp_suf) {
            Some(s) if !s.is_empty() => s,
            _ => return 0.0,
        }
    };

    lookup_separable_vo_bonus(lexicon, v_char, v_syl, edge)
}

/// 计算相邻两词块（`prev_word` -> `next_word`）的统计二元语法加成，含四类纯结构化汉语词法/句法回退（不硬编码领域词表）：
/// 1. 精确命中词库 Bigram（`lexicon.bigram_bonus(prev, next)`）；
/// 2. 动体后缀剥离：`next` 为双字 `V+了/过/完/着` 时回退查 `(prev, V)`（对齐 ARPA 语料将「交了/订了/还了/洗了/死了」切为 `V + 了` 的分词粒度）；
/// 3. 指示/数词+量词尾字回退：`prev` 为「这/那/哪/一…+量词」双字词（如「这只」「这把」「那头」「一根」）时回退查 `(量词, next)`；
/// 4. 单字动词 + 3~4 字复合宾语头词回退：`prev` 为单字且 `next` 为 3~4 字词（如「戴 + 隐形眼镜」）时回退查 `(prev, next前2字)`；
/// 5. 汉语话题前置 O-V 逆序回退：`prev` 为多字话题名词且 `next` 为动词性 `V了/V过/V完/V着` 或非虚词单字动词时，
///    回退查询规范动宾语序 `(V, prev)`（如「尾款+付了」←「付+尾款」、「房贷+还了」←「还+房贷」、「作业+交了」←「交+作业」）。
pub(crate) fn effective_bigram_bonus(
    lexicon: &CompiledLexicon,
    prev_word: &str,
    next_word: &str,
) -> f32 {
    if prev_word.is_empty() || next_word.is_empty() || lexicon.bigram_count() == 0 {
        return 0.0;
    }
    let exact = lexicon.bigram_bonus(prev_word, next_word);
    if exact > 0.0 {
        return exact;
    }

    let mut best = 0.0f32;
    let prev_chars = prev_word.chars().count();
    let next_chars = next_word.chars().count();

    // (a0) 前词为双字动体词 `V + 了/过/完/着` 时剥离体标记查 `(V, next)`（支持中文与跨语种，如「发了+货」->「发+货」、「戴着+AirPods」->「戴+AirPods」）
    if !prev_word.is_ascii() && prev_chars == 2 {
        let mut it = prev_word.chars();
        if let (Some(v), Some(suf)) = (it.next(), it.next()) {
            if matches!(suf, '了' | '过' | '完' | '着') {
                let stem = &prev_word[..v.len_utf8()];
                let b = lexicon.bigram_bonus(stem, next_word) * 0.78;
                if b > best {
                    best = b;
                }
            }
        }
    }

    if prev_word.is_ascii() || next_word.is_ascii() {
        return best;
    }

    // (a) 后词为 2~3 字动体/状态变化词 `V/Adj + 了/过/完/着` 的词干回退
    //     （如「作业+交了」->「作业+交」、「搞+糊涂了」->「搞+糊涂」；排除「受不了/吃得了」等可能补语 `X不/得了`）
    let next_aspect_stem: Option<&str> = if next_chars == 2 {
        let mut it = next_word.chars();
        match (it.next(), it.next()) {
            (Some(v), Some(suf)) if matches!(suf, '了' | '过' | '完' | '着') => {
                Some(&next_word[..v.len_utf8()])
            }
            _ => None,
        }
    } else if next_chars == 3 {
        let mut it = next_word.chars();
        match (it.next(), it.next(), it.next()) {
            (Some(c1), Some(c2), Some(suf))
                if matches!(suf, '了' | '过' | '完' | '着') && !matches!(c2, '不' | '得') =>
            {
                Some(&next_word[..c1.len_utf8() + c2.len_utf8()])
            }
            _ => None,
        }
    } else {
        None
    };
    if let Some(stem) = next_aspect_stem {
        let b = lexicon.bigram_bonus(prev_word, stem) * 0.80;
        if b > best {
            best = b;
        }
    }

    // (a2) 口语致使/处置轻动词分布同义三元组 `{弄, 搞} -> 整` 二元语法投射：
    //      书面语料充分统计了 `弄/搞 + 补语`（如 `弄糊涂=4.07, 搞糊涂=3.71`、`弄清楚/搞清楚`、`弄明白/搞明白`、`弄到手/搞到手`），
    //      而口语同义轻动词「整」在书面语中多作定语「整个/整箱」。取 `min(bg(弄, R), bg(搞, R))` 交集可无噪音提取纯致使补语分布。
    if prev_word == "整" {
        let shared_direct = lexicon
            .bigram_bonus("弄", next_word)
            .min(lexicon.bigram_bonus("搞", next_word));
        if shared_direct > 0.0 {
            let b = if next_chars >= 2 {
                shared_direct * 0.95 + 1.45
            } else {
                shared_direct * 0.85
            };
            if b > best {
                best = b;
            }
        }
        if let Some(stem) = next_aspect_stem {
            let shared_stem = lexicon
                .bigram_bonus("弄", stem)
                .min(lexicon.bigram_bonus("搞", stem));
            if shared_stem > 0.0 {
                let b = shared_stem * 0.78;
                if b > best {
                    best = b;
                }
            }
        }
    }

    // (b) 指示/数词+量词短语或「代词/疑问词+程度/范围副词」双字前词尾字回退
    //     （如「这只+猫」->「只+猫」、「这把+伞」->「把+伞」、「我很+饥饿」->「很+饥饿」、「啥也+不要」->「也+不要」）
    if prev_chars == 2 {
        let mut it = prev_word.chars();
        if let (Some(head), Some(tail)) = (it.next(), it.next()) {
            let is_det_or_num = (matches!(
                head,
                '这' | '那' | '哪' | '每' | '某' | '各' | '另' | '同' | '单' | '首'
            ) || crate::lattice::is_pure_numeral_char(head))
                && !(head == '首' && tail == '都');
            let is_degree_tail = matches!(tail, '很' | '太' | '真' | '最' | '更' | '挺' | '蛮' | '超');
            let head_str = &prev_word[..head.len_utf8()];
            let tail_str = &prev_word[head.len_utf8()..];
            let is_scope_adverb_tail = matches!(tail, '也' | '都')
                && (matches!(
                    head,
                    '我' | '你' | '他' | '她' | '它' | '咱' | '您' | '谁' | '啥' | '哪'
                        | '那' | '这' | '再' | '总' | '倒' | '却' | '全' | '各' | '每' | '也'
                ) || lexicon.bigram_bonus(head_str, tail_str) >= 1.0)
                && !(next_chars == 1
                    && matches!(
                        (tail, next_word),
                        ('也', "许" | "门" | "先") | ('都', "督" | "市" | "城")
                    ));
            if is_det_or_num || is_degree_tail || is_scope_adverb_tail {
                let b = lexicon.bigram_bonus(tail_str, next_word) * 0.78;
                if b > best {
                    best = b;
                }
            }
        }
    }

    // (b2) 范围/类同副词后词 `也X / 都X`（2~3 字，如「也行/都行/也好/也是/也不要/也可以」）跨分词粒度桥接：
    //      统计语料将副词「也/都」切为独立单字词（`啥 | 也 | 行`、`啥 | 也 | 不要`），而词典预组了 `也X/都X` 导致直接查 `bg(啥, 也行) == 0`。
    //      仅当语料真实存在 `bg(prev, 也/都) > 0`（3 字后词同时要求 `bg(也/都, tail) > 0`）时才桥接，
    //      故「傻+也行」「水+也行」「杀+也行」「傻+也不要」均为 0，并排除非副词专名/词汇化词条。
    if (2..=3).contains(&next_chars)
        && !matches!(
            next_word,
            "也许" | "也门" | "也先" | "都督" | "都市" | "都城" | "都会" | "都尉"
                | "都护" | "都统" | "都灵" | "都德" | "都铎"
        )
    {
        let mut it = next_word.chars();
        if let Some(head) = it.next() {
            if matches!(head, '也' | '都') {
                let head_str = &next_word[..head.len_utf8()];
                let tail_str = &next_word[head.len_utf8()..];
                let b1 = lexicon.bigram_bonus(prev_word, head_str);
                let b2 = lexicon.bigram_bonus(head_str, tail_str);
                if b1 > 0.0 && (next_chars == 2 || b2 > 0.0) {
                    let b = (b1 * 0.85 + b2 * 0.50).min(2.40);
                    if b > best {
                        best = b;
                    }
                }
            }
        }
    }

    // (c) 单字动词/介词 + 3~4 字复合名词头/尾双字回退（汉语偏正复合词多为中心语后置，如「戴+隐形[眼镜]」「戴+蓝牙[耳机]」）
    if prev_chars == 1 && (3..=4).contains(&next_chars) {
        let head2_end: usize = next_word.chars().take(2).map(char::len_utf8).sum();
        let tail2_start: usize = next_word
            .chars()
            .take(next_chars - 2)
            .map(char::len_utf8)
            .sum();
        let b_head = lexicon.bigram_bonus(prev_word, &next_word[..head2_end]) * 0.80;
        let b_tail = lexicon.bigram_bonus(prev_word, &next_word[tail2_start..]) * 0.85;
        let b = b_head.max(b_tail);
        if b > best {
            best = b;
        }
    }

    // (c2) 双字修饰词 + 3~4 字偏正复合名词双字中心语回退（如「无线+蓝牙[耳机]」->「无线+耳机」）：
    //      仅回退到完整双字中心语（不把「电脑」等双字合成词拆成单字「脑」，避免「改善+脑」误匹配「改善+电脑」）。
    if prev_chars == 2 && (3..=4).contains(&next_chars) {
        let tail2_start: usize = next_word
            .chars()
            .take(next_chars - 2)
            .map(char::len_utf8)
            .sum();
        let b_tail2 = lexicon.bigram_bonus(prev_word, &next_word[tail2_start..]) * 0.82;
        if b_tail2 > best {
            best = b_tail2;
        }
    }

    // (d) 汉语话题前置 O-V 逆序回退（如「尾款+付了」->「付+尾款」、「房贷+还了」->「还+房贷」）
    let is_non_verb_function = |s: &str| -> bool {
        matches!(
            s,
            "的" | "了" | "在" | "是" | "和" | "与" | "或" | "但" | "而" | "把" | "被"
                | "向" | "从" | "对" | "于" | "上" | "下" | "中" | "里" | "内" | "外"
                | "前" | "后" | "不" | "没" | "很" | "更" | "最" | "也" | "都" | "就"
                | "才" | "又" | "再" | "吗" | "呢" | "吧" | "啊" | "呀" | "着" | "过"
                | "得" | "地" | "我" | "你" | "他" | "她" | "它" | "这" | "那" | "哪"
                | "谁" | "个" | "一" | "二" | "两" | "三" | "四" | "五" | "六" | "七"
                | "八" | "九" | "十"
        )
    };
    if let Some(stem) = next_aspect_stem {
        if !is_non_verb_function(stem) {
            let b = lexicon.bigram_bonus(stem, prev_word) * 0.65;
            if b > best {
                best = b;
            }
        }
    } else if next_chars == 1 && prev_chars >= 2 && !is_non_verb_function(next_word) {
        let b = lexicon.bigram_bonus(next_word, prev_word) * 0.50;
        if b > best {
            best = b;
        }
    }

    best
}

/// 判断词块是否为「把」字处置介词或「主语/副词 + 把」融合前导块（如「把」「你把」「他把」「别把」「先把」），
/// 严格排除量词（「一把/这把/打一把/买把」）、局数时间词（「上把/下把/把把」）与器物/动词（「火把/扫把/严把」）。
#[inline]
fn is_ba_preposition_chunk(s: &str) -> bool {
    if s == "把" {
        return true;
    }
    let mut chars = s.chars();
    let Some(c1) = chars.next() else {
        return false;
    };
    let Some(c2) = chars.next() else {
        return false;
    };
    match chars.next() {
        None => {
            c2 == '把'
                && matches!(
                    c1,
                    '我' | '你' | '他' | '她' | '它' | '咱' | '您' | '谁' | '别' | '不' | '没'
                        | '未' | '莫' | '勿' | '先' | '再' | '又' | '还' | '就' | '才' | '都'
                        | '也' | '只' | '仅' | '总' | '常' | '早' | '已' | '刚' | '快' | '真'
                        | '直' | '却' | '反' | '竟' | '便' | '即' | '则' | '而' | '并' | '或'
                        | '若' | '宁' | '非' | '误' | '错' | '该' | '应' | '必' | '可' | '能'
                        | '会' | '要' | '想' | '去' | '请' | '让' | '得' | '曾' | '更' | '为'
                        | '忙' | '将'
                )
        }
        Some(c3) => {
            chars.next().is_none()
                && c3 == '把'
                && !crate::lattice::is_pure_numeral_char(c1)
                && !crate::lattice::is_pure_numeral_char(c2)
                && !matches!(c1, '这' | '那' | '哪' | '每' | '第')
                && !matches!(
                    c2,
                    '几' | '多' | '半' | '大' | '小' | '数' | '撒' | '手' | '把' | '个'
                )
        }
    }
}

/// 判断光标前上文末尾是否为处置介词「把」（排除「打一把」「上把」「这把」「火把」「拖把」等量词/局数词/器物词尾）
#[inline]
fn context_ends_with_ba_preposition(context_tail: &[String]) -> bool {
    if context_tail.last().map(String::as_str) != Some("把") {
        return false;
    }
    if context_tail.len() == 1 {
        return true;
    }
    let tail2 = &context_tail[context_tail.len() - 2];
    if is_ba_preposition_chunk(tail2) {
        return true;
    }
    let Some(c1) = tail2.chars().next() else {
        return false;
    };
    !crate::lattice::is_pure_numeral_char(c1)
        && !matches!(
            c1,
            '这' | '那' | '哪' | '每' | '各' | '某' | '另' | '上' | '下' | '前' | '后' | '头'
                | '同' | '单' | '首' | '个' | '把' | '几' | '多' | '大' | '小' | '整' | '满'
                | '火' | '扫' | '拖' | '车' | '门' | '刀' | '枪' | '挡' | '伞' | '壶' | '刹'
                | '手' | '握' | '扶' | '摇' | '严' | '倒' | '拜' | '撒' | '过' | '玩' | '来'
                | '买' | '拿' | '洗' | '打' | '带' | '抓' | '捏' | '攥' | '推' | '拉'
        )
}

/// 判断以「把」开头的 2~3 字词是否为已完结的「把 + 受事宾语 NP」（如「把我」「把他」「把门」「把事情」「把手机」），
/// 严格排除未完结的指示/数量/领属定语块（如「把这」「把这个」「把一个」「把所有」「把你的」）以及动词/名词性「把*」词条（如「把握」「把握好」「把手」「把关」）。
#[inline]
fn is_fused_ba_object_np(s: &str) -> bool {
    if s.ends_with('的') {
        return false;
    }
    let mut chars = s.chars();
    if chars.next() != Some('把') {
        return false;
    }
    let Some(c2) = chars.next() else {
        return false;
    };
    match chars.next() {
        None => !matches!(
            c2,
            '这' | '那' | '哪' | '此' | '该' | '其' | '每' | '有' | '在' | '由' | '与' | '手'
                | '柄' | '握' | '戏' | '关' | '脉' | '持' | '守' | '控' | '玩' | '捉' | '女'
                | '头' | '式' | '子' | '儿' | '总' | '酒' | '盏' | '风' | '斋' | '妹' | '尿'
                | '稳' | '牢' | '住' | '好' | '着' | '弄' | '揽' | '舵' | '位' | '字' | '把'
                | '角' | '口'
        ),
        Some(_c3) => {
            chars.next().is_none()
                && (matches!(s, "把大家" | "把大伙")
                    || (!crate::lattice::is_pure_numeral_char(c2)
                        && !matches!(
                            c2,
                            '这' | '那' | '哪' | '此' | '该' | '其' | '每' | '各' | '某' | '几'
                                | '多' | '半' | '所' | '全' | '整' | '部' | '大' | '许' | '很'
                                | '更' | '不' | '相' | '原' | '已' | '应' | '只' | '好' | '握'
                                | '持' | '玩' | '弄' | '住' | '着' | '妹' | '角' | '口' | '门'
                                | '交' | '兄'
                        )))
        }
    }
}

/// 排除方位词、动态助词、语气助词、虚词、性质形容词及抽象派生词缀，仅允许实体中心语单字参与偏正复合词中心语投射
#[inline]
fn is_non_head_nominal_tail_char(ch: char) -> bool {
    matches!(
        ch,
        '的' | '了' | '着' | '过' | '得' | '地' | '们' | '子' | '儿' | '头'
            | '吧' | '吗' | '呢' | '啊' | '呀' | '啦' | '嘛' | '哦' | '噢' | '呗' | '哈' | '呐'
            | '里' | '上' | '下' | '中' | '内' | '外' | '前' | '后' | '时'
            | '间' | '性' | '化' | '度' | '率' | '感' | '力' | '人' | '员'
            | '者' | '家' | '师' | '生' | '没' | '有' | '是' | '在' | '去'
            | '来' | '法' | '方' | '面' | '点' | '处' | '次' | '个' | '些'
            | '大' | '小' | '多' | '少' | '高' | '低' | '长' | '短' | '快'
            | '慢' | '好' | '坏' | '早' | '晚' | '新' | '旧' | '真' | '假'
            | '深' | '浅' | '美'
    )
}

/// 现代汉语语法结构与虚词同音搭配奖励（在 Beam Search 转移时实时消歧「再/在」「吧/把」「的/地/得」「了/乐」）
fn grammar_transition_bonus(
    lexicon: &CompiledLexicon,
    state: &BeamState,
    prev_word: &str,
    edge: &LatticeEdge,
    n: usize,
    has_common_exact_whole_word: bool,
    context_has_ba: bool,
) -> f32 {
    let mut bonus = word_pair_collocation_bonus(prev_word, edge);
    let w = edge.text.as_str();
    let is_end = edge.end == n && edge.start > 0;

    // 0a2. 汉语右向中心语复合名词缩合验证（`[双字修饰词 M] + [2~3字下位名词 XH]` ← 词库三字复合词 `MH`，
    //      如「落地+机柜/衣柜/书柜/电视柜」←「落地柜」、「折叠+餐桌」←「折叠桌」、「落地+台灯」←「落地灯」）：
    //      直接在零拷贝音节 Trie 上验证缩合词 `MH` 是否真实收录于词库（零堆内存分配），
    //      自动拉开真实定中复合词对同音音译人名/生僻词（如 `*罗迪机柜`、`*落第机柜`）的统计差距。
    if !has_common_exact_whole_word
        && !edge.is_fuzzy
        && edge.kind == EdgeKind::ChineseWord
        && (2..=3).contains(&edge.syllable_count)
        && !w.is_ascii()
        && !w.starts_with([
            '不', '没', '很', '太', '更', '最', '也', '都', '已', '正', '在', '再', '又', '还', '就', '才',
            '各', '每', '某', '这', '那', '哪',
        ])
        && !w.chars().next().is_some_and(crate::lattice::is_pure_numeral_char)
        && edge.code_key.bytes().filter(|&b| b != b'\'').count() == edge.end.saturating_sub(edge.start)
    {
        if let Some(last_char) = w.chars().next_back() {
            if !is_non_head_nominal_tail_char(last_char) {
                if let Some(prev_e) = state.edges.iter().rev().find(|e| !e.text.is_empty()) {
                    if !prev_e.is_fuzzy
                        && prev_e.kind == EdgeKind::ChineseWord
                        && prev_e.syllable_count == 2
                        && prev_e.text.chars().count() == 2
                        && !prev_e.text.is_ascii()
                        && !prev_e.text.starts_with([
                            '第', '不', '没', '无', '非', '别', '莫', '勿', '我', '你', '他', '她',
                            '它', '咱', '这', '那', '哪', '每', '各', '某', '什', '怎', '如', '多',
                        ])
                        && !prev_e
                            .text
                            .chars()
                            .next()
                            .is_some_and(crate::lattice::is_pure_numeral_char)
                        && !prev_e.text.ends_with(['了', '着', '过', '完', '的', '得', '个', '不'])
                        && !(prev_e.text.ends_with('地') && prev_e.code_key.ends_with("'de"))
                        && !is_prepredicate_modifier_adverb(&prev_e.text)
                        && !matches!(
                            prev_e.text.as_str(),
                            "可以" | "能够" | "应该" | "应当" | "需要" | "必须" | "可能" | "愿意"
                                | "希望" | "决定" | "准备" | "开始" | "继续" | "一起" | "一同"
                                | "一块" | "比较" | "超级" | "随便" | "如果" | "因为" | "所以"
                                | "虽然" | "但是" | "而且" | "或者" | "欧阳" | "司马" | "上官"
                                | "诸葛" | "东方" | "皇甫" | "慕容" | "宇文" | "长孙" | "令狐"
                        )
                        && prev_e.code_key.bytes().filter(|&b| b != b'\'').count()
                            == prev_e.end.saturating_sub(prev_e.start)
                        && effective_bigram_bonus(lexicon, &prev_e.text, w) == 0.0
                    {
                        let prev_code = prev_e.code_key.trim_matches('\'');
                        let last_syl = edge
                            .code_key
                            .trim_matches('\'')
                            .rsplit('\'')
                            .next()
                            .unwrap_or("");
                        if !prev_code.is_empty() && !last_syl.is_empty() {
                            let syl_trie = lexicon.syllable_trie();
                            if let Some(nd1) = syl_trie.advance_node(0, prev_code) {
                                if let Some(nd2) = syl_trie.advance_node(nd1, "'") {
                                    if let Some(nd3) = syl_trie.advance_node(nd2, last_syl) {
                                        let target_len = prev_e.text.len() + last_char.len_utf8();
                                        for id in syl_trie.exact_entries(nd3) {
                                            let et = lexicon.entry(id).text();
                                            if et.len() == target_len
                                                && et.starts_with(&prev_e.text)
                                                && et.ends_with(last_char)
                                            {
                                                bonus += 1.75;
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 0a. 动宾离合词拆插（`V了/V过/V完/V个 + [可选数量/时量补语] + O` 或 `V + 数量/时量补语 + O`，
    //     如「交了+税」「请了+三天+假」「请+一个+假」「休两天+假」「开了+一下午+会」「洗了+个+澡」「睡了+一+觉」）
    //     与句末双「了」构式（`V了O了`，如「交了税了」）
    if !has_common_exact_whole_word {
        let state_vo_bonus = |st_edges: &[LatticeEdge], target: &LatticeEdge| -> f32 {
            let mut rev = st_edges.iter().rev().filter(|e| !e.text.is_empty());
            let Some(last_e) = rev.next() else {
                return 0.0;
            };
            let direct = separable_vo_bonus_from_code(lexicon, &last_e.text, &last_e.code_key, target);
            if direct > 0.0 {
                return direct;
            }
            if matches!(last_e.text.as_str(), "了" | "过" | "完" | "着") {
                if let Some(v_e) = rev.next() {
                    if v_e.text.chars().count() == 1 {
                        let combined_word = format!("{}{}", v_e.text, last_e.text);
                        let combined_code = format!("{}'{}", v_e.code_key, last_e.code_key);
                        let b = separable_vo_bonus_from_code(
                            lexicon,
                            &combined_word,
                            &combined_code,
                            target,
                        );
                        if b > 0.0 {
                            let v_refund = if v_e.kind == EdgeKind::ChineseChar
                                && !v_e.is_fuzzy
                                && !is_common_sentence_particle(&v_e.text)
                            {
                                1.50
                            } else {
                                0.0
                            };
                            return b + v_refund;
                        }
                    }
                }
            } else if is_vo_intervening_mod(&last_e.text) {
                // 允许动宾离合词中间插入 1 个数量/时量修饰语（如「请了+三天+假」「请+一个+假」「休+两天+假」「洗了+个+澡」）
                if let Some(prev_e) = rev.next() {
                    let b = separable_vo_bonus_from_code(lexicon, &prev_e.text, &prev_e.code_key, target);
                    if b > 0.0 {
                        return b * 0.85;
                    }
                    if matches!(prev_e.text.as_str(), "了" | "过" | "完" | "着") {
                        if let Some(v_e) = rev.next() {
                            if v_e.text.chars().count() == 1 {
                                let combined_word = format!("{}{}", v_e.text, prev_e.text);
                                let combined_code = format!("{}'{}", v_e.code_key, prev_e.code_key);
                                let b2 = separable_vo_bonus_from_code(
                                    lexicon,
                                    &combined_word,
                                    &combined_code,
                                    target,
                                );
                                if b2 > 0.0 {
                                    return b2 * 0.85;
                                }
                            }
                        }
                    } else if !prev_e.is_fuzzy && prev_e.text.chars().count() == 1 {
                        if let Some(v_char) = prev_e.text.chars().next() {
                            let b3 = lookup_separable_vo_bonus(
                                lexicon,
                                v_char,
                                prev_e.code_key.trim_matches('\''),
                                target,
                            );
                            if b3 > 0.0 {
                                // 裸单字动词 `V + 数量/时量 + O`（如「请+一个+假」「休+两天+假」）中，
                                // `V` 多背了 1.50 的孤立单字步长惩罚（相对 `请了` 整词），一并退还以对齐概率标尺。
                                let v_refund = if prev_e.kind == EdgeKind::ChineseChar
                                    && !is_common_sentence_particle(&prev_e.text)
                                {
                                    1.50
                                } else {
                                    0.0
                                };
                                return b3 + v_refund;
                            }
                        }
                    }
                }
            }
            0.0
        };

        let vo_b = state_vo_bonus(&state.edges, edge);
        if vo_b > 0.0 {
            bonus += vo_b;
        } else if w == "了" && is_end && !edge.is_fuzzy {
            if let Some(o_pos) = state.edges.iter().rposition(|e| !e.text.is_empty()) {
                let o_edge = &state.edges[o_pos];
                if state_vo_bonus(&state.edges[..o_pos], o_edge) > 0.0 {
                    bonus += 2.65;
                }
            }
        }
    }

    // 00. 抑制无分隔符连续输入中「英文词/兜底单字母 <-> 简拼碎片」的伪拼接
    //     （如 `iphone` 硬拆成 `IP + h'o[海鸥] + ne`、`xcode` 拆成 `x[下] + code`、`url` 拆成 `u + r'l[人类]`）；
    //     仅当用户在英文词末尾正敲入句尾单个声母（`edge.end == n` 且为单声母 `ChineseChar`，如 `ppty`）时保留自然预览。
    if state.edges.last().is_some_and(|last| !last.text.is_empty()) {
        if let Some(prev_e) = state.edges.iter().rev().find(|e| !e.text.is_empty()) {
            let is_eng_kind = |k: EdgeKind| {
                matches!(
                    k,
                    EdgeKind::EnglishWord | EdgeKind::EnglishPrefixCompletion | EdgeKind::EnglishRaw
                )
            };
            let is_single_consonant_char = |e: &LatticeEdge| {
                e.kind == EdgeKind::ChineseChar
                    && e.code_key.len() == 1
                    && !matches!(e.code_key.as_str(), "a" | "e" | "o")
            };
            let prev_eng = is_eng_kind(prev_e.kind);
            let curr_eng = is_eng_kind(edge.kind);
            let prev_jp = prev_e.kind == EdgeKind::AbbrevPinyin || is_single_consonant_char(prev_e);
            let curr_jp = edge.kind == EdgeKind::AbbrevPinyin
                || (is_single_consonant_char(edge) && !is_end);
            if (prev_eng && curr_jp) || (prev_jp && curr_eng) {
                bonus -= 5.5;
            }
        }
    }

    // 0b. 严格物理度量单位（毫升/厘米/毫米/公斤/千克/平方米/立方米…）不能在无前驱数词的句首凭空起头（如 `*毫升出了钱…`）
    if edge.start == 0 && edge.end < n && prev_word.is_empty() && is_strict_unit_word(w) {
        bonus -= 2.55;
    }

    // 0c. 词库驱动的汉语中心语素话题前置 O-V 校验（如「贷款+还了」←词库「还款/还贷」、「尾款+交了」←「交款」、
    //     「余款+结了」←「结款」、「快递费+付了」←「付费」、「账单+付了」←「付账」、「车票+退了」←「退票」）：
    //     不硬编码名词或动词表，直接查 `lexicon` 中 `V + 前词中心语素` 是否为真实高频双字动宾词（`cost < 13.0`）。
    if !has_common_exact_whole_word && !edge.is_fuzzy && !w.is_ascii() {
        let v_stem: Option<(char, &str)> = if edge.kind == EdgeKind::ChineseWord
            && edge.syllable_count == 2
            && w.chars().count() == 2
        {
            let mut it = w.chars();
            match (it.next(), it.next()) {
                (Some(v), Some(suf))
                    if matches!(suf, '了' | '过' | '完' | '着')
                        && is_separable_vo_verb_char(v) =>
                {
                    edge.code_key
                        .trim_matches('\'')
                        .split_once('\'')
                        .map(|(vs, _)| (v, vs))
                }
                _ => None,
            }
        } else if is_end && edge.kind == EdgeKind::ChineseChar && edge.syllable_count == 1 {
            w.chars()
                .next()
                .filter(|&v| is_separable_vo_verb_char(v))
                .map(|v| (v, edge.code_key.trim_matches('\'')))
        } else {
            None
        };
        if let (Some((v_char, v_syl)), Some(prev_e)) = (
            v_stem,
            state.edges.iter().rev().find(|e| !e.text.is_empty()),
        ) {
            let p_chars: Vec<char> = prev_e.text.chars().collect();
            let p_syls: Vec<&str> = prev_e.code_key.trim_matches('\'').split('\'').collect();
            if !prev_e.is_fuzzy
                && !prev_e.text.is_ascii()
                && (2..=4).contains(&p_chars.len())
                && p_chars.len() == p_syls.len()
            {
                let mut best_vo_cost = f32::INFINITY;
                // 优先核验中心尾字（偏正复合词如 贷[款]、快递[费]、车[票]、房[租]），次查首字（如 [账]单 -> 付账）
                let probes: [(char, &str, bool); 2] = [
                    (p_chars[p_chars.len() - 1], p_syls[p_syls.len() - 1], true),
                    (p_chars[0], p_syls[0], false),
                ];
                for (o_char, o_syl, is_tail) in probes {
                    if o_char == v_char
                        || matches!(
                            o_char,
                            '的' | '了' | '着' | '过' | '得' | '地' | '吗' | '呢' | '吧' | '啊' | '呀' | '啦' | '人' | '子' | '儿' | '头' | '们'
                        )
                    {
                        continue;
                    }
                    let limit = if is_tail { 13.6 } else { 12.6 };
                    let vo_key = format!("{v_syl}'{o_syl}");
                    let vo_text = format!("{v_char}{o_char}");
                    for id in lexicon.syllable_trie().exact_lookup(&vo_key) {
                        let entry = lexicon.entry(id);
                        if entry.text() == vo_text {
                            let c = entry.cost();
                            if c < limit && c < best_vo_cost {
                                best_vo_cost = c;
                            }
                            break;
                        }
                    }
                }
                if best_vo_cost.is_finite() {
                    // 统一给予温和的话题前置动宾补偿（不按 VO 静态词频拉大「借款(名词高词频)」与「结款(动词)」的差距）
                    bonus += 2.35;
                }
            }
        }
    }

    // 0d. 现代汉语「把字句」处置/致使构式句法约束与轻动词词库三元组校验（如「你把我整糊涂了」「你把我整无语了」「把事情整复杂了」）：
    //     1) 禁止跨语块破句粘连：`把 / 你把 / 他把` 之后紧接的代词必然充当 `把` 的受事宾语，绝不能越界与后方动词/副词粘连成主谓块
    //        （如 `*你把 + [我正]`、`*你把 + [我真(纠错)]`、`*你把 + [我告]`）；仅保留复数/领属/机构亲属定中块（`我们/我的/我家/我国`）；
    //     2) `[把 + 受事NP]` 之后的谓语中心槽位禁止纯进行副词「正」与感叹程度副词「真」占位（杜绝 `*把我正糊涂了`、`*把我真无语了`），
    //        并为口语致使轻动词 `整/搞/弄` 补偿孤立单字步长税；
    //     3) 当词库同时收录 `弄R` 与 `搞R`（如 `弄复杂/搞复杂`、`弄丢了/搞丢了`）时，零拷贝赋予口语同义致使结构 `整 + R` 同等组合支撑。
    if !has_common_exact_whole_word {
        let prev_is_ba_prep = if state.edges.is_empty() {
            context_has_ba
        } else {
            is_ba_preposition_chunk(prev_word)
        };
        if prev_is_ba_prep
            && edge.kind == EdgeKind::ChineseWord
            && w.chars().count() == 2
        {
            let mut wc = w.chars();
            if let (Some(p), Some(second)) = (wc.next(), wc.next()) {
                let valid_pronoun_np_tail = if edge.is_fuzzy {
                    matches!(second, '们' | '的' | '家' | '俩' | '人')
                } else {
                    matches!(
                        second,
                        '们' | '的' | '家' | '俩' | '人' | '我' | '你' | '乡' | '心' | '手' | '物'
                            | '等' | '辈' | '党' | '州' | '系' | '方' | '处' | '国' | '校' | '司'
                            | '院' | '店' | '厂' | '军' | '队' | '部' | '组' | '班' | '省' | '市'
                            | '县' | '村' | '镇' | '妈' | '爸' | '哥' | '姐' | '弟' | '妹' | '叔'
                            | '姨' | '爷' | '奶' | '娃' | '儿' | '女' | '妻' | '夫'
                    )
                };
                if matches!(p, '我' | '你' | '他' | '她' | '它' | '咱') && !valid_pronoun_np_tail {
                    bonus -= 5.40;
                }
            }
        }

        let mut rev_non_empty = state.edges.iter().rev().filter(|e| !e.text.is_empty());
        let prev_e_opt = rev_non_empty.next();
        let prev2_e_opt = rev_non_empty.next();
        if let Some(prev_e) = prev_e_opt {
            // 对齐 `单字主语/副词 + 融合把字宾语`（如 `你+把我`、`他+把我`、`我+把你`）与预组双字词的步长标尺：
            // 统计语料切分为 `你 | 把 | 我`，而词表融合了 `把我` 导致 `bg("你", "把我") == 0`，使首字 `你` 多背孤立单字税而被 `泥巴+我正` 压过。
            let curr_is_fused_ba_np = !edge.is_fuzzy
                && edge.kind == EdgeKind::ChineseWord
                && is_fused_ba_object_np(w);
            if curr_is_fused_ba_np
                && !prev_e.is_fuzzy
                && prev_e.kind == EdgeKind::ChineseChar
                && matches!(
                    prev_e.text.as_str(),
                    "你" | "我" | "他" | "她" | "它" | "咱" | "您" | "谁" | "别" | "先" | "快"
                )
            {
                bonus += 1.75;
            }

            let prev_is_fused_ba_np = !prev_e.is_fuzzy
                && prev_e.kind == EdgeKind::ChineseWord
                && is_fused_ba_object_np(&prev_e.text);
            let prev_is_split_ba_np = !prev_e.is_fuzzy
                && !prev_e.text.is_ascii()
                && !prev_e.text.ends_with(['了', '着', '过', '完', '的'])
                && !is_numeral_measure_phrase(&prev_e.text)
                && !prev_e
                    .text
                    .starts_with(['这', '那', '哪', '每', '各', '某', '一', '两', '几', '不', '没', '所', '全', '整'])
                && (prev2_e_opt.is_some_and(|p2| is_ba_preposition_chunk(&p2.text))
                    || (prev2_e_opt.is_none() && context_has_ba));
            if prev_is_fused_ba_np || prev_is_split_ba_np {
                if w == "真" || (w.starts_with('真') && edge.is_fuzzy) {
                    bonus -= 3.60;
                } else if !edge.is_fuzzy && edge.end < n {
                    if w == "正" {
                        bonus -= 2.65;
                    } else if matches!(w, "整" | "搞" | "弄")
                        && edge.code_key.len() == edge.end.saturating_sub(edge.start)
                    {
                        bonus += 3.35;
                    }
                }
            }

            if !edge.is_fuzzy
                && prev_e.text == "整"
                && !prev_e.is_fuzzy
                && prev_e.code_key == "zheng"
                && !w.is_ascii()
                && edge.code_key.bytes().filter(|&b| b != b'\'').count()
                    == edge.end.saturating_sub(edge.start)
                && effective_bigram_bonus(lexicon, "整", w) == 0.0
            {
                let (stem_txt, stem_code) = if w.chars().count() >= 2
                    && w.ends_with('了')
                    && edge.code_key.ends_with("'le")
                    && !w.ends_with("不了")
                    && !w.ends_with("得了")
                {
                    (
                        &w[..w.len() - '了'.len_utf8()],
                        edge.code_key
                            .trim_matches('\'')
                            .strip_suffix("'le")
                            .unwrap_or(""),
                    )
                } else {
                    (w, edge.code_key.trim_matches('\''))
                };
                if !stem_code.is_empty()
                    && (stem_txt.chars().count() >= 2 || w.ends_with('了'))
                    && !matches!(stem_txt, "权" | "钱" | "鬼" | "卫生")
                {
                    let syl_trie = lexicon.syllable_trie();
                    let has_prefixed = |verb_py: &str, verb_ch: char| -> bool {
                        let Some(n1) = syl_trie.advance_node(0, verb_py) else {
                            return false;
                        };
                        let Some(n2) = syl_trie.advance_node(n1, "'") else {
                            return false;
                        };
                        let Some(n3) = syl_trie.advance_node(n2, stem_code) else {
                            return false;
                        };
                        let want_len = verb_ch.len_utf8() + stem_txt.len();
                        syl_trie.exact_entries(n3).iter().any(|id| {
                            let et = lexicon.entry(id).text();
                            et.len() == want_len
                                && et.starts_with(verb_ch)
                                && et.ends_with(stem_txt)
                        })
                    };
                    if has_prefixed("nong", '弄') && has_prefixed("gao", '搞') {
                        bonus += 4.85;
                    }
                }
            }
        }
    }

    // 0. 封闭类「数词 + 多音节单位词 / 单字度量词 + 名词」独立性偏差补偿（PMI Compensation）：
    //    词库仅预组了极少数数字+单位（如仅收「十平方」未收「四平方/五平方/七平方」），多段拼接天然比预组整词多计一次
    //    ln(Z) 与单字步长惩罚；在整串不存在高频精确单条整词（保护「石河子」「适应力」「急性期」）时，对齐其联合概率标尺。
    if !has_common_exact_whole_word {
        if is_chinese_numeral_word(prev_word) && is_multi_char_unit_word(w) {
            bonus += if edge.is_fuzzy { 3.20 } else { 4.00 };
        } else if n >= 6 && !edge.is_fuzzy && is_numeral_measure_phrase(prev_word) {
            if edge.kind == EdgeKind::ChineseWord && edge.syllable_count >= 2 {
                bonus += 2.15;
            } else if w == "地" && prev_word.ends_with(['亩', '块', '片', '寸', '分']) {
                bonus += 3.35;
            }
        } else if n >= 7 && !edge.is_fuzzy {
            if is_chinese_numeral_word(prev_word) && is_single_char_measure_word(w) {
                bonus += 1.65;
            } else if is_single_char_measure_word(prev_word)
                && state
                    .edges
                    .iter()
                    .rev()
                    .filter(|e| !e.text.is_empty())
                    .nth(1)
                    .is_some_and(|e| is_chinese_numeral_word(&e.text))
                && (edge.kind == EdgeKind::ChineseWord
                    || is_countable_single_noun(w)
                    || w == "地")
            {
                bonus += 2.25;
            }
        }
    }

    // 1. 句末语气助词（吧/吗/呢/啊/呀/啦/呗/嘛） vs 句末未完介词结构（把/别把/先把/再把）
    if matches!(w, "吧" | "吗" | "呢" | "啊" | "呀" | "啦" | "呗" | "嘛") {
        if is_end {
            if prev_word.chars().count() >= 2 {
                bonus += 1.45;
            } else if !prev_word.is_empty() {
                bonus += 0.95;
            }
        } else if edge.start == 0
            && edge.end < n
            && prev_word.is_empty()
            && is_clause_final_modal_particle(w)
        {
            bonus -= 1.65;
        } else if edge.end < n {
            bonus -= 0.55;
        }
    }
    // 1b. 动体句末构式「[双字全拼 V了] + 完整语气助词（吧/吗/呢/啊/呀/啦）」（如「付了+吧」「还了+吧」「结了+吧」「退了+吧」「买了+吧」）：
    //     词库仅预组极少数三字词（如仅收「服了吧」未收「付了吧」），致使「付了+吧」相对「服了吧」多计一次词频分母与步长（~5.7 分落差），
    //     同时也易被非动体双字词「欢乐+吧」或句末同音实字「买了+八/把」抢占；
    //     要求前后段均为完整全拼（排除 `plea` 中 `pl` 简拼展开成「跑了+啊」及句尾单声母残片）。
    if !has_common_exact_whole_word
        && is_end
        && !edge.is_fuzzy
        && edge.kind == EdgeKind::ChineseChar
        && matches!(w, "吧" | "吗" | "呢" | "啊" | "呀" | "啦")
        && edge.code_key.len() == edge.end.saturating_sub(edge.start)
        && crate::pinyin::is_valid_syllable(&edge.code_key)
    {
        if let Some(prev_e) = state.edges.iter().rev().find(|e| !e.text.is_empty()) {
            let prev_code_letters = prev_e.code_key.bytes().filter(|&b| b != b'\'').count();
            let prev_raw_len = prev_e.end.saturating_sub(prev_e.start);
            if prev_e.kind == EdgeKind::ChineseWord
                && !prev_e.is_fuzzy
                && prev_code_letters <= prev_raw_len
                && prev_e.text.chars().count() == 2
                && prev_e.text.ends_with('了')
                && prev_e.code_key.ends_with("'le")
            {
                bonus += 4.25;
            }
        }
    }
    // 1c. 长句远距离话题前置 O…V 统计呼应（如「尾款什么时候付」「房贷明天还」「作业今晚交」「机票什么时候订」）：
    //     不硬编码任何名词或动词表，直接用统计 Bigram 核验规范动宾语序 `(w, earlier_topic)` 的强度。
    if !edge.is_fuzzy
        && is_end
        && edge.syllable_count == 1
        && !w.is_ascii()
        && !is_common_sentence_particle(w)
        && lexicon.bigram_count() > 0
    {
        let mut best_echo = 0.0f32;
        for earlier in state.edges.iter().rev().filter(|e| !e.text.is_empty()).skip(1).take(4) {
            if earlier.text.chars().count() >= 2 && !earlier.text.is_ascii() {
                let b = lexicon.bigram_bonus(w, &earlier.text);
                if b >= 2.2 {
                    best_echo = best_echo.max(b * 0.45);
                }
            }
        }
        bonus += best_echo;
    }
    if is_end {
        if w == "把"
            && !matches!(
                prev_word,
                "一" | "两" | "三" | "四" | "五" | "几" | "这" | "那" | "每" | "大" | "小" | "火" | "刀" | "手"
            )
        {
            bonus -= 1.65;
        } else if matches!(
            w,
            "别把" | "先把" | "再把" | "就把" | "要把" | "快把" | "请把" | "没把" | "都把" | "还把" | "又把" | "才把" | "却把" | "总把"
        ) {
            bonus -= 2.35;
        }
        if w == "了" && !prev_word.is_empty() {
            bonus += 0.55;
        }
        if prev_word == "怎么会" && w == "是" {
            bonus -= 1.65;
        }
    }
    if edge.end == n {
        if matches!(w, "怎么回事" | "是怎么回事" | "这是怎么回事" | "回事") {
            bonus += 0.85;
        } else if w == "怎么会是" {
            bonus -= 1.25;
        }
    }
    if prev_word == "是" && w == "别把" {
        bonus -= 1.20;
    }

    // 2. 「再」vs「在」语法功能与句式呼应（如「现在再研究一下」「你再反思排查一下」vs「现在在哪里」「现在在开会」）
    let is_lexical_zai_word = matches!(
        w,
        "在家" | "在场" | "在线" | "在内" | "在世" | "在职" | "在座" | "在逃" | "在即"
            | "在望" | "在乎" | "在意" | "在行" | "在理" | "在野" | "在朝" | "在案" | "在册"
            | "在编" | "在籍" | "在押" | "在位" | "在于" | "在先" | "在后"
    );
    let is_zai_verb_phrase =
        w.starts_with('在') && w.chars().count() >= 2 && !is_lexical_zai_word && w != "你在" && w != "我在";

    if w == "再" {
        if matches!(
            prev_word,
            "现在" | "先" | "稍后" | "以后" | "回头" | "明天" | "下次" | "改天" | "等会"
                | "一会儿" | "之后" | "后来" | "然后" | "接着" | "不妨" | "不如" | "还要"
                | "还得" | "需要" | "可以" | "应该" | "决定" | "准备" | "重新" | "继续"
        ) || state
            .edges
            .iter()
            .any(|e| matches!(e.text.as_str(), "先" | "首先" | "稍后" | "回头" | "等会"))
        {
            bonus += 1.45;
        } else if matches!(prev_word, "你" | "我" | "他" | "她" | "我们" | "你们" | "咱们" | "大家")
            && edge.end < n
        {
            bonus += 0.45;
        }
    } else if w == "在" || is_zai_verb_phrase {
        if prev_word.ends_with('在') {
            // 抑制「现在 + 在」「现在 + 在研究」这类叠字进行体粘连
            bonus -= if is_zai_verb_phrase { 2.65 } else { 0.95 };
        }
    }

    if prev_word == "在" || prev_word == "你在" || prev_word == "我在" {
        if matches!(
            w,
            "哪" | "哪里" | "哪儿" | "这" | "这里" | "这儿" | "那" | "那里" | "那儿" | "家"
                | "家里" | "公司" | "学校" | "医院" | "路上" | "车上" | "网上" | "线上"
                | "现场" | "外地" | "国外" | "国内" | "外面" | "里面" | "上面" | "下面"
                | "旁边" | "一起" | "一块" | "干嘛" | "干什么" | "做什么" | "忙什么" | "上班"
                | "上课" | "开会" | "吃饭" | "睡觉" | "休息" | "忙" | "看书" | "学习" | "工作"
                | "如图"
        ) || (w.chars().count() >= 2
            && w.ends_with(['里', '上', '下', '内', '外', '中', '旁', '边', '处']))
        {
            bonus += 1.45;
        }
    } else if prev_word == "再" || prev_word == "你再" || prev_word == "我再" {
        let is_action_verb = matches!(
            w,
            "研究" | "优化" | "排查" | "检查" | "测试" | "修改" | "确认" | "考虑" | "讨论"
                | "分析" | "处理" | "解决" | "尝试" | "核对" | "完善" | "调整" | "沟通"
                | "联系" | "发" | "看" | "试" | "想" | "说" | "问" | "找" | "改" | "加"
                | "买" | "做" | "来" | "去"
        );
        if is_action_verb || (edge.kind == EdgeKind::ChineseWord && (state.edges.len() >= 2 || prev_word != "再")) {
            bonus += 1.35;
        }
    }

    // 尝试/反复动量补语（一下/一遍/一次/一会儿/一点/一番/一趟/看看/试试/说说/想想）在现代汉语中与「再」强呼应，与进行体「在」语法互斥
    if matches!(
        w,
        "一下" | "一遍" | "一次" | "一会儿" | "一点" | "一番" | "一趟" | "看看" | "试试" | "说说" | "想想"
    ) {
        let has_zai_again = state
            .edges
            .iter()
            .rev()
            .take(4)
            .any(|e| matches!(e.text.as_str(), "再" | "你再" | "我再" | "先再") || e.text.starts_with("再"));
        let has_zai_prog = state.edges.iter().rev().take(4).any(|e| {
            let t = e.text.as_str();
            matches!(t, "在" | "你在" | "我在")
                || (t.starts_with('在')
                    && t.chars().count() >= 2
                    && !matches!(
                        t,
                        "在家" | "在场" | "在线" | "在内" | "在世" | "在职" | "在座" | "在乎" | "在意" | "在于"
                    ))
        });
        if has_zai_again {
            bonus += 1.85;
        } else if has_zai_prog {
            bonus -= 2.45;
        }
    }

    // 3. 结构助词/时态助词（的/了/着/过/地/得）与动结补语框架（刚/先/快 + V + 完）的黏着与步长补偿：
    // 词库中部分词自带预组三字词（如「处理完」「下载完」「狭窄的」作为单条词只计 1 次步长），而同构高频短语
    // （如「刚+收拾+完」「先+整理+完」「编译+完」）需多步组合（额外承担单字 cost 与 3.25 步长惩罚）。
    if !has_common_exact_whole_word && !edge.is_fuzzy {
        if is_aspectual_preverb_adverb(prev_word)
            && edge.kind == EdgeKind::ChineseWord
            && edge.syllable_count == 2
            && !is_chinese_numeral_word(w)
            && !is_strict_unit_word(w)
        {
            bonus += 2.25;
        } else if w == "完" && prev_word.chars().count() >= 2 && !prev_word.is_ascii() {
            let stripped_telic = prev_word.chars().count() >= 3
                && ["刚刚", "已经", "终于", "总算", "还没", "刚", "先", "快", "已"]
                    .iter()
                    .find_map(|p| prev_word.strip_prefix(p))
                    .is_some_and(is_telic_action_verb);
            let preceded_by_aspect_adv = stripped_telic
                || state
                    .edges
                    .iter()
                    .rev()
                    .filter(|e| !e.text.is_empty())
                    .nth(1)
                    .is_some_and(|e| is_aspectual_preverb_adverb(&e.text));
            if is_telic_action_verb(prev_word) || stripped_telic {
                bonus += if preceded_by_aspect_adv { 3.65 } else { 2.95 };
            } else if prev_word.chars().count() == 2
                && preceded_by_aspect_adv
                && !is_place_or_play_prefix(prev_word)
                && !is_chinese_numeral_word(prev_word)
                && !is_classifier_phrase(prev_word)
                && !matches!(prev_word, "刚正" | "现正")
            {
                bonus += 4.35;
            }
        }
    }
    if prev_word.chars().count() >= 2 || state.edges.len() >= 2 {
        if w == "的" {
            bonus += 2.25;
        } else if matches!(w, "了" | "着" | "过" | "地" | "得") {
            bonus += 1.35;
        }
    }

    // 3a. 现代汉语高产口语程度补语构式「[双/多字精确词] + 死了」（如「麻烦死了」「生气死了」「心疼死了」「委屈死了」「搞笑死了」「磨叽死了」「吓人死了」）：
    //     词库仅预组极少数（如「烦死了」「气死了」「无聊死了」「郁闷死了」），其余同构短语需以「双字词 + 死了」拼接，
    //     相比「单字 + 三字预组词」或「模糊三字词 + 了（享 +1.90 助词加成）」天然少享助词加成且词库中「死了」代价偏高（12.55）；
    //     在整串无高频精确整词且前后段均非模糊音时补齐其标尺（对「合同/纸张/发票…」等可撕实物名词则对应补偿「撕了」）。
    if !has_common_exact_whole_word && !edge.is_fuzzy && matches!(w, "死了" | "撕了") {
        let curr_code_letters = edge.code_key.bytes().filter(|&b| b != b'\'').count();
        let curr_raw_len = edge.end.saturating_sub(edge.start);
        if curr_code_letters <= curr_raw_len {
            if let Some(prev_e) = state.edges.iter().rev().find(|e| !e.text.is_empty()) {
                let prev_code_letters = prev_e.code_key.bytes().filter(|&b| b != b'\'').count();
                let prev_raw_len = prev_e.end.saturating_sub(prev_e.start);
                if prev_e.kind == EdgeKind::ChineseWord
                    && !prev_e.is_fuzzy
                    && prev_code_letters <= prev_raw_len
                    && prev_e.text.chars().count() >= 2
                    && !prev_e.text.is_ascii()
                    && !is_chinese_numeral_word(&prev_e.text)
                    && !is_strict_unit_word(&prev_e.text)
                {
                    // 现代汉语「把字句」处置式（`把 + NP + V了`，如「把海报撕了」「把封面撕了」「把信撕了」「把合同撕了」）
                    // 在句法上只能接及物处置动词「撕了」，绝不接不及物程度补语「死了」；
                    // 非把字句中「死了」为主（+3.05），「撕了」保留温和补偿（+1.65）以稳进候选池交由端侧大模型按世界知识裁决（如「合同撕了」）。
                    let in_ba_disposal = (context_has_ba && state.edges.len() <= 2)
                        || prev_e.text.starts_with('把')
                        || state
                            .edges
                            .iter()
                            .rev()
                            .filter(|e| !e.text.is_empty())
                            .take(3)
                            .any(|e| e.text == "把" || e.text.starts_with('把'));
                    if in_ba_disposal {
                        if w == "撕了" {
                            bonus += if is_end { 3.05 } else { 2.25 };
                        }
                    } else if w == "死了" {
                        bonus += if is_end { 3.05 } else { 2.25 };
                    } else if w == "撕了" {
                        bonus += if is_end { 1.65 } else { 1.15 };
                    }
                }
            }
        }
    }

    // 3b. 领属/定语助词「的 / *的」后接单音节实体名词（如「百姓的+钱」「公司的+车」）与句末方位词抑制（杜绝 `*百姓的前`）
    let after_possessive_de = prev_word == "的"
        || (prev_word.chars().count() >= 2
            && prev_word.ends_with('的')
            && !matches!(
                prev_word,
                "目的" | "标的" | "有的" | "真的" | "假的" | "是的" | "好的" | "对的"
            ));
    if after_possessive_de {
        if !edge.is_fuzzy
            && edge.syllable_count == 1
            && (matches!(
                w,
                "钱" | "水" | "肉" | "酒" | "茶" | "血" | "汗" | "力" | "气" | "命" | "权" | "利" | "债" | "账"
            ) || (is_countable_single_noun(w) && !matches!(w, "前" | "后" | "内" | "外" | "上" | "下" | "中" | "里")))
        {
            bonus += 3.25;
        } else if w == "前" && is_end {
            bonus -= 2.65;
        }
    }

    // 3c. 常见动体结构「V了 + 钱/事/力」及能愿助动词「才会/才能/才敢 + 单字动词」句法补偿
    if matches!(
        prev_word,
        "出了" | "花了" | "交了" | "付了" | "捐了" | "退了" | "借了" | "欠了" | "赚了" | "挣了" | "亏了" | "拿了" | "收了" | "给了" | "赔了"
    ) && matches!(
        w,
        "钱" | "事" | "力" | "门" | "国" | "错" | "血" | "汗" | "名" | "声" | "问题" | "故障" | "事故"
    ) {
        bonus += 3.95;
    }
    if matches!(
        prev_word,
        "才会" | "才能" | "才敢" | "才肯" | "就会" | "就能" | "不会" | "不能" | "可以" | "愿意" | "应该"
    ) && !edge.is_fuzzy
        && edge.syllable_count == 1
        && matches!(
            w,
            "出" | "来" | "去" | "买" | "卖" | "给" | "跟" | "做" | "干" | "信" | "投" | "交" | "付" | "退" | "走" | "吃" | "看" | "说" | "用"
        )
    {
        bonus += 2.85;
    }

    // 3d. 中文词组后接常见英文技术缩写（如「趁现在 AI」「调用 API」「设计 UI」）加分，防止被冷门单字如「趁现在艾」干扰
    if prev_word.chars().count() >= 2
        && !prev_word.is_ascii()
        && edge.kind == EdgeKind::EnglishWord
        && matches!(
            w,
            "AI" | "API" | "UI" | "App" | "VIP" | "PPT" | "PDF" | "GPU" | "CPU" | "SDK" | "LLM" | "GPT" | "iOS" | "Mac" | "Web"
        )
    {
        bonus += 1.85;
    }

    // 4. 「得」后接程度/结果补语搭配
    if prev_word == "得"
        && matches!(
            w,
            "很" | "好" | "快" | "慢" | "多" | "少" | "远" | "近" | "早" | "晚" | "高" | "低"
                | "清楚" | "明白" | "出来" | "下去" | "不了" | "不起" | "不得" | "完" | "到" | "住"
        )
    {
        bonus += 1.15;
    }

    // 5. 句末悬空系动词「不是」与谓前频率副词「不时」句法完整性约束：
    //    - 现代汉语中系动词「不是」不受纯程度副词（非常/十分/极度/稍微/略微/轻微/严重）或存现「有/无」词（略有/稍有/如有/伴有）直接修饰，
    //      且在频率/持续副词（偶尔/经常/常常/反复/持续）之后若处于句末（`is_end`，无后续宾语/表语，区别于 `偶尔不是很好`），孤立「不是」句法残缺；
    //    - 「不时」为谓词前频率副词（如「不时出现」），不能在多段短语末尾充当不及物谓语（杜绝 `*偶尔不时`、`*胸口不时`）。
    if is_end
        && !edge.is_fuzzy
        && edge.kind == EdgeKind::ChineseWord
        && edge.code_key == "bu'shi"
    {
        if w == "不是" && is_non_copula_clause_final_modifier(prev_word) {
            bonus -= 1.45;
        } else if w == "不时" {
            bonus -= if matches!(prev_word, "偶尔" | "经常" | "常常" | "反复" | "持续" | "不断") {
                4.85
            } else {
                1.45
            };
        }
    }

    bonus
}

/// 封闭类谓词前状语副词（频率、程度、时间持续、情态方式）：
/// 用于恢复汉语 `S + Adv + P`（如「胃部 + 偶尔 + 不适」「身体 + 偶尔 + 不适」「睡眠 + 严重 + 不足」）
/// 被中间状语截断的一阶马尔可夫词库统计搭配 `bg(S, P)`。
pub fn is_prepredicate_modifier_adverb(word: &str) -> bool {
    matches!(
        word,
        "偶尔" | "经常" | "常常" | "往往" | "总是" | "老是" | "一向" | "一直"
            | "依然" | "仍然" | "依旧" | "暂时" | "反复" | "持续" | "不断" | "渐渐" | "逐渐"
            | "稍微" | "稍许" | "略微" | "有点" | "有些" | "略有" | "稍有" | "偶有" | "常有"
            | "十分" | "非常" | "特别" | "格外" | "极其" | "极度" | "相当"
            | "明显" | "严重" | "轻微" | "突然" | "忽然" | "已经" | "曾经" | "刚刚"
    )
}

/// 句末孤立无宾语时不能直接接系动词「不是」的程度/频率/存现修饰词
pub(crate) fn is_non_copula_clause_final_modifier(prev_word: &str) -> bool {
    matches!(
        prev_word,
        "非常" | "十分" | "极度" | "极其" | "格外" | "稍微" | "略微" | "轻微" | "严重"
            | "偶尔" | "经常" | "常常" | "反复" | "持续" | "不断"
            | "略有" | "稍有" | "偶有" | "常有" | "如有" | "若有" | "伴有" | "伴随" | "毫无" | "并无"
    )
}

/// 计算跨谓词前状语副词 `adv_word` 的 `earlier_word -> edge` 二元统计搭配与四字复合词内聚加成
pub(crate) fn skip_adverbial_bigram_bonus(
    lexicon: &CompiledLexicon,
    earlier_word: &str,
    earlier_code_opt: Option<&str>,
    adv_word: &str,
    edge: &LatticeEdge,
) -> f32 {
    if earlier_word.is_empty()
        || !is_prepredicate_modifier_adverb(adv_word)
        || edge.is_fuzzy
        || edge.kind != EdgeKind::ChineseWord
        || edge.syllable_count < 2
        || edge.text.is_ascii()
        || earlier_word.is_ascii()
        || earlier_word.chars().count() < 2
        || edge.text.chars().count() < 2
        || earlier_word == edge.text
    {
        return 0.0;
    }
    let edge_code_letters = edge.code_key.bytes().filter(|&b| b != b'\'').count();
    if edge_code_letters != edge.end.saturating_sub(edge.start) {
        return 0.0;
    }
    let bg = effective_bigram_bonus(lexicon, earlier_word, &edge.text);
    let mut bonus = if bg >= 1.8 {
        (bg * 0.68).min(3.40)
    } else {
        0.0
    };
    if earlier_word.chars().count() == 2 && edge.text.chars().count() == 2 {
        if let Some(ec) = earlier_code_opt {
            let ec_clean = ec.trim_matches('\'');
            let wc_clean = edge.code_key.trim_matches('\'');
            let ec_syls = ec_clean.split('\'').count();
            if !ec_clean.is_empty() && !wc_clean.is_empty() {
                let keys_to_try = if ec_syls >= 2 {
                    vec![format!("{ec_clean}'{wc_clean}")]
                } else {
                    crate::decoder::split_raw_pinyin_to_char_spans(ec_clean, 0, ec_clean.len(), earlier_word)
                        .map(|sps| {
                            let joined = sps
                                .iter()
                                .map(|s| s.code_key.as_str())
                                .collect::<Vec<_>>()
                                .join("'");
                            vec![format!("{joined}'{wc_clean}")]
                        })
                        .unwrap_or_default()
                };
                let compound_text = format!("{earlier_word}{}", edge.text);
                for compound_key in keys_to_try {
                    for id in lexicon.syllable_trie().exact_lookup(&compound_key) {
                        let entry = lexicon.entry(id);
                        if entry.text() == compound_text && entry.cost() < 15.6 {
                            bonus = bonus.max(2.45);
                            break;
                        }
                    }
                }
            }
        }
    }
    bonus
}

/// 智能盘古之白格式化：在中英文 Token 交界处自动插入半角空格
fn format_segments(edges: &[LatticeEdge], auto_space: bool) -> String {
    let mut out = String::new();
    let mut prev_is_ascii: Option<bool> = None;

    for edge in edges {
        if edge.text.is_empty() {
            continue;
        }
        let curr_is_ascii = edge.text.is_ascii();
        if auto_space {
            if let Some(prev_ascii) = prev_is_ascii {
                // 中英交界或两个独立英文单词之间自动加空格
                if prev_ascii != curr_is_ascii || (prev_ascii && curr_is_ascii) {
                    out.push(' ');
                }
            }
        } else if prev_is_ascii == Some(true) && curr_is_ascii {
            out.push(' ');
        }
        out.push_str(&edge.text);
        prev_is_ascii = Some(curr_is_ascii);
    }
    out
}

/// 从光标前上文中提取末尾若干个关键词，用于跨句 Bigram 衔接
fn extract_context_tail_words(context: &str) -> Vec<String> {
    let trimmed = context.trim_end_matches(|c: char| c.is_whitespace() || "，。！？、：；,.!?:;\"'“”（）()".contains(c));
    if trimmed.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let len = chars.len();
    let mut tails = Vec::new();
    for window in [4usize, 3, 2, 1] {
        if len >= window {
            let slice: String = chars[len - window..].iter().collect();
            tails.push(slice);
        }
    }
    tails
}

/// 将无 `'` 分隔符的用户词条原始拼音区间 `[start..end]` 按汉字个数拆分为逐字对应的 `SegmentSpan`
pub(crate) fn split_raw_pinyin_to_char_spans(
    input: &str,
    start: usize,
    end: usize,
    text: &str,
) -> Option<Vec<SegmentSpan>> {
    let chars: Vec<char> = text.chars().collect();
    let k = chars.len();
    if k < 2 || text.is_ascii() || start >= end || end > input.len() {
        return None;
    }
    let raw = &input[start..end];
    let mut cuts = Vec::with_capacity(k);
    if raw.len() == k {
        cuts.resize(k, 1);
    } else if !find_k_syllable_cuts(raw, k, false, &mut cuts) {
        cuts.clear();
        if !find_k_syllable_cuts(raw, k, true, &mut cuts) {
            return None;
        }
    }
    if cuts.len() != k {
        return None;
    }
    let mut out = Vec::with_capacity(k);
    let mut cur = start;
    for (idx, step) in cuts.into_iter().enumerate() {
        let next_end = (cur + step).min(end);
        if next_end > cur {
            let code_piece = input[cur..next_end].trim_matches('\'').to_string();
            out.push(SegmentSpan {
                start: cur,
                end: next_end,
                text: chars[idx].to_string(),
                code_key: if code_piece.is_empty() {
                    input[cur..next_end].to_string()
                } else {
                    code_piece
                },
            });
            cur = next_end;
        }
    }
    (out.len() == k).then_some(out)
}

fn find_k_syllable_cuts(
    rem: &str,
    k: usize,
    allow_fuzzy_or_abbrev: bool,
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
        let ok = if !allow_fuzzy_or_abbrev {
            crate::pinyin::is_valid_or_alias_syllable(clean)
        } else {
            clean.len() <= 6
        };
        if ok {
            out_cuts.push(rem.len());
            return true;
        }
        return false;
    }
    let max_len = (clean.len() - (k - 1)).min(6);
    // 第一轮优先匹配完整合法全拼音节（长音节优先）
    for len in (2..=max_len).rev() {
        let piece = &clean[..len];
        if crate::pinyin::is_valid_or_alias_syllable(piece) {
            out_cuts.push(lead_apos + len);
            if find_k_syllable_cuts(&clean[len..], k - 1, allow_fuzzy_or_abbrev, out_cuts) {
                return true;
            }
            out_cuts.pop();
        }
    }
    // 单字母合法韵母音节（a / e / o）
    if matches!(clean.as_bytes()[0], b'a' | b'e' | b'o') {
        out_cuts.push(lead_apos + 1);
        if find_k_syllable_cuts(&clean[1..], k - 1, allow_fuzzy_or_abbrev, out_cuts) {
            return true;
        }
        out_cuts.pop();
    }
    // 宽松模式：允许模糊音或单字母声母简拼
    if allow_fuzzy_or_abbrev {
        let fuzzy = crate::pinyin::FuzzyPinyinConfig::default();
        for len in (2..=max_len).rev() {
            let piece = &clean[..len];
            if !crate::pinyin::is_valid_syllable(piece)
                && (!fuzzy.expand_fuzzy(piece).is_empty()
                    || !crate::pinyin::lookup_adjacent_invalid(piece).is_empty())
            {
                out_cuts.push(lead_apos + len);
                if find_k_syllable_cuts(&clean[len..], k - 1, true, out_cuts) {
                    return true;
                }
                out_cuts.pop();
            }
        }
        out_cuts.push(lead_apos + 1);
        if find_k_syllable_cuts(&clean[1..], k - 1, true, out_cuts) {
            return true;
        }
        out_cuts.pop();
    }
    false
}

/// 将单条晶格图边（如多字中文词 `0..9 "wo'shi'yong" -> "我使用"`）拆解为逐个独立音节区间
/// 这样预编辑音节栏中的每一个拼音音节都有精确对应的 `[start..end]` 字节范围与单字
fn split_edge_into_syllables(input: &str, edge: &LatticeEdge) -> Vec<SegmentSpan> {
    if !edge.code_key.contains('\'') {
        if let Some(spans) =
            split_raw_pinyin_to_char_spans(input, edge.start, edge.end, &edge.text)
        {
            return spans;
        }
        let raw_code = input
            .get(edge.start..edge.end)
            .unwrap_or(edge.code_key.as_str())
            .trim_matches('\'');
        return vec![SegmentSpan {
            start: edge.start,
            end: edge.end,
            text: edge.text.clone(),
            code_key: if raw_code.is_empty() {
                edge.code_key.clone()
            } else {
                raw_code.to_string()
            },
        }];
    }

    let syls: Vec<&str> = edge
        .code_key
        .split('\'')
        .filter(|s| !s.is_empty())
        .collect();
    let chars: Vec<char> = edge.text.chars().collect();
    let total_syl_len: usize = syls.iter().map(|s| s.len()).sum();
    let span_len = edge.end.saturating_sub(edge.start);

    // 若该边包含模糊音/纠错、半拼补全或显式隔音符，导致各音节与原输入字节并非逐段等长（例如 `gangshou` 模糊匹配到
    // `gan'shou` 时，贪心 `starts_with("gan")` 会把 `gang` 的韵尾 `g` 错误粘到后一音节成 `gshou`；
    // 又如 `gangsou` 匹配 `gan'shou` 时总长虽同为 7，但真实切分应为 `4 + 3` 而非 `3 + 4`），
    // 先在整条边内部做全音节回溯对齐，保证每个音节切在真实拼音边界上。
    let raw_edge_slice = input.get(edge.start..edge.end).unwrap_or("");
    let need_backtrack_align = !raw_edge_slice.is_empty()
        && edge.kind != EdgeKind::AbbrevPinyin
        && span_len != syls.len()
        && (edge.is_fuzzy || total_syl_len != span_len || raw_edge_slice.contains('\''));
    if need_backtrack_align {
        let fuzzy = crate::pinyin::FuzzyPinyinConfig::default();
        if let Some(aligned_ranges) = align_edge_syllables(raw_edge_slice, &syls, &fuzzy) {
            let mut aligned_out = Vec::with_capacity(aligned_ranges.len());
            for (idx, (rel_s, rel_e)) in aligned_ranges.into_iter().enumerate() {
                let s = edge.start + rel_s;
                let e = edge.start + rel_e;
                let actual_code = input
                    .get(s..e)
                    .unwrap_or(syls[idx])
                    .trim_matches('\'')
                    .to_string();
                let ch_text = chars
                    .get(idx)
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| edge.text.clone());
                aligned_out.push(SegmentSpan {
                    start: s,
                    end: e,
                    text: ch_text,
                    code_key: if actual_code.is_empty() {
                        syls[idx].to_string()
                    } else {
                        actual_code
                    },
                });
            }
            if !aligned_out.is_empty() {
                return aligned_out;
            }
        }
    }

    let mut out = Vec::with_capacity(syls.len());
    let mut cur = edge.start;

    for (idx, &syl) in syls.iter().enumerate() {
        while cur < edge.end && input.as_bytes().get(cur) == Some(&b'\'') {
            cur += 1;
        }
        let next_end = if idx + 1 == syls.len() {
            edge.end
        } else if edge.kind == EdgeKind::AbbrevPinyin || span_len == syls.len() {
            // 首字母简拼词条（如 `wzj` -> `wei'zi'ji`）：每个音节固定对应 1 个输入字母
            (cur + 1).min(edge.end)
        } else if total_syl_len == span_len {
            (cur + syl.len()).min(edge.end)
        } else {
            // 若存在混拼/半拼（如 `dif` -> `di'fang`、`zme` -> `zen'me`）或模糊音/纠错导致长度不等，
            // 为后续每个音节至少预留 1 字节，依次尝试：原音节前缀 -> 模糊音/纠错音节 -> 字典音节首字母前缀 -> 任意合法音节
            let rem = &input[cur..edge.end];
            let rem_syls_after = syls.len().saturating_sub(idx + 1);
            let max_try = rem.len().saturating_sub(rem_syls_after).min(6);
            let mut matched_len = 1.min(rem.len());
            if syl.len() <= max_try && rem[..max_try].starts_with(syl) {
                matched_len = syl.len();
            } else {
                let fuzzy = crate::pinyin::FuzzyPinyinConfig::default();
                let mut found = false;
                for try_len in (2..=max_try).rev() {
                    let piece = &rem[..try_len];
                    if fuzzy.expand_fuzzy(piece).iter().any(|(s, _)| s == syl)
                        || crate::pinyin::is_adjacent_key_match(piece, syl)
                    {
                        matched_len = try_len;
                        found = true;
                        break;
                    }
                }
                if !found {
                    for try_len in (1..=syl.len().min(max_try)).rev() {
                        if syl.starts_with(&rem[..try_len])
                            && (try_len == 1 || crate::pinyin::is_valid_syllable(&rem[..try_len]))
                        {
                            matched_len = try_len;
                            found = true;
                            break;
                        }
                    }
                }
                if !found {
                    for try_len in (1..=max_try).rev() {
                        if crate::pinyin::is_valid_syllable(&rem[..try_len]) {
                            matched_len = try_len;
                            break;
                        }
                    }
                }
            }
            (cur + matched_len).min(edge.end)
        };
        if next_end > cur {
            let actual_code = input
                .get(cur..next_end)
                .unwrap_or(syl)
                .trim_matches('\'')
                .to_string();
            let ch_text = chars
                .get(idx)
                .map(|c| c.to_string())
                .unwrap_or_else(|| edge.text.clone());
            out.push(SegmentSpan {
                start: cur,
                end: next_end,
                text: ch_text,
                code_key: if actual_code.is_empty() {
                    syl.to_string()
                } else {
                    actual_code
                },
            });
            cur = next_end;
        }
    }

    if out.is_empty() {
        out.push(SegmentSpan {
            start: edge.start,
            end: edge.end,
            text: edge.text.clone(),
            code_key: edge.code_key.clone(),
        });
    }
    out
}

/// 在单条多音节边内部对原始输入切片 `raw` 与目标拼音序列 `syls` 做回溯边界对齐，
/// 返回每个音节在 `raw` 内的相对字节区间 `(start, end)`，杜绝前后鼻音模糊时把 `gang` 切成 `gan + g...`。
fn align_edge_syllables(
    raw: &str,
    syls: &[&str],
    fuzzy: &crate::pinyin::FuzzyPinyinConfig,
) -> Option<Vec<(usize, usize)>> {
    fn piece_matches(
        piece: &str,
        target: &str,
        fuzzy: &crate::pinyin::FuzzyPinyinConfig,
    ) -> u8 {
        if piece == target {
            3
        } else if piece.len() >= 2
            && (fuzzy.expand_fuzzy(piece).iter().any(|(s, _)| s == target)
                || crate::pinyin::is_adjacent_key_match(piece, target))
        {
            2
        } else if !piece.is_empty() && target.starts_with(piece) {
            1
        } else {
            0
        }
    }

    fn dfs(
        raw: &str,
        pos: usize,
        syls: &[&str],
        fuzzy: &crate::pinyin::FuzzyPinyinConfig,
        out: &mut Vec<(usize, usize)>,
    ) -> bool {
        let mut cur = pos;
        while cur < raw.len() && raw.as_bytes()[cur] == b'\'' {
            cur += 1;
        }
        if syls.is_empty() {
            return cur >= raw.len();
        }
        let target = syls[0];
        if syls.len() == 1 {
            let piece = raw[cur..].trim_end_matches('\'');
            if piece_matches(piece, target, fuzzy) > 0 {
                out.push((cur, raw.len()));
                return true;
            }
            return false;
        }
        let rem = &raw[cur..];
        let rem_after = syls.len() - 1;
        let max_try = rem.len().saturating_sub(rem_after).min(6);
        if max_try == 0 {
            return false;
        }
        // 按匹配质量（3=精确音节，2=模糊音/手误音节，1=简拼/半音节前缀）分轮回溯，优先采用高置信切分
        for tier in [3u8, 2, 1] {
            for try_len in (1..=max_try).rev() {
                if !rem.is_char_boundary(try_len) {
                    continue;
                }
                let piece = &rem[..try_len];
                if piece.contains('\'') {
                    continue;
                }
                if piece_matches(piece, target, fuzzy) == tier {
                    out.push((cur, cur + try_len));
                    if dfs(raw, cur + try_len, &syls[1..], fuzzy, out) {
                        return true;
                    }
                    out.pop();
                }
            }
        }
        false
    }

    let mut out = Vec::with_capacity(syls.len());
    if dfs(raw, 0, syls, fuzzy, &mut out) {
        Some(out)
    } else {
        None
    }
}

/// 当首选为词库中精确 2 字「限定词（这/那/哪/每）+ 量词」词条时，沿零拷贝 `syllable_trie`
/// 检索其 1~2 音节延续词条，仅按词库自身统计搭配强度 `bigram_bonus(W, N) >= 4.0` 选取最高分补全。
fn find_determiner_classifier_completion(
    lexicon: &CompiledLexicon,
    top: &Candidate,
) -> Option<(String, String)> {
    if !(top.tag == "[词库]" || top.tag.starts_with("[记忆"))
        || top.segments.len() != 1
        || top.syllable_spans.len() != 2
    {
        return None;
    }
    let mut chars = top.text.chars();
    let (Some(det_c), Some(clf_c), None) = (chars.next(), chars.next(), chars.next()) else {
        return None;
    };
    if !matches!(det_c, '这' | '那' | '哪' | '每') || crate::lattice::is_pure_numeral_char(clf_c) {
        return None;
    }

    let syl_trie = lexicon.syllable_trie();
    let det_syl = top.syllable_spans[0].code_key.as_str();
    let clf_syl = top.syllable_spans[1].code_key.as_str();
    let has_num_clf = |num_syl: &str, num_c: char| -> bool {
        let Some(p1) = syl_trie.advance_node(0, num_syl) else {
            return false;
        };
        let Some(p2) = syl_trie.advance_node(p1, "'") else {
            return false;
        };
        let Some(nd) = syl_trie.advance_node(p2, clf_syl) else {
            return false;
        };
        for id in syl_trie.exact_entries(nd) {
            let mut it = lexicon.entry(id).text().chars();
            if matches!((it.next(), it.next(), it.next()), (Some(a), Some(b), None) if a == num_c && b == clf_c)
            {
                return true;
            }
        }
        false
    };
    if !has_num_clf("yi", '一') || !(has_num_clf("liang", '两') || has_num_clf("ji", '几')) {
        return None;
    }

    let d1 = syl_trie.advance_node(0, det_syl)?;
    let d2 = syl_trie.advance_node(d1, "'")?;
    let w_node = syl_trie.advance_node(d2, clf_syl)?;
    if !syl_trie
        .exact_entries(w_node)
        .into_iter()
        .any(|id| lexicon.entry(id).text() == top.text)
    {
        return None;
    }
    let sep_node = syl_trie.advance_node(w_node, "'")?;

    let mut stack: Vec<(u32, u8, u8)> = vec![(sep_node, 0, 1)];
    let mut visited = 0usize;
    let mut best: Option<(f32, f32, String, String)> = None;

    while let Some((node_idx, byte_depth, tail_syls)) = stack.pop() {
        visited += 1;
        if visited > 2048 {
            break;
        }
        let node = syl_trie.node(node_idx);
        if byte_depth > 0 {
            for id in node.exact_entries() {
                let entry = lexicon.entry(id);
                if entry.is_english() {
                    continue;
                }
                let et = entry.text();
                if !et.starts_with(&top.text) {
                    continue;
                }
                let noun = &et[top.text.len()..];
                if noun.chars().count() != tail_syls as usize {
                    continue;
                }
                let bonus = lexicon.bigram_bonus(&top.text, noun);
                if bonus < 4.0 {
                    continue;
                }
                let cost = entry.cost();
                let is_better = match &best {
                    None => true,
                    Some((b_bonus, b_cost, b_text, _)) => {
                        bonus > *b_bonus
                            || (bonus == *b_bonus
                                && (cost < *b_cost
                                    || (cost == *b_cost && et < b_text.as_str())))
                    }
                };
                if is_better {
                    best = Some((
                        bonus,
                        cost,
                        et.to_string(),
                        entry.syllable_key().to_string(),
                    ));
                }
            }
        }
        if byte_depth < 14 {
            for (ch, child_idx) in node.transitions() {
                if ch.is_ascii_lowercase() {
                    stack.push((child_idx, byte_depth + 1, tail_syls));
                } else if ch == b'\'' && tail_syls == 1 && byte_depth > 0 {
                    stack.push((child_idx, byte_depth + 1, 2));
                }
            }
        }
    }

    best.map(|(_, _, text, key)| (text, key))
}

