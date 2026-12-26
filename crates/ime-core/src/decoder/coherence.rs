//! 语料二元搭配、跨状语桥接与话题-谓词相干性重评

use super::lex_classes::*;
use super::{Candidate, DecodeContext};
use crate::lattice::{EdgeKind, LatticeEdge};
use ime_lexicon::CompiledLexicon;
use std::collections::HashSet;

/// 跨谓词前副词/助动词与跨上文的统一话题-谓词相干性重评
pub(super) fn apply_topic_predicate_coherence(ctx: &DecodeContext<'_>, candidates: &mut Vec<Candidate>) {
    let lexicon = ctx.lexicon;
    let surrounding_context = ctx.surrounding_context;
    // 跨谓词前副词/助动词与跨上文的统一话题-谓词相干性重评（Topic-Predicate & Context Coherence）：
    // 1) 证据分通道：直接一跳搭配 / 受事话题 O-V 逆向搭配 / `A+的+B` 记入 `l1_colloc_bonus`（直接通道）；
    //    跨谓前桥接的二跳省略中心语与词典四字复合词定语回退记入 `l1_inferred_colloc_bonus`（间接通道）；
    //    无桥接紧邻二跳仅作 L1 温和消歧，绝不压过已有直接一跳搭配的竞争候选，也不送入模型覆盖通道；
    // 2) 中心语优先：跨上文未分词窗口严禁将跨词 4 字切片的前 2 字当主语（根治「学生账号需要｜注销 -> 住校」）；
    // 3) 右侧宾语守卫：不及物谓词后紧跟未解释的多字名词宾语（如 `孩子+要住校+手机号`）时不给予话题-谓词奖励。
    if lexicon.bigram_count() > 0 && candidates.len() > 1 {
        let mut followers_cache: std::collections::HashMap<String, Vec<(&str, f32)>> =
            std::collections::HashMap::new();
        let mut pair_cache: std::collections::HashMap<(String, String, u8), CoherenceScore> =
            std::collections::HashMap::new();
        let ctx_topics = extract_context_clause_topics(surrounding_context);
        // 收集所有非纠错精确候选的表面文本及首个实词谓语，防止二跳把同音竞争候选本身当作「被省略的中间词」（如 `生活 -> 自理 -> 自立`）
        let competing_targets: HashSet<String> = candidates
            .iter()
            .filter(|c| !c.tag.starts_with("[纠错") && !c.text.is_ascii())
            .flat_map(|c| {
                let first_content = c
                    .segments
                    .iter()
                    .find(|s| !is_prepredicate_bridge_segment(s.as_str()))
                    .cloned();
                std::iter::once(c.text.clone()).chain(first_content)
            })
            .collect();
        // 预计算无桥接紧邻上文时的最大直接一跳搭配分（如 `初步 -> 建立 = 2.64`、`生活 -> 自理 = 3.37`、`来到 -> 冲绳 = 1.65`），
        // 确保紧邻二跳推测永远无法推翻已有更强直接搭配的候选，同时保留 `身心 -> 有益` / `手工 -> 技艺` / `行政 -> 权力` 等合理关联。
        let max_adj_direct_ctx: f32 = if !ctx_topics.is_empty() {
            candidates
                .iter()
                .filter(|c| !c.tag.starts_with("[纠错") && c.segments.len() == 1)
                .map(|c| c.l1_colloc_bonus.max(0.0))
                .fold(0.0f32, f32::max)
        } else {
            0.0
        };
        let mut any_adjusted = false;
        for cand in candidates.iter_mut() {
            if cand.tag.starts_with("[纠错") {
                continue;
            }
            let is_clean_full = cand.segment_spans.iter().all(|sp| {
                sp.code_key.bytes().filter(|&b| b != b'\'').count()
                    == sp.end.saturating_sub(sp.start)
            });
            if !is_clean_full {
                continue;
            }
            let segs = &cand.segments;
            let mut best_direct = 0.0f32;
            let mut best_inferred = 0.0f32;
            let mut best_l1_only = 0.0f32;
            // (1) 句内跨谓前成分的话题-谓词与 `A + 的 + B` 定中相干性
            if cand.tag == "[整句]" && segs.len() >= 2 {
                for i in 0..segs.len() {
                    let a = segs[i].as_str();
                    if a.is_ascii()
                        || a.chars().count() < 2
                        || is_non_nominal_function_or_modal_word(a)
                    {
                        continue;
                    }
                    let max_j = segs.len().min(i + 5);
                    for j in (i + 1)..max_j {
                        let mids = &segs[i + 1..j];
                        let b = segs[j].as_str();
                        let is_de_mod = mids.len() == 1 && mids[0] == "的";
                        let starts_locative_pp = mids.first().is_some_and(|m| {
                            matches!(m.as_str(), "在" | "从" | "往" | "向" | "沿" | "沿着" | "于")
                        });
                        let is_locative_pp = starts_locative_pp
                            && ((2..=3).contains(&mids.len())
                                && mids.last().is_some_and(|loc| {
                                    loc.chars().count() >= 2
                                        && (loc.ends_with([
                                            '上', '里', '中', '内', '外', '下', '旁', '边', '前', '后',
                                        ]) || is_corpus_toponym(lexicon, loc))
                                })
                                || (mids.len() == 3
                                    && mids[1].chars().count() >= 2
                                    && !is_non_nominal_function_or_modal_word(&mids[1])
                                    && matches!(
                                        mids[2].as_str(),
                                        "上" | "里" | "中" | "内" | "外" | "下" | "旁" | "边" | "前" | "后"
                                    )));
                        // `j == i + 1`（紧邻段）仅在 `b` 为 3 字「情态/副词1 + 2字谓词」融合块（如 `公立 + 要住校`）时启用，
                        // 其余常规相邻搭配已由 Beam Search 的二元语法完整处理。
                        if mids.is_empty() && split_leading_modal_pred3(lexicon, b).is_none() {
                            continue;
                        }
                        if !mids.is_empty()
                            && !is_de_mod
                            && !is_locative_pp
                            && !(i + 1..j).all(|k| is_bridge_at(cand, k))
                        {
                            // 介词处所短语前缀（如 `[在]` 或 `[在, 高速]`），继续向后等待处所名词收尾
                            if starts_locative_pp && mids.len() <= 2 {
                                continue;
                            }
                            break;
                        }
                        if b.is_ascii() || is_non_nominal_function_or_modal_word(b) {
                            continue;
                        }
                        if is_de_mod {
                            let d_score = if b.chars().count() >= 2 {
                                let d = lexicon.bigram_bonus(a, b);
                                if d >= 2.5 {
                                    (d * 0.72).min(2.80)
                                } else if is_corpus_toponym(lexicon, a) {
                                    effective_bigram_bonus(lexicon, a, b).min(1.50)
                                } else {
                                    0.0
                                }
                            } else if is_corpus_toponym(lexicon, a)
                                && lexicon.bigram_bonus("去", b) >= 1.2
                                && lexicon.bigram_bonus("到", b) >= 1.2
                                && lexicon.bigram_bonus("在", b) >= 1.0
                            {
                                1.40
                            } else {
                                0.0
                            };
                            if d_score > best_direct {
                                best_direct = d_score;
                            }
                        } else if b.chars().count() >= 2 && !is_schedule_time(b) {
                            // 右侧宾语守卫：若谓词后紧跟未解释的 2+ 字名词性宾语（如 `孩子 + 要住校 + 手机号`），
                            // 且当前谓词在语料中呈不及物分布（后继词极少且与右侧名词零搭配），不给予话题-谓词奖励。
                            let pred_core = split_leading_modal_pred3(lexicon, b).unwrap_or(b);
                            let blocked_by_right_object = j + 1 < segs.len() && {
                                let next_seg = segs[j + 1].as_str();
                                !next_seg.is_ascii()
                                    && next_seg.chars().count() >= 2
                                    && !is_non_nominal_function_or_modal_word(next_seg)
                                    && lexicon.bigram_follower_count(pred_core) <= 3
                                    && lexicon.bigram_bonus(pred_core, next_seg) == 0.0
                            };
                            if blocked_by_right_object {
                                continue;
                            }
                            // 介词处所短语桥接（如 `汽车 + [在, 高速公路上] + 行驶`）只采信严格直接一跳强搭配（禁二跳推测，零噪声）
                            let raw = topic_predicate_coherence(
                                lexicon,
                                a,
                                b,
                                true,
                                !is_locative_pp,
                                !is_locative_pp,
                                &competing_targets,
                                &mut followers_cache,
                                &mut pair_cache,
                            );
                            // 若中间仅隔 1 段已在 Beam Search 触发过 `skip_adverbial_bigram_bonus` 的状语副词，扣除已计部分防双重计分
                            let already_skip = if mids.len() == 1
                                && is_prepredicate_modifier_adverb(mids[0].as_str())
                            {
                                let bg = effective_bigram_bonus(lexicon, a, b);
                                if bg >= 1.8 {
                                    (bg * 0.68).min(3.40)
                                } else {
                                    0.0
                                }
                            } else {
                                0.0
                            };
                            let eff_direct = (raw.direct - already_skip).max(0.0);
                            let eff_inferred = (raw.inferred - already_skip).max(0.0);
                            if eff_direct > best_direct {
                                best_direct = eff_direct;
                            }
                            if eff_inferred > best_inferred {
                                best_inferred = eff_inferred;
                            }
                        }
                    }
                }
            }
            // (2) 跨光标前分句末尾话题与当前输入首个实词谓语的相干性（如 `私立好像都要 | zhuxiao`、`账号需要 | zhuxiao`）
            if !ctx_topics.is_empty() && !segs.is_empty() {
                if let Some(target_idx) = (0..segs.len()).find(|&k| !is_bridge_at(cand, k)) {
                    let b = segs[target_idx].as_str();
                    if !b.is_ascii()
                        && b.chars().count() >= 2
                        && !is_non_nominal_function_or_modal_word(b)
                    {
                        for (topic, peeled_any) in &ctx_topics {
                            let has_bridge = *peeled_any || target_idx > 0;
                            if has_bridge {
                                if is_schedule_time(b) {
                                    continue;
                                }
                                // 跨谓前桥接（如 `私立好像都要 | zhuxiao`、`学生账号需要 | zhuxiao`）：
                                // 严格以靠近谓词的真实中心语为准（`allow_head2_split = false`），杜绝把前词定语（如 `学生`）凌驾于中心语（`账号/学籍/会员`）之上。
                                let sc = topic_predicate_coherence(
                                    lexicon,
                                    topic,
                                    b,
                                    true,
                                    false,
                                    true,
                                    &competing_targets,
                                    &mut followers_cache,
                                    &mut pair_cache,
                                );
                                // 若跨上文仅隔 1 段已在 Beam Search 触发过 `skip_adverbial_bigram_bonus` 的状语副词
                                // （如 `胃部 | 偶尔不适`、`睡眠 | 严重不足`），对称扣除已计部分避免双重计分。
                                let already_skip = if target_idx == 1
                                    && !*peeled_any
                                    && is_prepredicate_modifier_adverb(segs[0].as_str())
                                {
                                    let bg = effective_bigram_bonus(lexicon, topic, b);
                                    if bg >= 1.8 {
                                        (bg * 0.68).min(3.40)
                                    } else {
                                        0.0
                                    }
                                } else {
                                    0.0
                                };
                                let eff_direct = (sc.direct - already_skip).max(0.0);
                                let eff_inferred = (sc.inferred - already_skip).max(0.0);
                                if eff_direct > best_direct {
                                    best_direct = eff_direct;
                                }
                                if eff_inferred > best_inferred {
                                    best_inferred = eff_inferred;
                                }
                            } else {
                                // 紧邻无桥接（如 `初步|建立`、`生活|自理`、`已经修复|并编译好`、`身心|有益`）：
                                // 仅允许在单段整词、话题非动词/非处所尾、且当前候选未落后于已有直接一跳搭配胜者时作 L1 温和二跳消歧，
                                // 绝不送入模型覆盖通道，避免虚构中间词推翻直接语料搭配或大模型判断。
                                let topic_is_verb_or_loc = is_attested_action_verb(lexicon, topic)
                                    || topic.chars().next_back().is_some_and(|c| {
                                        matches!(
                                            c,
                                            '到' | '来' | '去' | '了' | '过' | '着' | '上' | '里'
                                                | '下' | '中'
                                        )
                                    });
                                let can_adj_two_hop = segs.len() == 1
                                    && !topic_is_verb_or_loc
                                    && cand.l1_colloc_bonus.max(0.0) + 0.15
                                        >= max_adj_direct_ctx;
                                if can_adj_two_hop {
                                    let sc = topic_predicate_coherence(
                                        lexicon,
                                        topic,
                                        b,
                                        false,
                                        false,
                                        true,
                                        &competing_targets,
                                        &mut followers_cache,
                                        &mut pair_cache,
                                    );
                                    if sc.inferred > best_l1_only {
                                        best_l1_only = sc.inferred;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let total_coh = best_direct.max(best_inferred).max(best_l1_only);
            if total_coh > 0.0 {
                cand.l1_cost -= total_coh;
                if best_direct > 0.0 {
                    cand.l1_colloc_bonus += best_direct;
                }
                // 若同一候选已有更强直接证据，只把超出直接证据的桥接推测增量记入间接通道，防双重计分
                let net_inferred = (best_inferred - best_direct).max(0.0);
                if net_inferred > 0.0 {
                    cand.l1_inferred_colloc_bonus = cand.l1_inferred_colloc_bonus.max(net_inferred);
                }
                cand.final_score = 100.0 - cand.l1_cost;
                any_adjusted = true;
            }
        }
        if any_adjusted {
            candidates.sort_by(|a, b| {
                a.l1_cost
                    .partial_cmp(&b.l1_cost)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
    }

}

/// 第 `i` 个分词能不能连接前面的话题和后面的谓语。「得」「地」读 de 时是补语、状语的标记，前面是动词、形容词或副词，
/// 不是话题（「最新｜得｜信息」「正确｜得｜拼音」）；读 dei 的「得」才是情态词。
#[inline]
fn is_bridge_at(cand: &Candidate, i: usize) -> bool {
    let is_particle = matches!(cand.segments[i].as_str(), "得" | "地")
        && cand.segment_spans.get(i).is_some_and(|sp| sp.code_key == "de");
    !is_particle && is_prepredicate_bridge_segment(cand.segments[i].as_str())
}

/// 拆解 3 字「情态/否定/副词单字 + 2 字谓词」融合块（如 `要住校` -> `住校`、`不住校` -> `住校`），
/// 消除词库预组 3 字谓词遮蔽二元语法中心谓词的问题。
#[inline]
fn split_leading_modal_pred3<'a>(lexicon: &CompiledLexicon, w: &'a str) -> Option<&'a str> {
    if w.is_ascii() {
        return None;
    }
    let mut it = w.chars();
    match (it.next(), it.next(), it.next(), it.next()) {
        (Some(c1), Some(_), Some(_), None)
            if matches!(
                c1,
                '要' | '想' | '能' | '会' | '敢' | '肯' | '愿' | '该' | '得' | '不' | '没' | '别'
                    | '都' | '也' | '还' | '很' | '太' | '更' | '最'
            ) =>
        {
            let tail2 = &w[c1.len_utf8()..];
            if is_non_nominal_function_or_modal_word(tail2) {
                return None;
            }
            // 「该 + 2字名词」（如 该地址/该公司/该账号/该系统）是书面指代词「该（此）」，
            // 而非情态词「应该 + 动词」；仅当后 2 字为语料实证动作动词时才拆作情态谓词，
            // 防止「快递怎么该地址」被错误拆成「快递 → 地址」获得虚假高分间接搭配。
            if c1 == '该' && !is_attested_action_verb(lexicon, tail2) {
                return None;
            }
            Some(tail2)
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Default)]
struct CoherenceScore {
    direct: f32,
    inferred: f32,
}

/// 语料驱动判定 2 字词是否可充当受事话题 O-V 逆向搭配中的处置/及物动词（如 `注销/取消/删除/修改/绑定/办理/申请`），
/// 严格排除纯形容词与不及物状态词。
#[inline]
fn is_corpus_patient_verb(lexicon: &CompiledLexicon, w: &str) -> bool {
    if w.is_ascii() || w.chars().count() != 2 || lexicon.bigram_count() == 0 {
        return false;
    }
    is_attested_action_verb(lexicon, w)
        || lexicon.bigram_bonus("被", w) >= 1.2
        || lexicon.bigram_bonus("办理", w) >= 2.0
        || lexicon.bigram_bonus("申请", w) >= 2.0
        || lexicon.bigram_bonus("予以", w) >= 2.0
}

/// 统一的话题-谓词统计相干性评估（分通道输出直接证据与间接推测证据）：
/// - 中心语优先：优先探测 `topic` 自身及后置中心语 `tail2`（四字复合词与三字兼语/介引词块 `让孩子 -> 孩子`）；
/// - `allow_head2_split = true` 仅用于句内合法的 4 字词典复合词（且要求 `bg(head2, tail2) >= 2.5`，如 `私立学校`），
///   绝不用于未分词的跨上文 4 字切片（防止 `学生账号` 把前词定语 `学生` 凌驾于中心语 `账号` 之上）；
/// - `allow_direct = true` 时同时评估正向 `bg(p, pr) >= 2.2` 与受事话题 O-V 逆向 `bg(pr, p) >= 2.8`（如 `注销 -> 账号 = 4.34`）；
/// - `allow_two_hop = true` 时评估二跳省略中心语 `p -> M -> pr`，并排除同音竞争候选本身作中间词 `M`（如杜绝 `生活 -> 自理 -> 自立`）。
#[allow(clippy::too_many_arguments)]
fn topic_predicate_coherence<'l>(
    lexicon: &'l CompiledLexicon,
    topic: &str,
    pred: &str,
    allow_direct: bool,
    allow_head2_split: bool,
    allow_two_hop: bool,
    competing_targets: &HashSet<String>,
    followers_cache: &mut std::collections::HashMap<String, Vec<(&'l str, f32)>>,
    pair_cache: &mut std::collections::HashMap<(String, String, u8), CoherenceScore>,
) -> CoherenceScore {
    let flags = u8::from(allow_direct)
        | (u8::from(allow_head2_split) << 1)
        | (u8::from(allow_two_hop) << 2);
    let key = (topic.to_string(), pred.to_string(), flags);
    if let Some(&cached) = pair_cache.get(&key) {
        return cached;
    }
    let mut head_probes: [&str; 2] = [""; 2];
    let mut head_len = 0usize;
    head_probes[head_len] = topic;
    head_len += 1;

    let mut modifier_probe: Option<&str> = None;
    let t_chars = topic.chars().count();
    if t_chars == 4 && !topic.is_ascii() {
        let mid_byte: usize = topic.chars().take(2).map(char::len_utf8).sum();
        let head2 = &topic[..mid_byte];
        let tail2 = &topic[mid_byte..];
        if !is_non_nominal_function_or_modal_word(tail2) {
            head_probes[head_len] = tail2;
            head_len += 1;
        }
        if allow_head2_split
            && !is_non_nominal_function_or_modal_word(head2)
            && lexicon.bigram_bonus(head2, tail2) >= 2.5
        {
            modifier_probe = Some(head2);
        }
    } else if t_chars == 3 && !topic.is_ascii() {
        let mut it = topic.chars();
        if let Some(c1) = it.next() {
            if is_pivot_or_prep_char(c1) {
                let tail2 = &topic[c1.len_utf8()..];
                if !is_non_nominal_function_or_modal_word(tail2) {
                    head_probes[head_len] = tail2;
                    head_len += 1;
                }
            }
        }
    }

    let mut pred_probes: [&str; 2] = [pred, ""];
    let mut pred_len = 1usize;
    if let Some(tail2) = split_leading_modal_pred3(lexicon, pred) {
        pred_probes[pred_len] = tail2;
        pred_len += 1;
    }

    let mut res = CoherenceScore::default();
    for &p in &head_probes[..head_len] {
        for &pr in &pred_probes[..pred_len] {
            if allow_direct {
                let d = lexicon.bigram_bonus(p, pr);
                if d >= 2.2 {
                    let s = (d * 1.18).min(4.75);
                    if s > res.direct {
                        res.direct = s;
                    }
                }
                if is_corpus_patient_verb(lexicon, pr) {
                    let rv = lexicon.bigram_bonus(pr, p);
                    if rv >= 2.8 {
                        let s = (rv * 0.95).min(4.20);
                        if s > res.direct {
                            res.direct = s;
                        }
                    }
                }
            }
            if allow_two_hop {
                let fols = followers_cache
                    .entry(p.to_string())
                    .or_insert_with(|| lexicon.bigram_followers(p, 48));
                for &(m, b1) in fols.iter() {
                    if b1 < 2.5 {
                        break;
                    }
                    if m.chars().count() < 2
                        || is_non_nominal_function_or_modal_word(m)
                        || competing_targets.contains(m)
                    {
                        continue;
                    }
                    let b2 = lexicon.bigram_bonus(m, pr);
                    if b2 >= 2.5 {
                        let s = ((b1 * b2).sqrt() * 1.18).min(4.75);
                        if s > res.inferred {
                            res.inferred = s;
                        }
                    }
                }
            }
        }
    }

    // 仅当合法四字词典复合词的中心语（`tail2`）自身无匹配时，才允许定语 `head2` 经间接通道回退（如 `私立学校 -> 私立 -> 高中 -> 住校`）
    if let Some(mod_p) = modifier_probe {
        if res.direct == 0.0 && res.inferred == 0.0 {
            for &pr in &pred_probes[..pred_len] {
                if allow_direct {
                    let d = lexicon.bigram_bonus(mod_p, pr);
                    if d >= 2.2 {
                        let s = (d * 1.05).min(4.20);
                        if s > res.inferred {
                            res.inferred = s;
                        }
                    }
                }
                if allow_two_hop {
                    let fols = followers_cache
                        .entry(mod_p.to_string())
                        .or_insert_with(|| lexicon.bigram_followers(mod_p, 48));
                    for &(m, b1) in fols.iter() {
                        if b1 < 2.5 {
                            break;
                        }
                        if m.chars().count() < 2
                            || is_non_nominal_function_or_modal_word(m)
                            || competing_targets.contains(m)
                        {
                            continue;
                        }
                        let b2 = lexicon.bigram_bonus(m, pr);
                        if b2 >= 2.5 {
                            let s = ((b1 * b2).sqrt() * 1.18).min(4.75);
                            if s > res.inferred {
                                res.inferred = s;
                            }
                        }
                    }
                }
            }
        }
    }

    pair_cache.insert(key, res);
    res
}

/// 统一裁剪光标前上文至当前活跃行：
/// 若去除末尾水平空白（空格/制表符/全角空格）后以 `\n` 或 `\r` 结尾，说明已回车另起新行，直接返回空串 `""`；
/// 否则返回最后一个换行符之后的当前行文本，供上文二元衔接与分句话题提取共用。
#[inline]
pub(crate) fn active_line_before_cursor(surrounding_context: &str) -> &str {
    let horiz = surrounding_context.trim_end_matches(|c: char| matches!(c, ' ' | '\t' | '\u{3000}'));
    if horiz.ends_with(['\n', '\r']) {
        return "";
    }
    horiz.rsplit(['\n', '\r']).next().unwrap_or("")
}

/// 从光标前当前分句末尾剥离连续的谓前副词/助动词/否定词（如 `"私立好像都要"` -> `"私立"`、`"孩子不想"` -> `"孩子"`），
/// 提取末尾 2~4 字话题窗口 `(topic, peeled_any)` 供跨上文话题-谓词相干性重评。
pub(super) fn extract_context_clause_topics(surrounding_context: &str) -> Vec<(String, bool)> {
    let active_line = active_line_before_cursor(surrounding_context);
    if active_line.is_empty() {
        return Vec::new();
    }
    // 若上文以句末/分句标点结尾（如 `"公立不用，"`），当前输入已进入新分句，不再强行跨标点剥离上一分句话题
    if active_line.chars().next_back().is_some_and(|c| {
        "，。！？；,.!?;:：".contains(c)
    }) {
        return Vec::new();
    }
    let clause = active_line
        .rsplit(|c: char| "，。！？；,.!?;:：\"'“”‘’（）()".contains(c))
        .next()
        .unwrap_or("")
        .trim();
    if clause.is_empty() || clause.is_ascii() {
        return Vec::new();
    }
    let chars: Vec<char> = clause.chars().collect();
    let mut end_idx = chars.len();
    let mut peeled = 0usize;
    while end_idx > 0 && peeled < 5 {
        let mut matched_len = 0usize;
        for try_len in [3usize, 2, 1] {
            if end_idx >= try_len {
                let seg: String = chars[end_idx - try_len..end_idx].iter().collect();
                if is_prepredicate_bridge_segment(&seg) {
                    matched_len = try_len;
                    break;
                }
            }
        }
        if matched_len == 0 {
            break;
        }
        end_idx -= matched_len;
        peeled += 1;
    }
    if end_idx < 2 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for win in [4usize, 3, 2] {
        if end_idx >= win {
            let cand: String = chars[end_idx - win..end_idx].iter().collect();
            if !cand.is_ascii() && !is_non_nominal_function_or_modal_word(&cand) {
                out.push((cand, peeled > 0));
            }
        }
    }
    out
}


/// 数据驱动判定多字词是否为语料实证处所/地名（同时受到达动词「到」与处所介词「在」统计修饰，
/// 自动覆盖 `冲绳/曲阜/柏林/潮州/北京/海边`，同时严格排除动作动词 `争抢/偷看/上班` 与非地名同音词 `重生/屈服`）。
#[inline]
pub(super) fn is_corpus_toponym(lexicon: &CompiledLexicon, w: &str) -> bool {
    if w.is_ascii() || w.chars().count() < 2 || lexicon.bigram_count() == 0 {
        return false;
    }
    let zai = lexicon.bigram_bonus("在", w);
    if zai < 0.9 {
        return false;
    }
    let dao = lexicon.bigram_bonus("到", w);
    (dao >= 1.2 && zai >= 1.2) || (dao >= 0.9 && lexicon.bigram_bonus("去", w) >= 0.9)
}

/// 趋向动词「去」对缺失 `bg(去, P)` 的语料地名（如 `曲阜`/`潮州`/`台中`）从同义到达动词「到」投射搭配分
#[inline]
pub(super) fn directional_go_to_toponym_bonus(lexicon: &CompiledLexicon, next_word: &str) -> f32 {
    if next_word.is_ascii() || next_word.chars().count() < 2 || lexicon.bigram_count() == 0 {
        return 0.0;
    }
    if matches!(
        next_word,
        "天亮" | "天黑" | "月底" | "年底" | "年尾" | "深夜" | "半夜" | "后半夜" | "大半夜"
            | "饭点" | "最后" | "末尾"
    ) {
        return 0.0;
    }
    let dao = lexicon.bigram_bonus("到", next_word);
    if dao >= 1.5 && lexicon.bigram_bonus("在", next_word) >= 1.2 {
        dao * 0.95
    } else {
        0.0
    }
}

/// 语料驱动判定多字词是否为典型处所/方位名词（如 `手上/脸上`，受 `在` 与 `的` 修饰且不直接受 `不/要` 否定或情态修饰）：
/// 用于兼语动词句末守卫（禁止 `*不想让孩子手上` 充当句末独立谓词，同时保留句中 `我不想让孩子手上沾油` 与非兼语 `孩子手上有东西`）。
#[inline]
pub(super) fn is_corpus_locative_noun(lexicon: &CompiledLexicon, w: &str) -> bool {
    if w.is_ascii() || w.chars().count() < 2 || lexicon.bigram_count() == 0 {
        return false;
    }
    lexicon.bigram_bonus("在", w) >= 0.8
        && lexicon.bigram_bonus("的", w) >= 0.8
        && lexicon.bigram_bonus("不", w) == 0.0
        && lexicon.bigram_bonus("要", w) == 0.0
}

pub(crate) fn effective_bigram_bonus(
    lexicon: &CompiledLexicon,
    prev_word: &str,
    next_word: &str,
) -> f32 {
    if prev_word.is_empty() || next_word.is_empty() || lexicon.bigram_count() == 0 {
        return 0.0;
    }
    let exact = lexicon.bigram_bonus(prev_word, next_word);
    let mut rev_lazy = None;
    effective_bigram_bonus_with_ranges(
        lexicon,
        prev_word,
        next_word,
        exact,
        None,
        &mut rev_lazy,
        false,
    )
}

#[inline]
pub(super) fn effective_bigram_bonus_with_ranges<'e>(
    lexicon: &CompiledLexicon,
    prev_word: &str,
    next_word: &'e str,
    exact: f32,
    prev_ranges: Option<&std::collections::HashMap<&str, std::ops::Range<u32>>>,
    next_rev_range_lazy: &mut Option<Option<(&'e str, std::ops::Range<u32>)>>,
    next_is_clause_end: bool,
) -> f32 {
    if prev_word.is_empty() || next_word.is_empty() || lexicon.bigram_count() == 0 {
        return 0.0;
    }
    if exact > 0.0 {
        return exact;
    }
    let bg = |p: &str, n: &str| -> f32 {
        if let Some(map) = prev_ranges {
            if let Some(r) = map.get(p) {
                return lexicon.bigram_bonus_in_range(r, p.len(), n);
            }
        }
        lexicon.bigram_bonus(p, n)
    };

    let mut best = 0.0f32;
    let prev_chars = prev_word.chars().count();
    let next_chars = next_word.chars().count();

    // (a0) 前词为双字动体词 `V + 了/过/完/着` 时剥离体标记查 `(V, next)`（支持中文与跨语种，如「发了+货」->「发+货」、「戴着+AirPods」->「戴+AirPods」）
    if !prev_word.is_ascii() && prev_chars == 2 {
        let mut it = prev_word.chars();
        if let (Some(v), Some(suf)) = (it.next(), it.next()) {
            if matches!(suf, '了' | '过' | '完' | '着') {
                let stem = &prev_word[..v.len_utf8()];
                let b = bg(stem, next_word) * 0.78;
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
    //     （如「作业+交了」->「作业+交」、「搞+糊涂了」->「搞+糊涂」；排除「受不了/吃得了」等可能补语 `X不/得了`；
    //     同时对离合动宾词如「吃饭/睡觉/洗澡/开会」禁止把语料噪声 `bg(吃饭, 完)` 投射到不合语法的 `*吃饭完了`）
    let next_aspect_stem = next_aspect_stem_of(next_word, next_chars);
    if let Some(stem) = next_aspect_stem {
        if !(stem == "完" && prev_chars == 2 && is_separable_vo(lexicon, prev_word)) {
            let b = bg(prev_word, stem) * 0.80;
            if b > best {
                best = b;
            }
        }
    }

    // (a3) 封闭类口语单字亲属/人物称谓向书面规范双字词二元语法投射：
    //      书面语料 `libime` 将出边搭配统计在双字规范称谓上（如「孩子 -> 住校 = 3.08」「妈妈 -> ...」「爸爸 -> ...」共上千条），
    //      而口语单字「娃」（出边为 0）、「爸」「妈」等出边极度稀疏；当 `next_chars >= 2` 时投射书面同义词出边分布。
    if prev_chars == 1 && next_chars >= 2 {
        let canonical_kin = match prev_word {
            "娃" => Some("孩子"),
            "爸" => Some("爸爸"),
            "妈" => Some("妈妈"),
            "哥" => Some("哥哥"),
            "姐" => Some("姐姐"),
            "弟" => Some("弟弟"),
            "妹" => Some("妹妹"),
            "爷" => Some("爷爷"),
            "奶" => Some("奶奶"),
            "叔" => Some("叔叔"),
            "姨" => Some("阿姨"),
            _ => None,
        };
        if let Some(canon) = canonical_kin {
            let b = lexicon.bigram_bonus(canon, next_word) * 0.75;
            if b > best {
                best = b;
            }
        }
    }

    // (a3b) 趋向动词「去」+ 语料实证地名（`bg(去, P) == 0` 时从同义到达动词 `到` 投射，如 `去曲阜` ← `到曲阜=1.90 ∧ 在曲阜=1.49`）
    if prev_word == "去" && next_chars >= 2 {
        let b = directional_go_to_toponym_bonus(lexicon, next_word);
        if b > best {
            best = b;
        }
    }

    // (a4) 语料实证地名 + 目的地属性/旅行活动跨词搭配投射（如「冲绳+旅游/酒店/天气/攻略/海边/机票/玩」「曲阜+旅游/酒店」）：
    //      用 `is_corpus_toponym`（`到 ∧ 在` 统计界定真实地名，自动排除 `重生`/`屈服` 与动作动词），
    //      借助语料中的类指代词/上位锚点分布（`当地`→酒店/天气/美食/特产、`旅游`→攻略/景点/门票/住宿/签证、`往返`→机票/车票/航班、`去`→玩/海边/海滩/度假）投射搭配分。
    if prev_chars >= 2 && is_corpus_toponym(lexicon, prev_word) {
        if next_word == "玩" {
            let b = (lexicon.bigram_bonus("去", "玩") * 0.90).min(1.70);
            if b > best {
                best = b;
            }
        } else if next_chars >= 2 && !is_non_nominal_function_or_modal_word(next_word) {
            let mut topo_b = (lexicon.bigram_bonus("当地", next_word) * 1.05).min(1.65);
            let tour_b = lexicon.bigram_bonus("旅游", next_word);
            if tour_b >= 1.5 {
                topo_b = topo_b.max((tour_b * 0.50).min(1.65));
            }
            let rt_b = lexicon.bigram_bonus("往返", next_word);
            if rt_b >= 2.0 && lexicon.bigram_bonus("在", next_word) == 0.0 {
                topo_b = topo_b.max((rt_b * 0.40).min(1.65));
            }
            let go_next = lexicon.bigram_bonus("去", next_word);
            if go_next >= 0.9
                && (lexicon.bigram_bonus("在", next_word) == 0.0
                    || (go_next >= 1.5
                        && lexicon.bigram_bonus("到", next_word) >= 1.2
                        && next_word != prev_word))
            {
                topo_b = topo_b.max((go_next * 0.75).min(1.65));
            }
            if topo_b > best {
                best = topo_b;
            }
        }
    }

    // (a2) 口语致使/处置轻动词分布同义三元组 `{弄, 搞} -> 整` 二元语法投射：
    //      书面语料充分统计了 `弄/搞 + 补语`（如 `弄糊涂=4.07, 搞糊涂=3.71`、`弄清楚/搞清楚`、`弄明白/搞明白`、`弄到手/搞到手`），
    //      而口语同义轻动词「整」在书面语中多作定语「整个/整箱」。取 `min(bg(弄, R), bg(搞, R))` 交集可无噪音提取纯致使补语分布。
    if prev_word == "整" {
        let shared_direct = bg("弄", next_word).min(bg("搞", next_word));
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
            let shared_stem = bg("弄", stem).min(bg("搞", stem));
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
                && !(head == '首' && tail == '都')
                && !is_non_nominal_function_or_modal_word(next_word)
                && !is_ungrammatical_after_classifier(next_word)
                && !(crate::lattice::is_pure_numeral_char(head)
                    && matches!(
                        tail,
                        '里' | '边' | '面' | '上' | '下' | '前' | '后' | '内' | '外'
                    )
                    && !matches!(next_word, "路" | "地" | "远" | "外"));
            let is_degree_tail = matches!(tail, '很' | '太' | '真' | '最' | '更' | '挺' | '蛮' | '超');
            let head_str = &prev_word[..head.len_utf8()];
            let tail_str = &prev_word[head.len_utf8()..];
            let is_scope_adverb_tail = matches!(tail, '也' | '都')
                && (matches!(
                    head,
                    '我' | '你' | '他' | '她' | '它' | '咱' | '您' | '谁' | '啥' | '哪'
                        | '那' | '这' | '再' | '总' | '倒' | '却' | '全' | '各' | '每' | '也'
                ) || bg(head_str, tail_str) >= 1.0)
                && !(next_chars == 1
                    && matches!(
                        (tail, next_word),
                        ('也', "许" | "门" | "先") | ('都', "督" | "市" | "城")
                    ));
            // 封闭类「否定/范围/时间副词 + 助动词/趋向/兼语动词」及「主语/情态/趋向 + 去/来/到/在」双字前词
            // （如「都要」「不想」「我去」「想去」「我在」「回到」）跨分词粒度尾字桥接。
            let is_preverb_modal_tail = matches!(
                head,
                '不' | '没' | '别' | '都' | '也' | '还' | '又' | '再' | '就' | '才' | '只' | '总'
                    | '先' | '刚' | '常' | '全' | '更' | '最' | '真' | '太' | '很'
            ) && matches!(
                tail,
                '要' | '想' | '能' | '会' | '敢' | '肯' | '愿' | '该' | '得' | '去' | '来' | '到'
                    | '在' | '是' | '有' | '让' | '把' | '被' | '给' | '叫' | '请'
            );
            let is_dir_or_loc_tail = matches!(tail, '去' | '来' | '到' | '在')
                && matches!(
                    head,
                    '我' | '你' | '他' | '她' | '它' | '咱' | '您' | '谁' | '想' | '要' | '能'
                        | '会' | '敢' | '肯' | '愿' | '该' | '得' | '回' | '出' | '进' | '上'
                        | '下' | '过' | '跑' | '飞' | '搬' | '送' | '带' | '赶'
                );
            if is_det_or_num
                || is_degree_tail
                || is_scope_adverb_tail
                || is_preverb_modal_tail
                || is_dir_or_loc_tail
            {
                let mut raw_tail = bg(tail_str, next_word);
                if raw_tail == 0.0 && tail == '去' && (is_preverb_modal_tail || is_dir_or_loc_tail) {
                    raw_tail = directional_go_to_toponym_bonus(lexicon, next_word);
                }
                let b = raw_tail * 0.80;
                if b > best {
                    best = b;
                }
            }
        }
    } else if prev_chars == 3 {
        // (b1b) 封闭类三字预组尾字桥接：
        //       1) 「否定/范围副词 + 助动词 + 兼语/介引/趋向动词」（`不想让`、`不要让`、`不想去`）；
        //       2) 「2字非名词功能词 + 助动词/趋向/兼语动词」（`好像要`、`可能要`、`一定要`、`打算去`、`准备去`）；
        //       3) 任意 3 字趋向/处所融合动词（`我想去`、`明天去`、`现在在`、`一起去`，排除可能补语 `*不到`）+ 语料实证地名。
        // (b1c) 3 字「兼语/介词单字 + 2 字名词」融合块（如 `让孩子`、`把账号`、`给客户`）向真实相邻名词中心语桥接 `bg(tail2, next)`。
        let mut it = prev_word.chars();
        if let (Some(c1), Some(c2), Some(c3)) = (it.next(), it.next(), it.next()) {
            let head2 = &prev_word[..c1.len_utf8() + c2.len_utf8()];
            let tail2 = &prev_word[c1.len_utf8()..];
            let tail1 = &prev_word[c1.len_utf8() + c2.len_utf8()..];
            let is_modal_pivot_tail = (matches!(
                c1,
                '不' | '没' | '别' | '都' | '也' | '还' | '又' | '再' | '就' | '才' | '只' | '总'
            ) && matches!(
                c2,
                '想' | '要' | '能' | '会' | '敢' | '肯' | '愿' | '该' | '得' | '法' | '是'
            ) && matches!(
                c3,
                '让' | '把' | '被' | '给' | '叫' | '请' | '去' | '来' | '到' | '在'
            )) || (is_non_nominal_function_or_modal_word(head2)
                && matches!(
                    c3,
                    '要' | '想' | '能' | '会' | '去' | '来' | '到' | '在' | '让' | '把' | '被' | '给'
                ));
            let is_dir_to_toponym = matches!(c3, '去' | '到' | '在')
                && !(c3 == '到' && matches!(c2, '不' | '得'))
                && is_corpus_toponym(lexicon, next_word);
            if is_modal_pivot_tail || is_dir_to_toponym {
                let mut raw_t1 = bg(tail1, next_word);
                if raw_t1 == 0.0 && c3 == '去' {
                    raw_t1 = directional_go_to_toponym_bonus(lexicon, next_word);
                }
                let b = raw_t1 * 0.80;
                if b > best {
                    best = b;
                }
            }
            if is_pivot_or_prep_char(c1) && !is_non_nominal_function_or_modal_word(tail2) {
                let blocked_clause_end_locative = next_is_clause_end
                    && matches!(c1, '让' | '叫' | '请' | '使' | '令')
                    && is_corpus_locative_noun(lexicon, next_word);
                if !blocked_clause_end_locative {
                    let b2 = lexicon.bigram_bonus(tail2, next_word);
                    if b2 > 0.0 {
                        let b = b2 * 0.98;
                        if b > best {
                            best = b;
                        }
                    }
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
                let b1 = bg(prev_word, head_str);
                let b2 = if b1 > 0.0 {
                    lexicon.bigram_bonus(head_str, tail_str)
                } else {
                    0.0
                };
                if b1 > 0.0 && (next_chars == 2 || b2 > 0.0) {
                    let b = (b1 * 0.85 + b2 * 0.50).min(2.40);
                    if b > best {
                        best = b;
                    }
                }
            }
        }
    }

    // (c) 单字动词/介词 + 3~4 字复合名词头/尾双字回退（汉语偏正复合词多为中心语后置，如「戴+隐形[眼镜]」「戴+蓝牙[耳机]」）；
    //     禁止否定副词「不」在纯名词性费用/票证卡复合词上跨语素回退（如 `*不+手[续费]` 误命中 `不+续费`、`*不+[停车]费` 误命中 `不+停车`）
    if prev_chars == 1
        && (3..=4).contains(&next_chars)
        && !(prev_word == "不" && pure_billing_or_doc_noun_head(next_word).is_some())
    {
        let head2_end: usize = next_word.chars().take(2).map(char::len_utf8).sum();
        let tail2_start: usize = next_word
            .chars()
            .take(next_chars - 2)
            .map(char::len_utf8)
            .sum();
        let b_head = bg(prev_word, &next_word[..head2_end]) * 0.80;
        let b_tail = bg(prev_word, &next_word[tail2_start..]) * 0.85;
        let b = b_head.max(b_tail);
        if b > best {
            best = b;
        }
    }

    // (c2) 多字前词 + 3~4 字复合词回退：
    //      1) 双字修饰词 + 偏正复合名词双字中心语回退（如「无线+蓝牙[耳机]」->「无线+耳机」）；
    //      2) 多字前词 + 可组合 3~4 字词首双字回退（如「诺贝尔+[和平]奖」->「诺贝尔+和平」，需语料证实内部 `bg(head2, rest) >= 1.0`，
    //         消除整词因未拆段而在搭配分上落后碎片切分「和平+将」的不对称）。
    if prev_chars >= 2 && (3..=4).contains(&next_chars) {
        if prev_chars == 2 {
            let tail2_start: usize = next_word
                .chars()
                .take(next_chars - 2)
                .map(char::len_utf8)
                .sum();
            let b_tail2 = bg(prev_word, &next_word[tail2_start..]) * 0.82;
            if b_tail2 > best {
                best = b_tail2;
            }
        }
        let head2_end: usize = next_word.chars().take(2).map(char::len_utf8).sum();
        let head2 = &next_word[..head2_end];
        let rest = &next_word[head2_end..];
        if lexicon.bigram_bonus(head2, rest) >= 1.0 {
            let b_head2 = bg(prev_word, head2) * 0.90;
            if b_head2 > best {
                best = b_head2;
            }
        }
    }

    // (d) 汉语话题前置 O-V 逆序回退（如「尾款+付了」->「付+尾款」、「房贷+还了」->「还+房贷」）
    let mut rev_bg = |k: &'e str| -> f32 {
        if prev_ranges.is_some() {
            let entry = next_rev_range_lazy.get_or_insert_with(|| Some((k, lexicon.bigram_range(k))));
            if let Some((rk, r)) = entry {
                if *rk == k {
                    return lexicon.bigram_bonus_in_range(r, k.len(), prev_word);
                }
            }
        }
        lexicon.bigram_bonus(k, prev_word)
    };
    if let Some(stem) = next_aspect_stem {
        if !is_ov_non_verb_function(stem) {
            let b = rev_bg(stem) * 0.65;
            if b > best {
                best = b;
            }
        }
    } else if next_chars == 1 && prev_chars >= 2 && !is_ov_non_verb_function(next_word) {
        let b = rev_bg(next_word) * 0.50;
        if b > best {
            best = b;
        }
    }

    best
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
                    crate::decoder::split_raw_pinyin_to_char_spans(ec_clean.into(), 0, ec_clean.len(), earlier_word)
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


/// 从光标前当前活跃行上文中提取末尾若干个关键词，用于跨句 Bigram 衔接（末尾换行自动断行清空）
pub(super) fn extract_context_tail_words(context: &str) -> Vec<String> {
    let active_line = active_line_before_cursor(context);
    let trimmed = active_line.trim_end_matches(|c: char| c.is_whitespace() || "，。！？、：；,.!?:;\"'“”（）()".contains(c));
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

