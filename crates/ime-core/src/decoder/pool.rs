//! 候选池构建、段级去垄断、前缀与单字组装及后置排序策略

use super::coherence::{effective_bigram_bonus, skip_adverbial_bigram_bonus};
use super::lex_classes::{
    is_non_copula_clause_final_modifier, is_prepredicate_modifier_adverb,
    reading_emission_penalty, separable_vo_bonus_from_code,
};
use super::span::{
    format_segments, split_edge_into_syllables, split_raw_pinyin_to_char_spans,
};
use super::syntax::{clause_end_support, word_pair_collocation_bonus};
use super::{BeamState, Candidate, DecodeContext, SegmentSpan};
use crate::lattice::{BilingualLattice, EdgeKind, LatticeEdge};
use ime_lexicon::CompiledLexicon;
use std::collections::HashSet;
use std::rc::Rc;

/// 收集到达句尾 N 的完整整句/整词候选路径并应用句尾支撑调整
pub(super) fn collect_full_candidates(
    ctx: &DecodeContext<'_>,
    full_states: Vec<BeamState>,
) -> (Vec<Candidate>, HashSet<String>) {
    let lattice = ctx.lattice;
    let lexicon = ctx.lexicon;
    let config = ctx.config;
    let pinned_segments = ctx.pinned_segments;
    let n = ctx.n;
    let is_t9 = ctx.is_t9;
    let has_common_exact_whole_word = ctx.has_common_exact_whole_word;
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut seen_surface: HashSet<String> = HashSet::new();

    // 收集到达句尾 N 的完整整句/整词候选路径
    // 性能关键：beams[n] 在 T9 下可能包含数千条低分多段路径，而后续 `candidates.retain` 至多保留代价差 <= 13.5 的少量整句
    // 以及全部单段整词；提前跳过绝不可能留存的高代价多段路径，避免对其做数千次 `align_t9_edge_syllables` 与堆分配。
    let mut full_states = full_states;
    full_states.sort_by(|a, b| {
        a.cost
            .partial_cmp(&b.cost)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let best_full_cost = full_states.first().map(|s| s.cost).unwrap_or(0.0);
    let max_multi_seg_built = if is_t9 { 112usize } else { 80usize };
    let cost_window = if is_t9 { 15.5f32 } else { 14.0f32 };
    // T9 模式下，句尾 `full_states` 在应用 `clause_end_support` 前可能被少数高频读音的变体填满前 96 席；
    // 按完整读音指纹每读音先限 6 席，确保多条不同读音的合理句式都能到达句尾支撑与候选池筛选。
    if is_t9 && full_states.len() > max_multi_seg_built {
        let mut reading_counts: std::collections::HashMap<u64, u8> =
            std::collections::HashMap::with_capacity(64);
        let mut primary: Vec<BeamState> = Vec::with_capacity(full_states.len());
        let mut overflow: Vec<BeamState> = Vec::new();
        for st in full_states {
            let is_single = st.edges.iter().filter(|e| !e.text.is_empty()).count() <= 1;
            if is_single {
                primary.push(st);
                continue;
            }
            if st.cost > best_full_cost + cost_window {
                continue;
            }
            let mut h = 0xcbf29ce484222325u64;
            for e in &st.edges {
                if !e.text.is_empty() {
                    h = super::fnv1a_pair("", &e.code_key) ^ h.rotate_left(7);
                }
            }
            let cnt = reading_counts.entry(h).or_insert(0);
            if *cnt < 6 {
                *cnt += 1;
                primary.push(st);
            } else if overflow.len() < max_multi_seg_built {
                overflow.push(st);
            }
        }
        primary.extend(overflow);
        full_states = primary;
    }
    let mut multi_seg_built = 0usize;
    let active_context = ctx.active_context;
    let mut end_adjusted = false;

    for st in full_states {
        let is_single_edge = st.edges.iter().filter(|e| !e.text.is_empty()).count() <= 1;
        if !is_single_edge
            && (st.cost > best_full_cost + cost_window || multi_seg_built >= max_multi_seg_built)
        {
            continue;
        }
        let formatted = format_segments(&st.edges, config.auto_space_cjk_ascii);
        if formatted.is_empty() || !seen_surface.insert(formatted.clone()) {
            continue;
        }
        if !is_single_edge {
            multi_seg_built += 1;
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
        let effective_edges: Vec<Rc<LatticeEdge>> = if let Some(lex_e) = whole_lex_edge {
            vec![Rc::new(lex_e.clone())]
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
            .map(Rc::as_ref)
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
            .flat_map(|e| split_edge_into_syllables(lattice.typed(), e))
            .collect();

        // 在整句去重后、候选池截断前校正，连打和上文接续共用同一判定。
        // 已有高频整词时，只允许上文直接补足短语（如先上屏名词，续打方位词和语气词）。
        let joins_context = !active_context.is_empty()
            && (non_empty_edges.len() == 1
                || (non_empty_edges.len() == 2 && non_empty_edges[0].text == "里"));
        let (relief, inferred) = if !has_fuzzy
            && !has_en
            && (!has_common_exact_whole_word || joins_context)
            && non_empty_edges.iter().all(|e| {
                e.kind != EdgeKind::AbbrevPinyin
                    && e.pronunciation_hint.is_none()
                    && e.code_key.bytes().filter(|&b| b != b'\'').count() == e.end - e.start
            })
        {
            clause_end_support(lexicon, lattice, &non_empty_edges, active_context)
        } else {
            (0.0, 0.0)
        };
        end_adjusted |= relief > 0.0;
        let reading_penalty: f32 = non_empty_edges
            .iter()
            .filter(|e| !e.is_fuzzy)
            .map(|e| reading_emission_penalty(lexicon, &e.text, &e.code_key))
            .sum();
        let cost = st.cost - relief;
        candidates.push(Candidate {
            text: formatted,
            preedit,
            consumed_len: n,
            l1_cost: cost,
            final_score: 100.0 - cost,
            ai_boosted: false,
            tag,
            pronunciation_hint,
            segments,
            segment_spans,
            syllable_spans,
            l1_colloc_bonus: st.colloc_bonus,
            l1_inferred_colloc_bonus: inferred,
            l1_grammar_evidence: st.grammar_evidence,
            l1_reading_penalty: reading_penalty,
            l1_change_cost: 0.0,
            trigram_score: None,
        });
    }

    if ctx.typed_english_word {
        end_adjusted |= put_typed_word_before_completions(ctx, &mut candidates);
    }
    if end_adjusted {
        candidates.sort_by(|a, b| a.l1_cost.total_cmp(&b.l1_cost));
    }

    (candidates, seen_surface)
}

/// 猜的长词至少比敲全的词贵多少
const COMPLETION_BEHIND_TYPED_WORD: f32 = 0.5;

/// 敲的已经是完整的英文词时，让它接替猜的长词（`apple` → AppleWatch）的位置，长词排到它后面。返回有没有改动。
///
/// 词库里两万个普通英文词没有词频，代价都是 15；品牌和技术词的代价是手工给的，只有 9 左右，补全只多罚 2 左右。
/// 光比代价，AppleWatch 会压过敲全的 apple（同样的还有 home → HomePod、what → WhatsApp，一共 61 个词）。
///
/// 敲全的词拿到长词的代价，而不是只把长词往后挪：长词便宜，说明这串字母多半是英文，这一点不该丢掉，
/// 否则 chat、link 会让位给「插图」「林肯」。这样英文和中文谁先谁后不变，变的只是英文里先出哪个。
/// 改的是代价，不只是位置：大模型裁决时会用到它。用户为这串字母选过的长词不受限制
fn put_typed_word_before_completions(ctx: &DecodeContext<'_>, candidates: &mut [Candidate]) -> bool {
    let is_guess = |c: &Candidate| {
        c.english_word_len().is_some_and(|len| len > ctx.n)
            && ctx.user_dict.explicit_choice_count(&ctx.lattice.input, &c.text) == 0
    };
    let Some(typed) = candidates.iter().position(|c| c.english_word_len() == Some(ctx.n)) else {
        return false;
    };
    let Some(best_guess) = candidates.iter().filter(|c| is_guess(c)).map(|c| c.l1_cost).reduce(f32::min) else {
        return false;
    };
    let word_cost = candidates[typed].l1_cost.min(best_guess);
    let floor = word_cost + COMPLETION_BEHIND_TYPED_WORD;
    let mut changed = false;
    for (i, c) in candidates.iter_mut().enumerate() {
        let cost = if i == typed {
            word_cost
        } else if is_guess(c) {
            c.l1_cost.max(floor)
        } else {
            continue;
        };
        if cost != c.l1_cost {
            c.l1_cost = cost;
            c.final_score = 100.0 - cost;
            changed = true;
        }
    }
    changed
}

/// 覆盖整串输入的单个英文候选。`code` 是它的完整拼写（小写），补全的长词比敲的长
fn whole_english_candidate(
    ctx: &DecodeContext<'_>,
    text: String,
    code: String,
    l1_cost: f32,
    final_score: f32,
) -> Candidate {
    let span = |text: String| SegmentSpan {
        start: 0,
        end: ctx.n,
        text,
        code_key: code.clone(),
    };
    Candidate {
        segments: vec![text.clone()],
        segment_spans: vec![span(text.clone())],
        syllable_spans: vec![span(ctx.lattice.input.clone())],
        text,
        preedit: code,
        consumed_len: ctx.n,
        l1_cost,
        final_score,
        ai_boosted: false,
        tag: "[英文]".to_string(),
        pronunciation_hint: None,
        l1_colloc_bonus: 0.0,
        l1_inferred_colloc_bonus: 0.0,
        l1_grammar_evidence: 0.0,
        l1_reading_penalty: 0.0,
        l1_change_cost: 0.0,
        trigram_score: None,
    }
}

/// 计算从句首 0 起连续已手动锁定前缀之后的第一个未锁定字节位置
pub(super) fn compute_unpinned_start(ctx: &DecodeContext<'_>) -> usize {
    let lattice = ctx.lattice;
    let pinned_segments = ctx.pinned_segments;
    let n = ctx.n;
    // 分步选词候选（主流输入法逻辑）：计算从句首 0 起连续已手动锁定前缀之后的第一个未锁定位置 `unpinned_start`。
    // 已手动锁定的前缀（`0..unpinned_start`）绝不再重复出现在分步候选中。
    // 锁定段和分词符可以交替出现（`xi'an` 两个字都锁定），要一直跳到真正没选的字母。
    let mut unpinned_start = 0usize;
    while unpinned_start < n {
        let pinned = pinned_segments
            .iter()
            .find(|(&s, &(e, _))| s <= unpinned_start && unpinned_start < e);
        unpinned_start = match pinned {
            Some((_, &(end, _))) => end.min(n),
            None if lattice.input.as_bytes()[unpinned_start] == b'\'' => unpinned_start + 1,
            None => break,
        };
    }

    unpinned_start
}

/// 整句候选过滤与段级去垄断（Rounds 1a / 1b / 1c / 2 / 3），返回待重排的备选整句集合
pub(super) fn filter_and_diversify_sentences(
    ctx: &DecodeContext<'_>,
    candidates: &mut Vec<Candidate>,
    seen_surface: &mut HashSet<String>,
) -> Vec<Candidate> {
    let lattice = ctx.lattice;
    let lexicon = ctx.lexicon;
    let pinned_segments = ctx.pinned_segments;
    let n = ctx.n;
    let is_t9 = ctx.is_t9;
    let has_exact_whole_word = ctx.has_exact_whole_word;
    let has_common_exact_whole_word = ctx.has_common_exact_whole_word;
    // 整句候选只保留少量「真正可能」的版本：
    // - 覆盖全部输入的单一词条（如 `xuanci` → 选词/选此，`zenmehuishi` → 怎么回事/怎么会是）都是合法同音词，全部保留在最前；
    // - 多段拼接的整句：除第 1 名首选整句外，保留最多 7 条段级多样化的备选整句暂存至 `alt_sentences`（对齐 `SCORING_POOL_MAX = 8`）：
    //   既防止某一段的多个近分同音词（如「笑个/校歌/小格」）垄断全部备选槽而挤掉另一段的同音替换及双段联合替换（如「顺丰+小哥」「顺丰+标快」），
    //   又供 L2 端侧 AI / 大模型做语境重排（未夺冠的 `[整句备选]` 在 AI 重排后会被剔除，不挤占候选栏前缀词位置）。
    let max_backup_sentences: usize = if is_t9 { 16 } else { 7 };
    let sentence_cost_margin: f32 = if is_t9 { 5.2 } else { 3.5 };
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
            .map(|c| {
                (
                    c.l1_cost,
                    c.segments.len(),
                    c.syllable_spans.len(),
                    c.segment_spans.clone(),
                )
            });
        let exact_is_competitive = best_exact
            .as_ref()
            .is_some_and(|(rc, _, _, _)| *rc <= best_cost + 3.0);
        let de_monop_spans: Vec<SegmentSpan> = if exact_is_competitive {
            best_exact
                .as_ref()
                .map(|(_, _, _, sps)| sps.clone())
                .unwrap_or_else(|| best_seg_spans.clone())
        } else {
            best_seg_spans.clone()
        };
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
                let top_first_text = de_monop_spans
                    .first()
                    .map(|s| s.text.as_str())
                    .unwrap_or("");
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
        let mut t9_visible_readings: HashSet<String> = HashSet::new();
        if is_t9 {
            if let Some(first_c) = candidates.first() {
                t9_visible_readings.insert(first_c.preedit.clone());
            }
        }
        let mut idx = 0usize;
        candidates.retain(|c| {
            let cur_idx = idx;
            let is_first = cur_idx == 0;
            idx += 1;
            if is_first
                || Some(cur_idx) == first_exact_pos
                || (c.segments.len() <= 1
                    && (!has_exact_whole_word || !c.tag.starts_with("[纠错")))
            {
                return true;
            }
            if c.tag.starts_with("[纠错") {
                return false;
            }
            let (ref_cost, ref_seg_cnt, ref_syl_cnt) = best_exact
                .as_ref()
                .map(|&(rc, rsc, rsy, _)| (rc, rsc, rsy))
                .unwrap_or((best_cost, best_seg_cnt, best_syl_cnt));
            let exact_base_cost = ref_cost.min(best_cost + 3.0);
            let exact_base_segs = if exact_is_competitive {
                ref_seg_cnt
            } else {
                best_seg_cnt
            };
            let is_pure_full_pinyin_cn = !best_is_ascii
                && c.tag == "[整句]"
                && c.segment_spans.iter().all(|sp| {
                    sp.code_key.bytes().filter(|&b| b != b'\'').count()
                        == sp.end.saturating_sub(sp.start)
                })
                && c.syllable_spans
                    .iter()
                    .all(|sy| crate::pinyin::is_valid_or_alias_syllable(&sy.code_key));
            // T9 2–3 音节短语存在多个不同拼音读音（如 `62226` 的 `na'ban[那般]` 与 `na'bao[拿包]`、`627426` 的 `na'pian[那片]` 与 `na'piao[拿票]`）：
            // 为不同读音各保留一条高置信 2 段精确组合在可见候选栏，避免被另一读音的整词挤出候选列表
            if is_t9
                && pinned_segments.is_empty()
                && n <= 9
                && best_syl_cnt <= 3
                && is_pure_full_pinyin_cn
                && c.segments.len() == 2
                && c.l1_cost <= best_cost + 6.8
                && kept_two_syl_visible < 8
                && t9_visible_readings.insert(c.preedit.clone())
            {
                kept_two_syl_visible += 1;
                return true;
            }
            // 双音节且无中高频精确整词时（如 `wowa`/`niwa`/`tawa`/`tache`/`wogou`/`womao`），
            // 在候选栏直接保留前 2 条高置信精确 2 字组合，避免被降为 `[整句备选]` 后在 UI 中彻底消失。
            if !has_common_exact_whole_word
                && pinned_segments.is_empty()
                && best_syl_cnt == 2
                && is_pure_full_pinyin_cn
                && c.segments.len() == 2
                && c.l1_cost <= exact_base_cost + 4.5
                && kept_two_syl_visible < 2
            {
                kept_two_syl_visible += 1;
                return true;
            }
            // 检查该精确整句是否命中某个次优高频首词的保底锚点
            if is_pure_full_pinyin_cn
                && c.segments.len() <= exact_base_segs + 1
                && c.l1_cost <= exact_base_cost + 4.5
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
            let pool_base_cost = if is_pure_full_pinyin_cn {
                exact_base_cost
            } else {
                best_cost
            };
            let pool_base_segs = if is_pure_full_pinyin_cn {
                exact_base_segs
            } else {
                best_seg_cnt
            };
            let effective_margin = if is_t9 && is_pure_full_pinyin_cn {
                5.8
            } else if is_pure_full_pinyin_cn
                && c.segments.len() <= pool_base_segs
                && c.segments.len() >= 3
                && c.segments.iter().all(|s| s.chars().count() >= 2)
            {
                5.0
            } else if is_pure_full_pinyin_cn && c.segments.len() <= pool_base_segs {
                4.5
            } else {
                sentence_cost_margin
            };
            let standard_ok = c.segments.len() <= pool_base_segs + if is_t9 { 2 } else { 1 }
                && c.l1_cost <= pool_base_cost + effective_margin;
            // 跨音节元音拆分短语召回（如 `sijie -> 司机饿`、`sijiele -> 司机饿了`、`laosijie -> 老司机饿`）：
            // 1) 若同段数非纠错路径因首选是纠错词而被拉大差距（如 `sijiele` 首选纠错「世界了」，
            //    精确路径「司机饿了」与「四届了」代价接近），按非纠错基准 `ref_cost` 放行；
            // 2) 若高频多字词跨元音切分比单段整词多出 1 段（如 `sijie` 中「司机+饿」对比单段「四届」），
            //    多 1 段天然多计一次字频与步长惩罚；当其包含真实多字词、末段非语气叹词且单段均价足够低时，保留 1 个 `[分词备选]`。
            let split_phrase_ok = is_diff_syl_split
                && !has_diff_syl_backup
                && c.l1_cost <= best_cost + 13.5
                && if c.segments.len() <= ref_seg_cnt {
                    c.l1_cost <= ref_cost + sentence_cost_margin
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
            } else if standard_ok && standard_pool.len() < if is_t9 { 48 } else { 32 } {
                let mut backup = c.clone();
                backup.tag = "[整句备选]".to_string();
                standard_pool.push(backup);
            }
            false
        });
        let compute_diff_mask = |cand: &Candidate| -> Option<(u16, usize, Option<usize>)> {
            if cand.segment_spans.len() == de_monop_spans.len()
                && cand.segment_spans.len() <= 16
                && cand
                    .segment_spans
                    .iter()
                    .zip(de_monop_spans.iter())
                    .all(|(a, b)| a.start == b.start && a.end == b.end)
            {
                let mut mask = 0u16;
                let mut diff_i = None;
                let mut diff_cnt = 0usize;
                for (si, (a, b)) in cand
                    .segment_spans
                    .iter()
                    .zip(de_monop_spans.iter())
                    .enumerate()
                {
                    if a.text != b.text {
                        mask |= 1u16 << si;
                        diff_cnt += 1;
                        diff_i = Some(si);
                    }
                }
                Some((mask, diff_cnt, (diff_cnt == 1).then_some(diff_i).flatten()))
            } else {
                None
            }
        };
        // 三轮段级去垄断挑选（优先确保长句的每一段都至少有 1 条单段同音替换进 8 句打分池）：
        // - 第 1a 轮：优先为每个尚未获得单段替换的分词块各挑 1 条最优单段替换（如 4 段句 `我是/不想/让他/注销` 中，`住校` 必获 1 席）；
        // - 第 1b 轮：放行其余单段同音替换（单字词段最多 3 席，多字词段最多 2 席）；
        // - 第 2 轮：放行多段联合替换（同一组多段下标 mask 限流 1 席，防笛卡尔积占满池）与跨边界切分候选；
        // - 第 3 轮：未满时按 L1 代价补满。
        let mut single_seg_counts = [0u8; 16];
        let mut multi_mask_counts: std::collections::HashMap<u16, u8> =
            std::collections::HashMap::new();
        // 先落位领头词保底备选（至多 2 条）
        for anchor in anchor_backups.into_iter().flatten() {
            if alt_sentences.iter().filter(|c| c.tag == "[整句备选]").count() >= max_backup_sentences {
                break;
            }
            if !alt_sentences.iter().any(|c| c.text == anchor.text) {
                if let Some((mask, diff_cnt, single_si)) = compute_diff_mask(&anchor) {
                    if let Some(si) = single_si {
                        single_seg_counts[si] = single_seg_counts[si].saturating_add(1);
                    } else if diff_cnt >= 2 {
                        *multi_mask_counts.entry(mask).or_insert(0) += 1;
                    }
                }
                alt_sentences.push(anchor);
            }
        }
        let mut single_seg_rest: Vec<(usize, Candidate)> = Vec::new();
        let mut multi_same_seg: Vec<((u16, usize), Candidate)> = Vec::new();
        let mut diff_seg_other: Vec<Candidate> = Vec::new();
        let mut deferred_pool: Vec<Candidate> = Vec::new();
        let mut round1a_pending: Vec<(usize, Candidate)> = Vec::new();
        let best_preedit = candidates.first().map(|c| c.preedit.as_str()).unwrap_or("");
        for cand in standard_pool {
            if alt_sentences.iter().any(|c| c.text == cand.text) {
                continue;
            }
            match compute_diff_mask(&cand) {
                Some((_, _, Some(si))) => {
                    if single_seg_counts[si] == 0 {
                        single_seg_counts[si] = 1;
                        round1a_pending.push((si, cand));
                    } else {
                        single_seg_rest.push((si, cand));
                    }
                }
                Some((mask, diff_cnt, None)) => {
                    // T9 下同切分但 2 段以上读音不同且带显式语法/语境间接证据的候选（如 `还+下雨+了` vs `改+下午+了`），
                    // 归入异构保底池参与前 7 席竞争；无语法证据的同切分多段笛卡尔积（如 `外卖+该种+许可`）留在 `multi_same_seg`，
                    // 避免挤占真正跨切分改期/口语句（如 `外卖+改+中午+了`）的保底席位。
                    if is_t9 && cand.preedit.as_str() != best_preedit && cand.l1_inferred_colloc_bonus > 0.0 {
                        diff_seg_other.push(cand);
                    } else {
                        multi_same_seg.push(((mask, diff_cnt), cand));
                    }
                }
                None => {
                    diff_seg_other.push(cand);
                }
            }
        }
        // 在大模型前 7 席备选预算（对应 `SCORING_POOL_MAX = 8`，并扣除已在 `candidates` 或 `[分词备选]` 中占用的席位）内，
        // 为异构切分/跨边界候选（`diff_seg_other`，如 T9 的 `外卖+改+中午+了`、`航班+改+周六+了`、`快递+咋+寄件`，
        // 以及全拼的 `面试+改+下周+了`、`快递+咋+寄件`）保底预留席位，彻底杜绝同切分同音变体占满前 8 评分池。
        let already_full_in_pool = candidates.len().saturating_sub(1)
            + alt_sentences.iter().filter(|c| c.tag != "[整句备选]").count();
        let front_budget: usize = 7usize
            .saturating_sub(already_full_in_pool)
            .min(max_backup_sentences);
        let seg_shape_key = |cand: &Candidate| -> String {
            cand.segment_spans
                .iter()
                .map(|s| s.end.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        let best_last_multi_span: Option<(usize, usize, &str)> = candidates
            .first()
            .and_then(|c| c.segment_spans.last())
            .filter(|s| s.text.chars().count() >= 2)
            .map(|s| (s.start, s.end, s.text.as_str()));
        let same_multi_tail_as_best = |cand: &Candidate| -> bool {
            let Some((bs, be, bt)) = best_last_multi_span else {
                return false;
            };
            cand.segment_spans
                .last()
                .is_some_and(|s| s.start == bs && s.end == be && s.text == bt)
        };
        let has_single_letter_abbrev = |cand: &Candidate| -> bool {
            cand.preedit
                .split(|ch: char| ch == ' ' || ch == '\'')
                .any(|tok| tok.len() == 1 && !matches!(tok, "a" | "e" | "o"))
        };
        let ends_with_multi_char_word = |cand: &Candidate| -> bool {
            cand.segment_spans
                .last()
                .is_some_and(|s| s.text.chars().count() >= 2)
        };
        let reserve_key = |cand: &Candidate| -> String {
            if is_t9 && cand.l1_inferred_colloc_bonus > 0.0 {
                format!("p:{}", cand.preedit)
            } else if is_t9
                && ends_with_multi_char_word(cand)
                && !same_multi_tail_as_best(cand)
                && !has_single_letter_abbrev(cand)
            {
                // T9 异构切分若打破了首选的末词边界且末词本身是完整多字词（如 `下班+顺路+买菜` 相对 `下班+说+苣荬菜`、
                // `买了+点+猫粮` 相对 `买了+电脑+加密`），按读音 `preedit` 分配保底席位，防止同一形状的其他读音
                //（如 `说句买菜`、`买了点难讲`）垄断整个切分形状；而碎单字拆分（如 `去+敲/去+骗/去+嫖`）或仅改前缀、
                // 仍保留首选同一长尾词的变体（如 `下报说+苣荬菜`）仍按形状折合并限流，避免挤占同形单段席位（如 `没带卡怎么取钱`）。
                format!("p:{}", cand.preedit)
            } else if is_t9 && same_multi_tail_as_best(cand) {
                format!("t:{}", seg_shape_key(cand))
            } else if is_t9 {
                format!("s:{}", seg_shape_key(cand))
            } else {
                seg_shape_key(cand)
            }
        };
        let diff_seg_reserve: usize = if diff_seg_other.is_empty() {
            0
        } else if is_t9 {
            let distinct_keys: HashSet<String> = diff_seg_other.iter().map(reserve_key).collect();
            distinct_keys.len().min(3)
        } else {
            diff_seg_other.len().min(1)
        };
        let exact_ref_cost = best_exact
            .as_ref()
            .map(|&(rc, _, _, _)| rc.min(best_cost + 3.0))
            .unwrap_or(best_cost);
        // 1a. 每段最优单段同音替换（全拼保留全部段；T9 若存在异构切分则把前 7 席内的单段配额压至 `front_budget - diff_seg_reserve`）
        let round1a_front_cap = if is_t9 && diff_seg_reserve > 0 {
            front_budget.saturating_sub(diff_seg_reserve)
        } else {
            max_backup_sentences
        };
        let mut round1a_overflow: Vec<Candidate> = Vec::new();
        for (_, cand) in round1a_pending {
            if alt_sentences.iter().filter(|c| c.tag == "[整句备选]").count() < round1a_front_cap {
                alt_sentences.push(cand);
            } else {
                round1a_overflow.push(cand);
            }
        }
        // 1b. 同切分其余单段同音替换（受前 7 席内为异构切分与多段联合替换预留的额度约束）
        let single_seg_ceiling = if is_t9 {
            front_budget.saturating_sub(diff_seg_reserve)
        } else {
            max_backup_sentences.saturating_sub(2.max(diff_seg_reserve))
        };
        let mut single_seg_deferred: Vec<Candidate> = Vec::new();
        for (si, cand) in single_seg_rest {
            if alt_sentences.iter().filter(|c| c.tag == "[整句备选]").count() >= single_seg_ceiling {
                single_seg_deferred.push(cand);
                continue;
            }
            if alt_sentences.iter().any(|c| c.text == cand.text) {
                continue;
            }
            let seg_cap = if de_monop_spans[si].text.chars().count() == 1 {
                3
            } else {
                2
            };
            if single_seg_counts[si] >= seg_cap {
                single_seg_deferred.push(cand);
                continue;
            }
            single_seg_counts[si] += 1;
            alt_sentences.push(cand);
        }
        // 1c. 高置信单段同音替补（距首选 <= 1.0 分，如 `形式/形势/行使/行驶`）在 `single_seg_ceiling` 内优先
        for cand in single_seg_deferred {
            if cand.l1_cost <= exact_ref_cost + 1.0
                && alt_sentences.iter().filter(|c| c.tag == "[整句备选]").count() < single_seg_ceiling
            {
                if !alt_sentences.iter().any(|c| c.text == cand.text) {
                    alt_sentences.push(cand);
                }
            } else {
                deferred_pool.push(cand);
            }
        }
        // 2a. 异构切分/跨边界候选优先落位前 7 席保底配额（优先具备句尾/语境间接证据的合理句式，并按读音去垄断防止单一异构读音包揽）
        let mut diff_seg_overflow: Vec<Candidate> = Vec::new();
        if diff_seg_reserve > 0 {
            // 将带显式间接证据（如改期 `改+时间+了`、`咋+寄件`、`名词+里+吧`）且代价在容差内的异构候选排到前面，
            // 避免被 `孩子女租客` / `还扎皱了` 这类无语义异构词抢光前 3 席
            diff_seg_other.sort_by(|a, b| {
                // 按证据强度连续排序（强语境/改期/口语动宾间接证据 > 偶发单边低分搭配 > 无证据异构词），
                // 避免 `还扎许可` (colloc=1.6) 与 `改下午了` (inf=4.3) 拿同一档固定偏移；
                // T9 下对无间接证据却仍复用首选同一长尾多字词（如 `下报说+苣荬菜`、`提交还构+跳了`）或含单字母简拼碎片
                //（如 `买了电脑见+公`）的异构候选施加轻量退让，让真正重切句尾的完整动宾搭配优先进入前 8 评分池。
                let t9_bias = |c: &Candidate| -> f32 {
                    if !is_t9 || c.l1_inferred_colloc_bonus > 0.0 {
                        return 0.0;
                    }
                    let mut pen = 0.0f32;
                    if same_multi_tail_as_best(c) {
                        pen += 1.5;
                    }
                    if has_single_letter_abbrev(c) {
                        pen += 2.0;
                    }
                    pen
                };
                let a_eff = a.l1_cost
                    - (a.l1_inferred_colloc_bonus * 1.15 + a.l1_colloc_bonus.min(2.0))
                    + t9_bias(a);
                let b_eff = b.l1_cost
                    - (b.l1_inferred_colloc_bonus * 1.15 + b.l1_colloc_bonus.min(2.0))
                    + t9_bias(b);
                a_eff.total_cmp(&b_eff)
            });
            let mut diff_reading_seen: HashSet<String> = HashSet::new();
            let mut diff_picked = 0usize;
            for cand in diff_seg_other {
                if alt_sentences.iter().any(|c| c.text == cand.text) {
                    continue;
                }
                let rkey = reserve_key(&cand);
                if diff_picked < diff_seg_reserve
                    && alt_sentences.iter().filter(|c| c.tag == "[整句备选]").count()
                        < max_backup_sentences
                    && diff_reading_seen.insert(rkey)
                {
                    alt_sentences.push(cand);
                    diff_picked += 1;
                } else {
                    diff_seg_overflow.push(cand);
                }
            }
        }
        // 2b. 同切分多段联合替换（同一组多段下标 mask 限流 1 席，防笛卡尔积占满池）
        for ((mask, diff_cnt), cand) in multi_same_seg {
            if alt_sentences.iter().filter(|c| c.tag == "[整句备选]").count() >= max_backup_sentences {
                break;
            }
            if alt_sentences.iter().any(|c| c.text == cand.text) {
                continue;
            }
            if diff_cnt >= 2 {
                let m_cnt = multi_mask_counts.entry(mask).or_insert(0);
                if *m_cnt >= 1 {
                    deferred_pool.push(cand);
                    continue;
                }
                *m_cnt += 1;
            }
            alt_sentences.push(cand);
        }
        // 3. 未满 `max_backup_sentences` 时依次补回溢出项（T9 前 7 之后仍保留完整备选）
        for cand in round1a_overflow
            .into_iter()
            .chain(diff_seg_overflow)
            .chain(deferred_pool)
        {
            if alt_sentences.iter().filter(|c| c.tag == "[整句备选]").count() >= max_backup_sentences {
                break;
            }
            if !alt_sentences.iter().any(|c| c.text == cand.text) {
                alt_sentences.push(cand);
            }
        }
        if is_t9 {
            // 九宫格下，在保留原有领头词锚点 + 段级去垄断备选顺位（确保大模型前 8 打分池零退化）的前提下，
            // 将前 6 条高置信备选整句标为 `[重码整句]` 放于前 6 个常用字之后可见，消除「规则路径下翻到底也找不到」的可见性盲区
            let mut visible_t9_alts = 0usize;
            for alt in &mut alt_sentences {
                if alt.tag == "[整句备选]" && visible_t9_alts < 6 && alt.l1_cost <= best_cost + 5.8 {
                    alt.tag = "[重码整句]".to_string();
                    visible_t9_alts += 1;
                }
            }
        }
        // 同步清理 `seen_surface`：被 `candidates.retain` 剔除的多段整句不能继续占用 `seen_surface`，
        // 否则会阻塞后续 `word_edges` 推入同名词库词条。
        seen_surface.retain(|txt| candidates.iter().any(|c| &c.text == txt));

        promote_exact_over_fuzzy(candidates, lattice, lexicon, n);
    }

    alt_sentences
}

/// 追加递进短语、多字前缀词、首音节单字、分词备选与模糊音兜底候选
pub(super) fn append_prefix_and_fallback_candidates(
    ctx: &DecodeContext<'_>,
    candidates: &mut Vec<Candidate>,
    seen_surface: &mut HashSet<String>,
    unpinned_start: usize,
    alt_sentences: Vec<Candidate>,
) -> (f32, f32) {
    let lattice = ctx.lattice;
    let typed = lattice.typed();
    let lexicon = ctx.lexicon;
    let user_dict = ctx.user_dict;
    let pinned_segments = ctx.pinned_segments;
    let n = ctx.n;
    let is_t9 = ctx.is_t9;
    let context_tail = &ctx.context_tail;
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
        let is_whole_seg = e.start == 0 && e.end == n;
        let (raw_u_boost, lookup_edge_code) = super::edge_user_boost(user_dict, e, raw, is_whole_seg, is_t9);
        let u_boost = if is_whole_seg {
            raw_u_boost.min(super::WHOLE_WORD_MEMORY_MAX)
        } else {
            super::in_sentence_user_boost(
                user_dict,
                raw,
                &e.code_key,
                &e.text,
                lookup_edge_code,
                raw_u_boost,
            )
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
    let has_full_pinyin_at_start = match typed.unit_at(unpinned_start) {
        Some(unit) => !unit.is_open(),
        None => prefix_edges.iter().any(|e| {
            !e.is_fuzzy
                && (e.kind == EdgeKind::ChineseWord
                    || (e.kind == EdgeKind::ChineseChar && e.end > unpinned_start + 1))
        }),
    };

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
            let (lookup_ids, is_abbrev_initial) = typed.char_ids(unpinned_start, syl_end, lexicon);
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
                && typed.is_single_syllable(unpinned_start, syl_end)
            {
                for short_end in ((unpinned_start + 1)..syl_end).rev() {
                    let short_raw = &lattice.input[unpinned_start..short_end];
                    if !typed.is_single_syllable(unpinned_start, short_end)
                        || !typed.is_single_syllable(short_end, syl_end)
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
            && typed.is_single_syllable(edge.start, edge.end);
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
                        l1_colloc_bonus: 0.0,
                        l1_inferred_colloc_bonus: 0.0,
                        l1_grammar_evidence: 0.0,
                        l1_reading_penalty: 0.0,
                        l1_change_cost: 0.0,
                        trigram_score: None,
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
                                        l1_colloc_bonus: 0.0,
                                        l1_inferred_colloc_bonus: 0.0,
                                        l1_grammar_evidence: 0.0,
                                        l1_reading_penalty: 0.0,
                                        l1_change_cost: 0.0,
                                        trigram_score: None,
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
                                        l1_colloc_bonus: 0.0,
                                        l1_inferred_colloc_bonus: 0.0,
                                        l1_grammar_evidence: 0.0,
                                        l1_reading_penalty: 0.0,
                                        l1_change_cost: 0.0,
                                        trigram_score: None,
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
        let syl_spans = split_edge_into_syllables(typed, edge);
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
            l1_colloc_bonus: 0.0,
            l1_inferred_colloc_bonus: 0.0,
            l1_grammar_evidence: 0.0,
            l1_reading_penalty: if is_full_input && !edge.is_fuzzy {
                reading_emission_penalty(lexicon, &edge.text, &edge.code_key)
            } else {
                0.0
            },
            l1_change_cost: 0.0,
            trigram_score: None,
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
        if push_prefix(edge, rank, candidates) {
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
        .partition(|c| c.tag == "[分词备选]" || c.tag == "[重码整句]");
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
                if push_prefix(w_edge, rank, candidates) {
                    rank += 1;
                    added_words += 1;
                }
            }
        }
        if !split_backups_flushed && added_chars >= SPLIT_BACKUP_AFTER_CHARS {
            split_backups_flushed = true;
            flush_split(&mut rank, candidates, &mut push_prefix, &mut split_backups_iter);
        }
        if added_chars >= MAX_PREFIX_CHARS {
            break;
        }
        if push_prefix(edge, rank, candidates) {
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
            if push_prefix(w_edge, rank, candidates) {
                rank += 1;
                added_words += 1;
            }
        }
    }
    if !split_backups_flushed {
        flush_split(&mut rank, candidates, &mut push_prefix, &mut split_backups_iter);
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
        if push_prefix(edge, rank, candidates) {
            rank += 1;
        }
    }
    // 4) 单音节可合法拆短的前缀单字（如 `jie -> ji`、`yue -> yu`、`xian -> xi` 的全部单字）放在最末，
    //    不挤占原样音节单字与模糊音纠错（如 `xian` 的纠错「想/向」）的位置
    for edge in split_char_edges.iter().take(MAX_SPLIT_PREFIX_CHARS) {
        if push_prefix(edge, rank, candidates) {
            rank += 1;
        }
    }

    (min_beam_score, max_beam_cost)
}

/// 应用后置排序策略：正确输入优先保护、纠错首屏位、黄金英文次位、原样英文兜底、个人记忆晋升与限定词搭配补全
pub(super) fn apply_post_ranking_policies(
    ctx: &DecodeContext<'_>,
    candidates: &mut Vec<Candidate>,
    min_beam_score: f32,
    max_beam_cost: f32,
) {
    let lattice = ctx.lattice;
    let typed = lattice.typed();
    let lexicon = ctx.lexicon;
    let user_dict = ctx.user_dict;
    let config = ctx.config;
    let pinned_segments = ctx.pinned_segments;
    let n = ctx.n;
    let is_t9 = ctx.is_t9;
    let context_tail = &ctx.context_tail;
    let is_fuzzy_cand = |c: &Candidate| c.tag.starts_with("[纠错");
    promote_exact_over_fuzzy(candidates, lattice, lexicon, n);
    // 拼音纠错备选位（Fuzzy Error-Correction Slot）：
    // 只为「整串对应一个完整词语（≥2 字）」的纠错项保留 1 个第一页位置（第 3 位），
    // 不为长句或单字（含单个合法完整音节）纠错占位，避免把正确输入的同音字词挤出第一页。
    let whole_input_is_single_syl = typed.is_single_syllable(0, n);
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
    // 且第一候选为中文，则强制将该英文词提升至至多第 2 候选位（下标 1）。本来就在第 2 位的也打上标签：
    // 后面大模型换首选、移动其他整句时，凭标签让它留在第 2 位
    let may_be_english = typed.may_be_english(0, n);
    if config.golden_second_slot_english && may_be_english && (3..=12).contains(&n) && candidates.len() >= 2 {
        let lower_key = lattice.input.to_ascii_lowercase();
        if let Some(eng_word) = crate::supplement::best_english_exact_text(lexicon, &lower_key) {
            if candidates[0].text != eng_word {
                if let Some(pos) = candidates.iter().position(|c| c.text == eng_word) {
                    let mut item = candidates.remove(pos);
                    item.tag = "[黄金英文位]".to_string();
                    if pos > 1 {
                        item.final_score = candidates[0].final_score - 0.08;
                    }
                    candidates.insert(1, item);
                }
            }
        }
    }

    // 原样英文候选兜底与大小写备选：
    // 1) 当首选是规范大小写英文专名（如 `iPhone`、`GitHub`、`ChatGPT`、`CPU`）而输入是小写 `iphone` 时，
    //    在全长候选之后附带原样 `iphone` 备选（对齐主流输入法 `1. iPhone  2. iphone` 体验，且 `final_score < 89.5` 不干扰大模型池）；
    // 2) 当整串输入具备显著非拼音英文特征（以 `i/u/v` 开头或含强英文辅音簇）且列表中尚无原样英文串时，确保提供原样英文候选兜底。
    if pinned_segments.is_empty()
        && may_be_english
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
            let raw = whole_english_candidate(ctx, raw_text, lower_key, max_beam_cost + 0.4, raw_score);
            candidates.insert(insert_pos, raw);
        }
    }
    // 3) 照敲的小写英文词（`apple`）排在中文前面时，再给一个首字母大写的：词表里的普通词都是小写，看不出哪些也是专名
    //    （Apple、Java），句首也要大写。已经有别的大小写写法的（iPhone）不用。
    //    排在完整匹配的中文候选后面、猜的长词前面。
    let typed_word = candidates
        .iter()
        .position(|c| !c.text.is_ascii() || c.text == lattice.input)
        .filter(|&i| ctx.typed_english_word && n >= 3 && candidates[i].text == lattice.input);
    if let Some(typed) = typed_word {
        let has_other_case =
            candidates.iter().any(|c| c.text != lattice.input && c.text.eq_ignore_ascii_case(&lattice.input));
        if !has_other_case {
            let mut capitalized = lattice.input.clone();
            capitalized[..1].make_ascii_uppercase();
            let before = typed
                + candidates[typed + 1..]
                    .iter()
                    .take_while(|c| c.consumed_len == n && !c.text.is_ascii() && !is_fuzzy_cand(c))
                    .count();
            let cost = candidates[typed].l1_cost + COMPLETION_BEHIND_TYPED_WORD / 2.0;
            let score = candidates[before].final_score - 0.01;
            let item = whole_english_candidate(ctx, capitalized, lattice.input.clone(), cost, score);
            candidates.insert(before + 1, item);
        }
    }

    // 个人输入记忆首选晋升（User Memory Top Promotion）：
    // 1) 同编码高频记忆、等长简拼召回（如 `wzj -> 文摘集`）及末音节未完前缀召回（如 `xiongh -> 凶悍`、`wuzengj -> 武增吉`）晋升首位；
    // 2) 字数长于当前简拼输入的前缀联想词（如 `ssm -> 是什么印章`、`wzj -> 文摘集合`）绝不抢占等长首选、也不破坏预编辑音节切分，
    //    仅以 `[记忆联想]` 紧随首选之后提供点选，点选后按其真实完整编码记回词库。
    if pinned_segments.is_empty() && is_t9 && !user_dict.records.is_empty() {
        // 九宫格全局个人记忆晋升：仅从已通过当前分词/音节锁定校验的合法全长候选中按各自真实读音 `preedit` 匹配；
        // 为避免在某段上文下改选一次就强行压垮其他不相关语境（同一上文改选已由 `[记忆·上文]` 立即生效），
        // 仅在多次主动改选（无上文 >= 2 次、有其他上文 >= 3 次）时执行跨读音全局置顶，且绝不越过已锁定音节。
        let min_explicit = if context_tail.is_empty() { 2u32 } else { 3u32 };
        let mut best_mem: Option<(usize, u32, f32, u64)> = None;
        for (idx, c) in candidates.iter().enumerate() {
            if c.consumed_len != n || is_fuzzy_cand(c) || c.preedit.is_empty() {
                continue;
            }
            let norm_code = crate::user_dict::UserDict::normalize_key(&c.preedit);
            if norm_code.is_empty() {
                continue;
            }
            let map_key = format!("{norm_code}\t{}", c.text);
            if let Some(rec) = user_dict.records.get(&map_key) {
                if rec.explicit_count >= min_explicit && rec.dynamic_score >= 7.5 {
                    let better = best_mem.is_none_or(|(_, _, bs, bseq)| {
                        rec.dynamic_score > bs + 0.5
                            || ((rec.dynamic_score - bs).abs() <= 0.5 && rec.last_seq > bseq)
                    });
                    if better {
                        best_mem = Some((idx, rec.commit_count, rec.dynamic_score, rec.last_seq));
                    }
                }
            }
        }
        if let Some((pos, commits, dscore, _)) = best_mem {
            let mut item = candidates.remove(pos);
            item.tag = format!("[记忆·{}次]", commits);
            item.final_score = 135.0 + dscore;
            // 保留原始真实 `l1_cost`（不再伪造为 `0.05`），避免九宫格有上文裁决时给跨读音挑战者叠加额外 ~5.5 nat 虚假惩罚。
            candidates.insert(0, item);
        }
    } else if pinned_segments.is_empty() {
        let initial_count = typed.initial_count();
        let mut user_recs = typed.user_records(user_dict, lexicon);
        let mut jianpin_set = HashSet::new();
        let mut assoc_jp_recs = Vec::new();
        for jrec in typed.user_records_by_initials(user_dict) {
            let is_longer_jp_prefix =
                !jrec.text.is_ascii() && jrec.text.chars().count() > initial_count;
            if is_longer_jp_prefix {
                if !assoc_jp_recs.iter().any(|r: &crate::user_dict::UserWordRecord| r.text == jrec.text) {
                    assoc_jp_recs.push(jrec);
                }
            } else {
                jianpin_set.insert(jrec.text.clone());
                if !user_recs.iter().any(|r| r.text == jrec.text) {
                    user_recs.push(jrec);
                }
            }
        }
        // 敲的已经是完整的英文词：以前用过的更长的词（敲 `git`，用过 GitHub）不晋升
        let mut longer_words = Vec::new();
        for prec in typed.user_records_by_beginning(user_dict, lexicon) {
            if ctx.typed_english_word && prec.text.is_ascii() {
                longer_words.push(prec);
                continue;
            }
            jianpin_set.insert(prec.text.clone());
            if !user_recs.iter().any(|r| r.text == prec.text) {
                user_recs.push(prec);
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
                    candidates.insert(0, item);
                } else {
                    let split_syls =
                        split_raw_pinyin_to_char_spans(typed, 0, n, &urec.text);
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
                            l1_colloc_bonus: 0.0,
                            l1_inferred_colloc_bonus: 0.0,
                            l1_grammar_evidence: 0.0,
                            l1_reading_penalty: 0.0,
                            l1_change_cost: 0.0,
                            trigram_score: None,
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
        // 用过的更长的词跟在敲全的词后面；本来就在候选里的不动
        if let (Some(typed), Some(longer)) = (
            candidates.iter().position(|c| c.consumed_len == n && c.english_word_len() == Some(n)),
            longer_words.into_iter().find(|r| !candidates.iter().any(|c| c.text == r.text)),
        ) {
            let cost = candidates[typed].l1_cost + COMPLETION_BEHIND_TYPED_WORD;
            let score = candidates[typed].final_score - 0.01;
            let item = whole_english_candidate(ctx, longer.text, longer.code_key, cost, score);
            candidates.insert(typed + 1, item);
        }
        if let Some(assoc) = assoc_jp_recs
            .into_iter()
            .find(|r| r.commit_count >= 1 && !candidates.iter().any(|c| c.text == r.text))
        {
            let has_full_top = candidates.first().is_some_and(|c| c.consumed_len == n);
            let insert_pos = if has_full_top { 1 } else { 0 };
            let base_syls = candidates
                .first()
                .map(|c| c.syllable_spans.clone())
                .unwrap_or_else(|| {
                    vec![SegmentSpan {
                        start: 0,
                        end: n,
                        text: assoc.text.clone(),
                        code_key: lattice.input.clone(),
                    }]
                });
            let assoc_score = candidates
                .first()
                .map(|c| (c.final_score - 0.5).max(1.0))
                .unwrap_or(100.0);
            let assoc_cost = candidates
                .first()
                .map(|c| c.l1_cost + 0.5)
                .unwrap_or(5.0);
            candidates.insert(
                insert_pos,
                Candidate {
                    text: assoc.text.clone(),
                    preedit: assoc.code_key.clone(),
                    consumed_len: n,
                    l1_cost: assoc_cost,
                    final_score: assoc_score,
                    ai_boosted: false,
                    tag: "[记忆联想]".to_string(),
                    pronunciation_hint: None,
                    segments: vec![assoc.text.clone()],
                    segment_spans: vec![SegmentSpan {
                        start: 0,
                        end: n,
                        text: assoc.text,
                        code_key: lattice.input.clone(),
                    }],
                    syllable_spans: base_syls,
                    l1_colloc_bonus: 0.0,
                    l1_inferred_colloc_bonus: 0.0,
                    l1_grammar_evidence: 0.0,
                    l1_reading_penalty: 0.0,
                    l1_change_cost: 0.0,
                    trigram_score: None,
                },
            );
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
                        l1_colloc_bonus: 0.0,
                        l1_inferred_colloc_bonus: 0.0,
                        l1_grammar_evidence: 0.0,
                        l1_reading_penalty: 0.0,
                        l1_change_cost: 0.0,
                        trigram_score: None,
                    },
                );
            }
        }
    }

}

/// 正确输入优先保护（Exact-Input Protection）：
/// 若首选是纠错项，但存在用户原样拼音对应的整词、由真实活跃词构成的精确整句或有语料搭配支撑的近分精确整句，则把原样精确结果放回首位。
fn promote_exact_over_fuzzy(
    candidates: &mut Vec<Candidate>,
    lattice: &BilingualLattice,
    lexicon: &CompiledLexicon,
    n: usize,
) {
    let is_fuzzy_cand = |c: &Candidate| c.tag.starts_with("[纠错");
    if candidates.first().is_some_and(|c| is_fuzzy_cand(c)) {
        let top_cost = candidates[0].l1_cost;
        let top_segs = candidates[0].segments.len();
        let top_spans = candidates[0].segment_spans.clone();
        let top_has_single_char_seg = candidates[0]
            .segments
            .iter()
            .any(|s| s.chars().count() == 1 && !s.is_ascii());
        let clean_full = lattice.typed().is_all_full_syllables();
        if let Some(pos) = candidates.iter().position(|c| {
            should_protect_exact_over_fuzzy(
                c,
                n,
                top_cost,
                top_segs,
                &top_spans,
                top_has_single_char_seg,
                clean_full,
                lexicon,
            )
        }) {
            let top_score = candidates[0].final_score;
            let mut item = candidates.remove(pos);
            let promoted_single_word = item.segments.len() == 1;
            if item.tag == "[整句备选]" {
                item.tag = "[整句]".to_string();
            }
            item.final_score = top_score + 0.05;
            candidates.insert(0, item);
            // 若单段整词（如 `sili -> 私立`）提回第 1 位后，原纠错整词（`实力 [纠错]`）落在第 2 位，
            // 而第 3 位本身也是精确同音整词（`私利`），则把纠错整词对齐到第 3 位（首屏纠错专席），让前 2 位均归精确同音词。
            if promoted_single_word
                && candidates.len() >= 3
                && is_fuzzy_cand(&candidates[1])
                && candidates[1].segments.len() == 1
                && candidates[2].consumed_len == n
                && !is_fuzzy_cand(&candidates[2])
            {
                candidates.swap(1, 2);
                candidates[1].final_score = candidates[0].final_score - 0.02;
                candidates[2].final_score = candidates[1].final_score - 0.02;
            }
        }
    }
}

/// 判断精确完整候选 `c` 是否应在「正确输入优先保护」下压过模糊音纠错首选：
/// 1) 单段精确整词（`<= top_cost + 3.0`）；
/// 2) 精确多字词整句压过含孤立单字的纠错句（`<= top_cost + 2.4`）；
/// 3) 整句段数不超过纠错首选、代价差 `<= 2.2`，且每一处与纠错首选不同的词段均为词库活跃多字词
///    （有二元表时要求 `bigram_follower_count > 0`，自动放行 `私立`/`公立`、排除冷僻凑词 `白心`/`硬气`；
///     无二元表的基础内置词库下要求精确词条 `cost < 14.5`，同时允许与纠错首选完全相同的共享功能词段如 `的`/`贵`）；
/// 4) 仅多 1 段的精确短句：常规 `<= top_cost + 0.8`，或具备显式语料搭配支撑（`l1_colloc_bonus >= 1.5`，如 `在冲绳`/`去冲绳玩`）时放宽至 `<= top_cost + 1.4`。
#[allow(clippy::too_many_arguments)]
fn should_protect_exact_over_fuzzy(
    c: &Candidate,
    n: usize,
    top_cost: f32,
    top_segs: usize,
    top_spans: &[SegmentSpan],
    top_has_single_char_seg: bool,
    clean_full: bool,
    lexicon: &CompiledLexicon,
) -> bool {
    if c.consumed_len != n || c.tag.starts_with("[纠错") {
        return false;
    }
    if c.segments.len() == 1 && c.l1_cost <= top_cost + 3.0 {
        return true;
    }
    if !clean_full {
        return false;
    }
    let all_multi_words = c.segments.len() >= 2
        && c.segments.len() <= top_segs
        && c.segments.iter().all(|s| {
            (!s.is_ascii() && s.chars().count() >= 2) || (s.is_ascii() && s.len() >= 2)
        });
    if top_has_single_char_seg && all_multi_words && c.l1_cost <= top_cost + 2.4 {
        return true;
    }
    if c.segments.len() >= 2
        && c.segments.len() <= top_segs
        && c.l1_cost <= top_cost + 2.2
        && c.segment_spans.iter().all(|sp| {
            let same_as_top = top_spans
                .iter()
                .any(|ts| ts.start == sp.start && ts.end == sp.end && ts.text == sp.text);
            if same_as_top {
                return true;
            }
            if sp.text.is_ascii() {
                return sp.text.len() >= 2;
            }
            if sp.text.chars().count() < 2 {
                return false;
            }
            if lexicon.bigram_count() > 0 {
                lexicon.bigram_follower_count(&sp.text) > 0
            } else {
                let key = sp.code_key.trim_matches('\'');
                lexicon.syllable_trie().exact_lookup(key).iter().any(|id| {
                    let e = lexicon.entry(id);
                    e.text() == sp.text && e.cost() < 14.5
                })
            }
        })
    {
        return true;
    }
    let total_colloc = c.l1_colloc_bonus + c.l1_inferred_colloc_bonus;
    let colloc_allow = if total_colloc >= 1.5 {
        (0.8 + (total_colloc - 1.0) * 0.45).min(2.2)
    } else {
        0.8
    };
    c.segments.len() <= top_segs + 1 && c.l1_cost <= top_cost + colloc_allow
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

