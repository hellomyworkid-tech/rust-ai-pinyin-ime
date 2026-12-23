//! 词对搭配、句尾支撑与前向转移语法评分

use super::coherence::is_corpus_toponym;
use super::lex_classes::*;
use super::BeamState;
use crate::lattice::{BilingualLattice, EdgeKind, LatticeEdge};
use ime_lexicon::CompiledLexicon;
use std::rc::Rc;

/// 「并 / 先 / 刚 / 已… + 动作动词」（如「先+编译」）计入直接搭配证据的分值。
/// 有上文时，超出死区（`ime-ai` 的 `L1_DIRECT_COLLOC_DEADZONE_WITH_CONTEXT` = 1.10）的 0.60 折算成 3.36 nat：
/// 挡得住模型的词频偏好（「那我们｜还是先编译」落后「变异」1.5～2.5 nat），也让得过明确的上文
/// （「病毒｜还是先变异」领先 4.5 nat）。两个常量要一起调
const PREVERB_ACTION_EVIDENCE: f32 = 1.70;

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
        && is_telic_action_verb(w)
    {
        bonus += 3.15;
    }

    // 1c. 动结式结果补语「动词 + 完」（如「收拾+完」「编译+完」「先整理+完」）
    if !edge.is_fuzzy && w == "完" {
        let ends_with_telic_verb = is_telic_action_verb(prev_word)
            || (prev_word.chars().count() >= 3
                && ["刚刚", "已经", "终于", "总算", "还没", "刚", "先", "快", "已"]
                    .iter()
                    .find_map(|p| prev_word.strip_prefix(p))
                    .is_some_and(is_telic_action_verb));
        if ends_with_telic_verb {
            bonus += 3.35;
        }
    }

    // 1b. 现代汉语高产名词性类后缀（[多字实词] + 区/饭/费/群/店/馆/站/卡/券/感/圈/风/版/户/娃/栏/框/窗/屏/页）构词补偿，
    //     消除单字后缀因未预组进词库而相对高频同音字或双字动词额外承受的步长与字频差；
    //     同时严格排除程度/频率副词、代词、连词、助动词与否定短语宿主（防止 `非常懒`/`特别烂`/`我们蓝`/`我们也` 误成名词后缀）。
    //     例外：「卡」兼属名词类后缀（银行卡/同步卡）与口语状态谓词（特别卡/非常卡/有点卡/一直卡/超级卡），
    //     仅对精确封闭类谓前程度/频率/否定副词（不使用 `starts_with` 通配，防止误中 `很多/超过/挺好的/太好了/略有`）保持对称标尺。
    if !edge.is_fuzzy
        && edge.syllable_count == 1
        && matches!(
            w,
            "区" | "卡" | "饭" | "费" | "群" | "店" | "馆" | "站" | "券" | "感" | "圈" | "风"
                | "版" | "户" | "娃" | "栏" | "框" | "屏" | "窗" | "页"
        )
        && prev_word.chars().count() >= 2
        && !prev_word.is_ascii()
    {
        if w == "区" {
            if !matches!(prev_word, "夫人" | "妇人" | "本人" | "别人" | "有人" | "没人" | "个人") {
                bonus += if prev_word.ends_with('人') { 3.65 } else { 2.35 };
            }
        } else {
            let non_nominal_host = prev_word.ends_with(['的', '得', '地', '了', '着', '过', '吗', '呢', '吧', '啊', '呀'])
                || prev_word.starts_with(['不', '没', '别', '莫', '勿', '很', '太', '更', '最', '挺', '蛮', '超', '真'])
                || is_prepredicate_modifier_adverb(prev_word)
                || is_chinese_numeral_word(prev_word)
                || is_classifier_phrase(prev_word)
                || matches!(
                    prev_word,
                    "我们" | "你们" | "他们" | "她们" | "它们" | "咱们" | "自己" | "大家"
                        | "别人" | "有人" | "没人" | "如果" | "因为" | "所以" | "但是" | "虽然"
                        | "而且" | "或者" | "还是" | "可以" | "能够" | "应该" | "应当" | "需要"
                        | "必须" | "可能" | "愿意" | "希望" | "觉得" | "感觉" | "认为" | "以为"
                        | "变得" | "越来越" | "实在" | "过于" | "比较" | "这么" | "那么" | "怎么"
                        | "什么" | "为何" | "为什么" | "简直" | "居然" | "竟然" | "确实"
                        | "很多" | "好多" | "不少" | "多少" | "几百" | "几千" | "几万" | "各种"
                        | "各类" | "所有" | "全部"
                );
            if w == "卡" {
                let is_ka_stative_modifier = non_nominal_host
                    && ((is_prepredicate_modifier_adverb(prev_word)
                        && !matches!(prev_word, "略有" | "稍有" | "偶有" | "常有"))
                        || matches!(
                            prev_word,
                            "变得" | "越来越" | "实在" | "过于" | "比较" | "这么" | "那么" | "简直"
                                | "居然" | "竟然" | "确实" | "超级" | "有点儿" | "真的" | "不太"
                                | "很不" | "真不" | "并不" | "绝不" | "从不" | "一点不" | "根本不"
                                | "完全不"
                        ));
                if !non_nominal_host || is_ka_stative_modifier {
                    bonus += 2.35;
                }
            } else if !non_nominal_host {
                if matches!(
                    w,
                    "饭" | "费" | "群" | "店" | "馆" | "站" | "券" | "感" | "圈" | "风" | "版" | "户" | "娃"
                ) {
                    bonus += 2.35;
                } else if w == "栏" || w == "页" {
                    bonus += 2.45;
                } else if w == "框" {
                    bonus += 3.25;
                } else if w == "屏" {
                    bonus += 2.95;
                } else if w == "窗" {
                    bonus += 0.95;
                }
            }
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
        } else if edge.kind == EdgeKind::ChineseWord
            && edge.syllable_count >= 2
            && !edge.is_fuzzy
            && !is_non_nominal_function_or_modal_word(w)
        {
            bonus += 0.65;
        }
    } else if is_chinese_numeral_word(prev_word)
        || matches!(
            prev_word,
            "这一" | "那一" | "哪一" | "第一" | "第二" | "第三" | "第四" | "第五" | "上一"
                | "下一" | "前一" | "后一" | "另一" | "每一" | "某一" | "同一" | "唯一" | "这"
                | "那" | "哪" | "每" | "某" | "各" | "首" | "末" | "几" | "好几"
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


/// 句尾构式轻量步长校准：仅补偿多段切分相对词库预组整词或非虚词单字步长的结构性落差，
/// 保持合理同音竞争项留在打分池与首页备选中交由端侧大模型裁决，避免高额硬加分把日常词剪出候选池。
pub(super) fn clause_end_support(
    lexicon: &CompiledLexicon,
    lattice: &BilingualLattice,
    edges: &[&LatticeEdge],
    context: &str,
) -> (f32, f32) {
    let none = (0.0, 0.0);
    let Some((last, left)) = edges.split_last() else {
        return none;
    };
    if left.is_empty() && context.is_empty() {
        return none;
    }
    let tail = last.text.as_str();
    let prev = left.last().map_or(context, |e| e.text.as_str());

    // 1) 机构/组织/期次后缀接单字编号（如「妇联五」「复联五」「开发组三」）：
    //    退还孤立实字比虚词多出的 3.25 - 1.75 步长；排除非编号类高频范围词、方位词与动词词尾（如「全部」「内部」「上班」「下班」「过期」）。
    if matches!(tail, "一" | "二" | "三" | "四" | "五" | "六" | "七" | "八" | "九" | "十")
        && prev.chars().nth(1).is_some()
        && prev.ends_with([
            '联', '局', '部', '组', '队', '班', '室', '站', '馆', '区', '章', '集', '卷', '期', '季', '版',
        ])
        && !is_non_nominal_function_or_modal_word(prev)
        && !is_non_serial_org_word(prev)
    {
        return (1.50, 0.0);
    }

    // 2) 方式疑问词（咋/怎么/如何/怎样）+ 低频寄递动宾词（取件/寄件/查件/退件/收件/派件/发件/送件）：
    //    仅覆盖狭义寄递动宾组合（不碰发火/颓废/收获等高频同音词），以温和 L1 词频追平 + 轻量间接证据防止模型把「怎么寄件」误改回「怎么几件」，
    //    同时保留同音备选在打分池与首页前排。
    if last.syllable_count == 2 && is_parcel_question(prev, tail) {
        // 裸疑问起手（如「这是咋」「那是咋」）在 L2 走无话题保护（`has_context = false`），保持与连打相同的 `2.20` 标尺，
        // 避免与有实词上文时的 `4.30` 错配叠加。
        let ctx_trimmed = context.trim();
        let bare_ctx = ctx_trimmed.is_empty()
            || (ctx_trimmed.chars().count() <= 5
                && ctx_trimmed.chars().all(|c| {
                    matches!(
                        c,
                        '这' | '那' | '是' | '咋' | '怎' | '么' | '如' | '何' | '样'
                            | '就' | '都' | '也' | '还' | '又'
                    )
                }));
        let inferred = if bare_ctx { 2.20 } else { 4.30 };
        // `咋 + 寄递动宾词` 的 `2.10` L1 步长补偿已前移至 Beam 转移期 `0c5`（杜绝重复计分），此处仅保留 L2 间接证据与非 `咋` 疑问词的补偿。
        let relief = if prev == "咋" && !left.is_empty() { 0.0 } else { 2.10 };
        return (relief, inferred);
    }
    // 人称宾语补足了方向短语中的动作，同时接受「咋去 + 见他」和「咋 + 去见 + 他」（防止词库中「砸去」4444 压过「咋去」3333）。
    if let Some(stem) = tail.strip_suffix(['你', '我', '他', '她']) {
        let transitive = |v: &str| matches!(v, "见" | "找" | "看" | "接" | "问");
        let before_prev = left
            .iter()
            .rev()
            .nth(1)
            .map_or(context, |e| e.text.as_str());
        if (prev.strip_suffix('去').is_some_and(ends_with_how) && transitive(stem))
            || (stem.is_empty()
                && prev.strip_prefix('去').is_some_and(transitive)
                && ends_with_how(before_prev))
        {
            return (1.50, 0.0);
        }
    }

    // 3) 改期构式「[具体事件/实体主语] + (副词) + 改/改到/改成/换到/推到/定在/挪到 + [日程时间词/时间/日期] + (单字动词) + 了」：
    //    - L1 步长补偿已前移至 Beam 转移期 `0c4`（确保 T9 中途不被「还/海峡/海狗/该州」剪出束，并覆盖「快递改明天送了」）；
    //    - 此处严格去重（返回 `relief = 0.0`），仅补充句末完结时的 L2 间接证据 `inferred`（支持星期改星期如「周一改周二了」）。
    if tail == "了" && !left.is_empty() {
        let trailing_verb_skipped = left.len() >= 2
            && prev.chars().count() == 1
            && matches!(prev, "送" | "发" | "开" | "考" | "办" | "谈" | "面" | "去" | "来" | "播" | "交" | "走" | "飞");
        let mut preceding = left.iter().rev();
        let time_word = if trailing_verb_skipped {
            let _ = preceding.next();
            preceding.next().map_or("", |e| e.text.as_str())
        } else {
            let _ = preceding.next();
            prev
        };
        let remaining_after_time = if trailing_verb_skipped {
            left.len().saturating_sub(2)
        } else {
            left.len().saturating_sub(1)
        };
        let verb = preceding.next().map_or(context, |e| e.text.as_str());
        let verb_from_ctx = remaining_after_time == 0;
        let is_rebracketed_change = verb
            .strip_prefix('改')
            .is_some_and(|carry| is_split_schedule_time(carry, time_word));
        let is_fused_change = matches!(verb, "改到" | "改成" | "换到" | "推到" | "定在" | "挪到")
            || verb.strip_suffix('改').is_some_and(is_change_adverb);
        let matches_time = is_reschedule_target(time_word) && (verb == "改" || is_fused_change);
        if matches_time || is_rebracketed_change {
            let before_verb = preceding.next().map(|e| e.text.as_str());
            let subj = if (verb == "改" || is_rebracketed_change) && before_verb.is_some_and(is_change_adverb) {
                preceding
                    .next()
                    .map(|e| e.text.as_str())
                    .or_else(|| (!context.is_empty()).then_some(context))
            } else {
                before_verb.or_else(|| (!verb_from_ctx && !context.is_empty()).then_some(context))
            };
            if let Some(subject) = subj {
                if is_reschedulable_pair(subject, time_word) {
                    // 当 `verb` 来自上文（本串仅输入「明天了」）时，`0c4` 未在当前串运行，仍需补齐 L1 补偿；
                    // 其余情况 `0c4` 已在 Beam 转移期精准给过补偿，此处严禁重复加分。
                    let relief = if verb_from_ctx {
                        if is_rebracketed_change {
                            2.40
                        } else if verb == "改" {
                            4.35
                        } else {
                            2.85
                        }
                    } else {
                        0.0
                    };
                    let inferred = if context.is_empty() { 2.05 } else { 4.30 };
                    return (relief, inferred);
                }
            }
        }
    }

    // 4) 处所方位 + 句末语气助词（如「内容里吧」「内容里吗」「文件里吧」「文章里吧」「内容｜里吧」）：
    //    - 已预组 3+ 字方位词（如「内容里」~15.0 vs「公司里/院子里/电脑里/手机里/花园里/系统里」<=12.1）：
    //      按基础代价差按需校准，仅对低权重增补词（base_cost >= 13.0）补齐步长与轻量间接证据，
    //      不对本身已高频的「公司里/院子里/手机里/系统里」叠加模型覆写分，从而保住「公司立马」「系统立马」「手机立马」「花园篱笆」；
    //    - 拆分为「名词 + 里 + 语气词」时区分「吧/呢/啊/呀」与易和「立马」竞争的「吗」，控制补偿幅度防误剪。
    if is_clause_final_modal_particle(tail) || matches!(tail, "啊" | "呀") {
        let is_ma = tail == "吗";
        if prev == "里" {
            let head = left.iter().rev().nth(1);
            let noun = head.map_or(context, |e| e.text.as_str());
            let attested = head.is_some_and(|e| {
                lattice.edges_from[e.start].iter().any(|fused| {
                    !fused.is_fuzzy
                        && fused.end == last.start
                        && fused.text.strip_suffix('里') == Some(noun)
                })
            });
            if (attested && noun.chars().count() >= 2) || supports_interior(lexicon, noun) {
                // 当名词已由 `中/内` 实证支持内部方位（如「文档中」「文件中」）但语料对口语「里」自身缺少直接 Bigram 时，
                // 补齐其相对高统计「X+里」（如「文章+里」≈1.15）的 Bigram 差额；对 >2 字上文同步核查末 2 字中心语 `head`，
                // 避免「这个花园 | 里吧」把 Beam Search 已计入的 `bg("花园", "里")` 重复补齐。
                let missing_li_bg = if !is_ma {
                    let head2_bg = noun
                        .char_indices()
                        .rev()
                        .nth(1)
                        .map(|(i, _)| lexicon.bigram_bonus(&noun[i..], "里"))
                        .unwrap_or(0.0);
                    let existing_li_bg = lexicon.bigram_bonus(noun, "里").max(head2_bg);
                    (1.15 - existing_li_bg).clamp(0.0, 1.15)
                } else if !attested && lexicon.bigram_count() == 0 {
                    // 无二元表基础词库既无预组 `X里` 词条也无 `bg(noun, "里")`，补齐 3 段拼接相对 `立马` 的步长落差
                    1.65
                } else {
                    0.0
                };
                let relief = (if is_ma { 3.40 } else { 4.05 }) + missing_li_bg;
                let inferred = if is_ma {
                    if context.is_empty() { 2.00 } else { 3.50 }
                } else if context.is_empty() {
                    2.10
                } else {
                    4.30
                };
                return (relief, inferred);
            }
        } else if let Some(prev_edge) = left.last() {
            // 低权重增补的 3+ 字「X里」词条（如 tencent/ext 中平权 100 的 `内容里`/`文件里`/`文章里`/`蚊帐里`，`base_cost >= 13.0`）
            // 丢失了词干名词的真实词频；按网格中词干 `X` 的真实代价还原组合代价（`stem_cost + 2.6`），
            // 让高频名词（文章/内容/文件/评论/文档）自然压过低频同音名词（蚊帐/农场），
            // 同时对基础词库中已有真实统计权重的 `公司里/院子里/电脑里/手机里/花园里/系统里`（`base_cost < 13.0`）零干预。
            if prev_edge.kind == EdgeKind::ChineseWord && prev_edge.base_cost >= 13.0 {
                if let Some(stem) = prev.strip_suffix('里').filter(|s| s.chars().count() >= 2) {
                    let stem_cost = lattice.edges_from[prev_edge.start]
                        .iter()
                        .filter(|e| !e.is_fuzzy && e.text == stem)
                        .map(|e| e.base_cost)
                        .fold(f32::INFINITY, f32::min);
                    let target = if stem_cost.is_finite() {
                        (stem_cost + 2.6).max(10.6)
                    } else {
                        12.0
                    };
                    let excess = (prev_edge.base_cost - target).clamp(0.0, 4.2);
                    if excess > 0.25 {
                        let inferred = if excess >= 2.0 {
                            if context.is_empty() { 2.10 } else { 3.20 }
                        } else {
                            0.0
                        };
                        return (excess, inferred);
                    }
                }
            }
        }
    }
    none
}


/// 重叠复合词 / 尾词干回退验证命中类型（供 L1 解码器与晶格打捞共用同一逻辑）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlapSubcompoundKind {
    /// 末尾 2 字中心词干与单字后缀构成词库实录 3 字复合词（如 `垃圾邮件+箱 ← 邮件箱`、`蓝牙耳机+盒 ← 耳机盒`、`蓝牙耳机+壳 ← 耳机壳`），
    /// 同时包含既有 3 字复合词又有强尾词干二元搭配的情形（如 `消息列表+页 ← 列表页 & bg(列表,页)=3.07`）。
    LexiconCompound { has_tail_bigram: bool },
    /// 词库未预组 3 字复合词，但百万级二元表存在强尾词干搭配 `bg(tail2, cur_char) >= 1.5`（如 `bg(通知,栏)=3.09`）。
    TailBigram,
}

/// 词库驱动的零拷贝重叠复合词 / 尾词干回退核验（零硬编码后缀表，零堆内存分配）：
/// 当 3~4 字精确复合词 `prev_text`（如「垃圾邮件」「蓝牙耳机」「消息列表」「电脑散热」「垃圾回收」）
/// 后接背负孤立单字税的精确内容单字 `cur_text`（如「箱」「盒」「页」「架」「壳」）时：
/// 1) 剥离 `prev_text` 末尾 2 字中心词干 `tail2`（且核验 `tail2` 为词库实录 2 字词 `cost < 15.0`，防误切词边界）；
/// 2) 零拷贝遍历音节 Trie 核验 `tail2 + cur_text` 是否为词库 3 字词（`cost < 17.2`，覆盖 `rime_ice_base` 与 `tencent/ext` 平权增补词条，
///    过滤 `weight=1` 极低频噪点），或核验 `bg(tail2, cur_text) >= 1.5`。
pub(crate) fn overlapping_subcompound_support(
    lexicon: &CompiledLexicon,
    prev_text: &str,
    prev_code: &str,
    cur_text: &str,
    cur_syl: &str,
) -> Option<OverlapSubcompoundKind> {
    if prev_text.is_ascii() || cur_text.is_ascii() || cur_syl.is_empty() {
        return None;
    }
    let mut cur_it = cur_text.chars();
    let (Some(cur_ch), None) = (cur_it.next(), cur_it.next()) else {
        return None;
    };
    if is_common_sentence_particle(cur_text)
        || is_clause_final_modal_particle(cur_text)
        || matches!(
            cur_text,
            "嘛" | "啦" | "哦" | "噢" | "呗" | "哈" | "呐" | "们" | "么" | "些" | "儿"
        )
        || crate::lattice::is_pure_numeral_char(cur_ch)
    {
        return None;
    }
    let prev_char_count = prev_text.chars().count();
    if !(3..=4).contains(&prev_char_count) {
        return None;
    }
    if prev_text.ends_with([
        '的', '得', '地', '了', '着', '过', '吗', '呢', '吧', '啊', '呀', '啦', '不', '没', '很',
        '太', '更', '最', '都', '也', '就', '才', '又', '还',
    ]) || is_prepredicate_modifier_adverb(prev_text)
        || is_non_nominal_function_or_modal_word(prev_text)
    {
        return None;
    }
    // 3 字前词若以介词/副词/助动词/代词起手（如「趁现在」「在今天」「从以前」），整体为介宾/状中短语而非定中复合名词，不得触发重叠名词后缀
    if prev_char_count == 3
        && prev_text.starts_with([
            '趁', '按', '照', '凭', '据', '因', '为', '向', '往', '朝', '对', '从', '自', '离',
            '比', '跟', '同', '把', '被', '给', '让', '叫', '使', '以', '在', '到', '去', '来',
            '想', '要', '能', '会', '可', '该', '得', '不', '没', '别', '很', '太', '更', '最',
            '都', '也', '就', '才', '又', '还', '已', '正', '只', '真', '挺', '蛮', '我', '你',
            '他', '她', '它', '咱', '这', '那', '哪',
        ])
    {
        return None;
    }
    let (tail2_byte_idx, _) = prev_text.char_indices().rev().nth(1)?;
    let tail2 = &prev_text[tail2_byte_idx..];
    if is_non_nominal_function_or_modal_word(tail2)
        || is_prepredicate_modifier_adverb(tail2)
        || matches!(
            tail2,
            "现在" | "目前" | "以前" | "以后" | "之前" | "之后" | "刚才" | "刚刚" | "今天"
                | "明天" | "昨天" | "今晚" | "明早" | "今年" | "明年" | "去年" | "当时"
                | "那时" | "这时" | "平时" | "有时" | "随时" | "一直" | "永远" | "曾经"
                | "将来" | "未来" | "这里" | "那里" | "哪里" | "这边" | "那边" | "哪边"
                | "这么" | "那么" | "怎么" | "什么" | "一样" | "一点" | "一下" | "一些"
                | "一切"
        )
        || tail2.starts_with([
            '的', '得', '地', '了', '着', '过', '不', '没', '很', '太', '更', '最', '都', '也',
            '就', '才', '又', '还', '我', '你', '他', '她', '它', '咱', '这', '那', '哪', '什',
            '怎',
        ])
        || tail2
            .chars()
            .next()
            .is_some_and(crate::lattice::is_pure_numeral_char)
    {
        return None;
    }
    let trimmed_code = prev_code.trim_matches('\'');
    let mut syl_rev = trimmed_code.rsplit('\'');
    let s2 = syl_rev.next()?;
    let s1 = syl_rev.next()?;
    if s1.is_empty() || s2.is_empty() {
        return None;
    }
    let total_syls = 2 + syl_rev.count();
    if total_syls != prev_char_count {
        return None;
    }
    let syl_trie = lexicon.syllable_trie();
    let nd1 = syl_trie.advance_node(0, s1)?;
    let nd_sep1 = syl_trie.advance_node(nd1, "'")?;
    let nd2 = syl_trie.advance_node(nd_sep1, s2)?;
    let tail2_valid = syl_trie.exact_entries(nd2).into_iter().any(|id| {
        let e = lexicon.entry(id);
        e.text() == tail2 && e.cost() < 15.0
    });
    if !tail2_valid {
        return None;
    }
    let has_tail_bg = lexicon.bigram_bonus(tail2, cur_text) >= 1.5;
    if let Some(nd_sep2) = syl_trie.advance_node(nd2, "'") {
        if let Some(nd3) = syl_trie.advance_node(nd_sep2, cur_syl) {
            let target_len = tail2.len() + cur_text.len();
            for id in syl_trie.exact_entries(nd3) {
                let e = lexicon.entry(id);
                let et = e.text();
                if et.len() == target_len
                    && et.starts_with(tail2)
                    && et.ends_with(cur_text)
                    && e.cost() < 17.2
                {
                    return Some(OverlapSubcompoundKind::LexiconCompound {
                        has_tail_bigram: has_tail_bg,
                    });
                }
            }
        }
    }
    if has_tail_bg {
        return Some(OverlapSubcompoundKind::TailBigram);
    }
    None
}

/// 转移规则结构化输出：将纯切分步长补偿（`cost_relief`）与词库/百万级 Bigram 实证的直接搭配证据（`direct_evidence`）
/// 统一归口，确保 L1 解码器与端侧大模型基于同一份语料证据账本裁决，避免调权时高置信规则失护复现。
#[derive(Clone, Copy, Default)]
pub(super) struct TransitionScore {
    pub(super) cost_relief: f32,
    pub(super) direct_evidence: f32,
}

/// 现代汉语语法结构与虚词同音搭配奖励（在 Beam Search 转移时实时消歧「再/在」「吧/把」「的/地/得」「了/乐」）
#[allow(clippy::too_many_arguments)]
pub(super) fn grammar_transition_bonus<'a>(
    lexicon: &CompiledLexicon,
    state: &'a BeamState,
    prev_word: &str,
    active_context: &str,
    edge: &LatticeEdge,
    n: usize,
    has_common_exact_whole_word: bool,
    context_has_ba: bool,
    direct_lex_bg: f32,
    pair_colloc_bonus: f32,
    prev_is_numeral: bool,
    prev_is_num_meas: bool,
    prev_is_single_meas: bool,
    edge_is_multi_unit: bool,
    edge_is_single_meas: bool,
    prev_0a2_sep: &std::collections::HashMap<&str, Option<u32>>,
    edge_0a2_cache: &mut std::collections::HashMap<(&'a str, &'a str), f32>,
    edge_0c2_cache: &mut std::collections::HashMap<(&'a str, &'a str), Option<f32>>,
) -> TransitionScore {
    let mut bonus = pair_colloc_bonus;
    let mut direct_evidence = 0.0f32;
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
                        && direct_lex_bg == 0.0
                    {
                        let prev_code = prev_e.code_key.trim_matches('\'');
                        let last_syl = edge
                            .code_key
                            .trim_matches('\'')
                            .rsplit('\'')
                            .next()
                            .unwrap_or("");
                        if !prev_code.is_empty() && !last_syl.is_empty() {
                            let hit = *edge_0a2_cache
                                .entry((prev_e.text.as_str(), prev_code))
                                .or_insert_with(|| {
                                    let sep_nd = prev_0a2_sep.get(prev_code).copied().flatten();
                                    if let Some(nd2) = sep_nd {
                                        let syl_trie = lexicon.syllable_trie();
                                        if let Some(nd3) = syl_trie.advance_node(nd2, last_syl) {
                                            let target_len = prev_e.text.len() + last_char.len_utf8();
                                            for id in syl_trie.exact_entries(nd3) {
                                                let et = lexicon.entry(id).text();
                                                if et.len() == target_len
                                                    && et.starts_with(&prev_e.text)
                                                    && et.ends_with(last_char)
                                                {
                                                    return 1.75;
                                                }
                                            }
                                        }
                                    }
                                    0.0
                                });
                            bonus += hit;
                            if hit > 0.0 {
                                direct_evidence += hit.min(1.50);
                            }
                        }
                    }
                }
            }
        }
    }

    // 0a3. 词库驱动的重叠复合词 / 尾词干回退验证（`[3~4字复合名词 AB+CD] + [单字中心后缀 E]` ← 词库 3 字词 `CD+E` 或强 `bg(CD, E)`，
    //      如「垃圾邮件+箱」←「邮件箱」、「蓝牙耳机+盒」←「耳机盒」、「消息列表+页」←「列表页」、「电脑散热+架」←「散热架」、「蓝牙耳机+壳」←「耳机壳」）：
    //      1) 句中（`edge.end < n`）仅给予温和退税与重叠补偿（不写 `direct_evidence`），既让 `垃圾邮件箱清空`/`蓝牙耳机盒丢了` 顺利入池由模型裁决，
    //         又确保 `垃圾邮件想删除`/`蓝牙耳机和充电宝` 等句中虚词路径在 L1 仍稳居首选、零误伤；
    //      2) 句尾闭合（`edge.end == n`）给予完整退税与重叠证据（与规则 `1b` 严格去重，零双重计分），消除 4 字高频词贪心吞并 + 孤立单字税造成的断崖，
    //         同时写入 `direct_evidence` 保护完整名词短语不被因果 LM 对句尾悬空虚词（`蓝牙耳机和…`/`垃圾邮件向…`）的开放前缀偏差误翻；
    //      3) 若该重叠复合词后紧接方位词（`里/中/内/外/上/下`，如「垃圾邮件箱里」「蓝牙耳机盒里」「垃圾回收箱里」），
    //         在方位词转移步补齐前一步保留的闭合差额与 3 段相对 2 字词的步长差，使其稳入评分池交由模型裁决。
    if !has_common_exact_whole_word
        && !edge.is_fuzzy
        && edge.kind == EdgeKind::ChineseChar
        && edge.syllable_count == 1
        && !w.is_ascii()
        && direct_lex_bg == 0.0
        && edge.code_key.bytes().filter(|&b| b != b'\'').count() == edge.end.saturating_sub(edge.start)
    {
        if paid_isolated_char_tax(edge) {
            if let Some(prev_e) = state.edges.iter().rev().find(|e| !e.text.is_empty()) {
                if !prev_e.is_fuzzy
                    && prev_e.kind == EdgeKind::ChineseWord
                    && (3..=4).contains(&prev_e.syllable_count)
                    && prev_e.code_key.bytes().filter(|&b| b != b'\'').count()
                        == prev_e.end.saturating_sub(prev_e.start)
                {
                    if let Some(kind) = overlapping_subcompound_support(
                        lexicon,
                        &prev_e.text,
                        &prev_e.code_key,
                        w,
                        edge.code_key.trim_matches('\''),
                    ) {
                        let (target_relief, ev) = match (kind, is_end) {
                            (
                                OverlapSubcompoundKind::LexiconCompound { has_tail_bigram },
                                true,
                            ) => {
                                let r = if has_tail_bigram { 6.80 } else { 6.45 };
                                (r, 2.65)
                            }
                            (OverlapSubcompoundKind::LexiconCompound { .. }, false) => (4.20, 0.0),
                            (OverlapSubcompoundKind::TailBigram, true) => (4.60, 1.60),
                            (OverlapSubcompoundKind::TailBigram, false) => (2.40, 0.0),
                        };
                        let excess = (target_relief - pair_colloc_bonus.max(0.0)).max(0.0);
                        bonus += excess;
                        direct_evidence += ev;
                    }
                }
            }
        } else if matches!(w, "里" | "中" | "内" | "外" | "上" | "下") {
            let mut rev = state.edges.iter().rev().filter(|e| !e.text.is_empty());
            if let (Some(prev_e), Some(prev_prev_e)) = (rev.next(), rev.next()) {
                if !prev_e.is_fuzzy
                    && prev_e.kind == EdgeKind::ChineseChar
                    && prev_e.syllable_count == 1
                    && paid_isolated_char_tax(prev_e)
                    && !prev_prev_e.is_fuzzy
                    && prev_prev_e.kind == EdgeKind::ChineseWord
                    && (3..=4).contains(&prev_prev_e.syllable_count)
                    && prev_e.code_key.bytes().filter(|&b| b != b'\'').count()
                        == prev_e.end.saturating_sub(prev_e.start)
                    && prev_prev_e.code_key.bytes().filter(|&b| b != b'\'').count()
                        == prev_prev_e.end.saturating_sub(prev_prev_e.start)
                {
                    if matches!(
                        overlapping_subcompound_support(
                            lexicon,
                            &prev_prev_e.text,
                            &prev_prev_e.code_key,
                            &prev_e.text,
                            prev_e.code_key.trim_matches('\''),
                        ),
                        Some(OverlapSubcompoundKind::LexiconCompound { .. })
                    ) {
                        // 方位词正式闭合了左侧重叠复合词（`[垃圾邮件箱]+里`），补齐 `箱` 在句中仅拿到的 4.20 与完整闭合的差额
                        // 及 `单字后缀+方位词` 相对同音 2 字词（如 `乡里/合理`）的冗余步长差，使其进入模型池而不强压真实 2 字词
                        bonus += if is_end { 4.70 } else { 2.80 };
                    }
                }
            }
        }
    } else if !has_common_exact_whole_word
        && !edge.is_fuzzy
        && edge.kind == EdgeKind::ChineseWord
        && edge.syllable_count == 2
        && edge.base_cost >= 12.0
        && !w.is_ascii()
        && direct_lex_bg == 0.0
        && edge.code_key.bytes().filter(|&b| b != b'\'').count() == edge.end.saturating_sub(edge.start)
    {
        // 融合式 2 字「容器/界面单字后缀 + 方位词」（如「蓝牙耳机 + 盒里」「垃圾邮件 + 箱里」「电脑散热 + 架上」）：
        // 与拆分式 `[3~4字词] + [后缀] + [方位词]` 对称，核验 `tail2(prev) + head_char` 为词库实录 3 字复合词后，
        // 校准低权重 2 字方位词（如 `盒里` 对比高频 `合理`）的代价落差，不写 `direct_evidence`，交由模型按语境裁决。
        let mut chars = w.chars();
        if let (Some(head_ch), Some(loc_ch), None) = (chars.next(), chars.next(), chars.next()) {
            if matches!(loc_ch, '里' | '中' | '内' | '外' | '上' | '下') {
                let head_str = &w[..head_ch.len_utf8()];
                if let Some((head_syl, _)) = edge.code_key.trim_matches('\'').split_once('\'') {
                    if let Some(prev_e) = state.edges.iter().rev().find(|e| !e.text.is_empty()) {
                        if !prev_e.is_fuzzy
                            && prev_e.kind == EdgeKind::ChineseWord
                            && (3..=4).contains(&prev_e.syllable_count)
                            && prev_e.code_key.bytes().filter(|&b| b != b'\'').count()
                                == prev_e.end.saturating_sub(prev_e.start)
                            && matches!(
                                overlapping_subcompound_support(
                                    lexicon,
                                    &prev_e.text,
                                    &prev_e.code_key,
                                    head_str,
                                    head_syl,
                                ),
                                Some(OverlapSubcompoundKind::LexiconCompound { .. })
                            )
                        {
                            bonus += if is_end { 3.40 } else { 2.00 };
                        }
                    }
                }
            }
        }
    }

    // 0a4. 封闭类时间限定词「近些 / 前些」句法约束 + 单字范围/体貌副词（仅/只/已/未/刚/先/仍/暂/均/却/另）修饰动词/3字VO短语校准：
    //      1) 1M 统计二元表实证「近些 / 前些」100% 仅修饰时间名词（年/天/日子/时候），后接非时间名词（如 `*近些报告`/`*近些代码`）施加句法违例罚分；
    //      2) 单字副词后接词库 3 字动宾短语（`V1 + O2`，如 `写报告`/`收现金`/`查余额`/`做参考`/`写代码`/`发消息`）时，
    //         零拷贝核验 `O2` 为高频 2 字词且 `V1+O2` 具实证动宾搭配，对平权增补词（`base_cost >= 13.5`，如 `写报告 16.59`）还原组合代价，
    //         并退还单字副词孤立税与轻量副词修饰支撑；
    //      3) 单字副词后接 2 字动词且存在直接语料二元搭配（`direct_lex_bg >= 1.0`，如 `仅+显示`/`仅+保留`/`仅+支持`/`仅+提供`）时，
    //         补齐单字副词退税与修饰支撑（与 `pair_colloc_bonus`、`mod.rs` 1.50 退税严格去重，零双重计分）。
    if !edge.is_fuzzy && !w.is_ascii() {
        if matches!(prev_word, "近些" | "前些") && direct_lex_bg == 0.0 {
            let is_temporal_noun = matches!(
                w,
                "年" | "天" | "日" | "日子" | "时候" | "时日" | "年来" | "日子里" | "天来"
                    | "时间" | "年头" | "月份" | "星期" | "礼拜" | "周" | "年月"
            ) || w.starts_with(['年', '天', '日', '时', '月', '周']);
            if !is_temporal_noun {
                bonus -= 3.20;
            }
        }
        if !has_common_exact_whole_word
            && edge.kind == EdgeKind::ChineseWord
            && edge.code_key.bytes().filter(|&b| b != b'\'').count()
                == edge.end.saturating_sub(edge.start)
        {
            if let Some(prev_e) = state.edges.iter().rev().find(|e| !e.text.is_empty()) {
                if !prev_e.is_fuzzy
                    && prev_e.kind == EdgeKind::ChineseChar
                    && prev_e.syllable_count == 1
                    && matches!(
                        prev_e.text.as_str(),
                        "仅" | "只" | "已" | "未" | "刚" | "先" | "仍" | "暂" | "均" | "却" | "另"
                    )
                {
                    if edge.syllable_count == 3 && w.chars().count() == 3 {
                        let mut ch_it = w.chars();
                        if let Some(v1_ch) = ch_it.next() {
                            let v1_len = v1_ch.len_utf8();
                            let v1 = &w[..v1_len];
                            let o2 = &w[v1_len..];
                            let trimmed = edge.code_key.trim_matches('\'');
                            if let Some((_, o2_code)) = trimmed.split_once('\'') {
                                if let Some((s1, s2)) = o2_code.split_once('\'') {
                                    let syl_trie = lexicon.syllable_trie();
                                    let o2_cost = syl_trie
                                        .advance_node(0, s1)
                                        .and_then(|n1| syl_trie.advance_node(n1, "'"))
                                        .and_then(|ns| syl_trie.advance_node(ns, s2))
                                        .and_then(|n2| {
                                            syl_trie.exact_entries(n2).into_iter().find_map(|id| {
                                                let e = lexicon.entry(id);
                                                (e.text() == o2).then(|| e.cost())
                                            })
                                        });
                                    if let Some(oc) = o2_cost.filter(|&c| c < 13.0) {
                                        let vo_bg = lexicon.bigram_bonus(v1, o2);
                                        let is_valid_vo = vo_bg >= 0.8
                                            || (is_separable_vo_verb_char(v1_ch) && oc < 11.5);
                                        if is_valid_vo {
                                            let flat_calib = if edge.base_cost >= 13.5 {
                                                let target = (oc + 3.4).clamp(10.5, 13.0);
                                                (edge.base_cost - target).clamp(0.0, 5.2)
                                            } else {
                                                0.0
                                            };
                                            let adv_support = if direct_lex_bg >= 1.2 { 1.60 } else { 3.10 };
                                            let excess = (adv_support - pair_colloc_bonus.max(0.0)).max(0.0);
                                            bonus += flat_calib + excess;
                                            if vo_bg >= 1.2 {
                                                direct_evidence += 1.80;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else if edge.syllable_count == 2
                        && w.chars().count() == 2
                        && direct_lex_bg >= 1.0
                    {
                        let adv_support = if direct_lex_bg >= 1.2 { 1.40 } else { 2.90 };
                        let excess = (adv_support - pair_colloc_bonus.max(0.0)).max(0.0);
                        bonus += excess;
                    }
                }
            }
        }
    }

    // 0a. 动宾离合词拆插（`V了/V过/V完/V个 + [可选数量/时量补语] + O` 或 `V + 数量/时量补语 + O`，
    //     如「交了+税」「请了+三天+假」「请+一个+假」「休两天+假」「开了+一下午+会」「洗了+个+澡」「睡了+一+觉」）
    //     与句末双「了」构式（`V了O了`，如「交了税了」）
    if !has_common_exact_whole_word {
        let state_vo_bonus = |st_edges: &[Rc<LatticeEdge>], target: &LatticeEdge| -> f32 {
            let mut rev = st_edges.iter().rev().map(Rc::as_ref).filter(|e| !e.text.is_empty());
            let Some(last_e) = rev.next() else {
                return 0.0;
            };
            let direct = separable_vo_bonus_from_code(lexicon, &last_e.text, &last_e.code_key, target);
            if direct > 0.0 {
                return direct;
            }
            if matches!(last_e.text.as_str(), "了" | "过" | "完" | "着") {
                if let Some(v_e) = rev.next() {
                    if v_e.text.chars().count() == 1
                        && v_e.text.chars().next().is_some_and(is_separable_vo_verb_char)
                    {
                        let combined_word = format!("{}{}", v_e.text, last_e.text);
                        let combined_code = format!("{}'{}", v_e.code_key, last_e.code_key);
                        let b = separable_vo_bonus_from_code(
                            lexicon,
                            &combined_word,
                            &combined_code,
                            target,
                        );
                        if b > 0.0 {
                            let v_refund = if !v_e.is_fuzzy && paid_isolated_char_tax(v_e) {
                                1.50
                            } else {
                                0.0
                            };
                            return b + v_refund;
                        }
                    }
                }
            } else {
                let match_verb_after_mod =
                    |rev_after: &mut dyn Iterator<Item = &LatticeEdge>, scale: f32| -> f32 {
                        let Some(prev_e) = rev_after.next() else {
                            return 0.0;
                        };
                        let b = separable_vo_bonus_from_code(
                            lexicon,
                            &prev_e.text,
                            &prev_e.code_key,
                            target,
                        );
                        if b > 0.0 {
                            return b * scale;
                        }
                        if matches!(prev_e.text.as_str(), "了" | "过" | "完" | "着") {
                            if let Some(v_e) = rev_after.next() {
                                if v_e.text.chars().count() == 1
                                    && v_e.text.chars().next().is_some_and(is_separable_vo_verb_char)
                                {
                                    let combined_word = format!("{}{}", v_e.text, prev_e.text);
                                    let combined_code =
                                        format!("{}'{}", v_e.code_key, prev_e.code_key);
                                    let b2 = separable_vo_bonus_from_code(
                                        lexicon,
                                        &combined_word,
                                        &combined_code,
                                        target,
                                    );
                                    if b2 > 0.0 {
                                        return b2 * scale;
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
                                    let v_refund = if paid_isolated_char_tax(prev_e) {
                                        1.50
                                    } else {
                                        0.0
                                    };
                                    return b3 + v_refund;
                                }
                            }
                        }
                        0.0
                    };
                if is_vo_intervening_mod(&last_e.text) {
                    // 允许动宾离合词中间插入 1 个数量/时量修饰语（如「请了+三天+假」「请+一个+假」「休+两天+假」「洗了+个+澡」）
                    return match_verb_after_mod(&mut rev, 0.85);
                } else if is_vo_duration_unit_candidate(&last_e.text) {
                    // 允许动宾离合词中间插入语法配对的 2 段「数词/半(+个) + 时量单位」（如「游了+半+小时+泳」「请了+一个+月+假」）
                    if let Some(quant_e) = rev.next() {
                        if !quant_e.is_fuzzy && is_vo_duration_pair(&quant_e.text, &last_e.text) {
                            return match_verb_after_mod(&mut rev, 1.0);
                        }
                    }
                }
            }
            0.0
        };

        let vo_b = state_vo_bonus(&state.edges, edge);
        if vo_b > 0.0 {
            bonus += vo_b;
            // 词库实证动宾离合搭配（如 `游了+半小时+泳 ← 游泳`、`请+三天+假 ← 请假`、`交了+税 ← 交税`、`坐+哪趟+车 ← 坐车`）同步汇入直接证据通道
            direct_evidence += vo_b.min(2.20);
        } else if w == "了" && is_end && !edge.is_fuzzy {
            if let Some(o_pos) = state.edges.iter().rposition(|e| !e.text.is_empty()) {
                let o_edge = &state.edges[o_pos];
                if state_vo_bonus(&state.edges[..o_pos], o_edge) > 0.0 {
                    bonus += 2.65;
                }
            }
        } else if !edge.is_fuzzy
            && edge.kind == EdgeKind::ChineseWord
            && !w.is_ascii()
            && (2..=3).contains(&edge.syllable_count)
            && !is_non_nominal_function_or_modal_word(w)
            && !is_chinese_numeral_word(w)
            && !is_strict_unit_word(w)
            && edge.code_key.bytes().filter(|&b| b != b'\'').count()
                == edge.end.saturating_sub(edge.start)
        {
            // 0a3. 词库实证口语动宾轻插量词构式「V + 个 + 多字名词宾语」（如「见+个+朋友」「起个+新名字」「拿个+快递」）：
            //      仅对非数词/非指示词前缀的动词 `V` 核验词库 Bigram `(V, N)` / `(V, N尾2字)` 或高频动宾词 `V + N首字/尾字`，
            //      退还拆段孤立单字税或补平对「七个/那个」数词量词加成的标尺差，零硬编码词表。
            let mut rev_ne = state.edges.iter().rev().filter(|e| !e.text.is_empty());
            if let Some(last_e) = rev_ne.next() {
                let verb_ge: Option<(&str, &str, bool)> = if !last_e.is_fuzzy
                    && last_e.text == "个"
                {
                    rev_ne.next().and_then(|v_e| {
                        (!v_e.is_fuzzy
                            && v_e.kind == EdgeKind::ChineseChar
                            && v_e.syllable_count == 1
                            && paid_isolated_char_tax(v_e)
                            && !v_e.text.chars().next().is_some_and(|c| {
                                crate::lattice::is_pure_numeral_char(c)
                                    || matches!(
                                        c,
                                        '这' | '那' | '哪' | '每' | '各' | '某' | '几' | '上'
                                            | '下' | '前' | '后' | '同' | '单' | '首' | '另' | '好'
                                    )
                            }))
                        .then_some((v_e.text.as_str(), v_e.code_key.trim_matches('\''), true))
                    })
                } else if !last_e.is_fuzzy
                    && last_e.kind == EdgeKind::ChineseWord
                    && last_e.syllable_count == 2
                    && last_e.text.chars().count() == 2
                    && last_e.text.ends_with('个')
                {
                    let v_str = &last_e.text[..last_e.text.len() - '个'.len_utf8()];
                    let v_ok = v_str.chars().next().is_some_and(|c| {
                        !crate::lattice::is_pure_numeral_char(c)
                            && !matches!(
                                c,
                                '这' | '那' | '哪' | '每' | '各' | '某' | '几' | '上' | '下'
                                    | '前' | '后' | '同' | '单' | '首' | '另' | '好' | '大' | '小'
                                    | '高' | '矮' | '挨' | '逐' | '真'
                            )
                    });
                    v_ok.then(|| {
                        let v_syl = last_e
                            .code_key
                            .trim_matches('\'')
                            .split_once('\'')
                            .map(|(s, _)| s)
                            .unwrap_or("");
                        (v_str, v_syl, false)
                    })
                } else {
                    None
                };
                if let Some((v_str, v_syl, is_split_v_ge)) = verb_ge {
                    let tail2 = w
                        .char_indices()
                        .rev()
                        .nth(1)
                        .map(|(idx, _)| &w[idx..])
                        .unwrap_or(w);
                    let direct_vo_bg = lexicon
                        .bigram_bonus(v_str, w)
                        .max(if tail2 != w {
                            lexicon.bigram_bonus(v_str, tail2)
                        } else {
                            0.0
                        });
                    let lex_vo_attested = if direct_vo_bg >= 0.80 {
                        true
                    } else if !v_syl.is_empty() {
                        // 核验 `V + 尾2字首字`（如 `起 + 名` ← `起名`、`见 + 面`）是否收录为词库高频双字词
                        let target_ch = tail2.chars().next();
                        let target_syl = if tail2 != w {
                            edge.code_key
                                .trim_matches('\'')
                                .split('\'')
                                .nth(1)
                                .unwrap_or("")
                        } else {
                            edge.code_key
                                .trim_matches('\'')
                                .split('\'')
                                .next()
                                .unwrap_or("")
                        };
                        if let (Some(tc), false) = (target_ch, target_syl.is_empty()) {
                            let syl_trie = lexicon.syllable_trie();
                            let want_len = v_str.len() + tc.len_utf8();
                            syl_trie
                                .advance_node(0, v_syl)
                                .and_then(|n1| syl_trie.advance_node(n1, "'"))
                                .and_then(|n2| syl_trie.advance_node(n2, target_syl))
                                .is_some_and(|n3| {
                                    syl_trie.exact_entries(n3).iter().any(|id| {
                                        let e = lexicon.entry(id);
                                        let et = e.text();
                                        et.len() == want_len
                                            && et.starts_with(v_str)
                                            && et.ends_with(tc)
                                            && e.cost() < 12.2
                                    })
                                })
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if lex_vo_attested {
                        bonus += if is_split_v_ge { 3.60 } else { 2.40 };
                        direct_evidence += 1.45;
                    }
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
    //     不硬编码名词或动词表，直接查 `lexicon` 中 `V + 前词中心语素` 是否为真实高频双字动宾词。
    //     只看拼起来是不是一个词还不够：「好深+出了」会撞上「出好」、「耗神+出了」会撞上「出神」，都不是动宾。
    //     所以那个语素还得能作宾语（[`is_separable_vo_object_char`]），或者语料里真有「动词 + 前词」这个搭配（如「交+房租」「还+房贷」）。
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
                // 优先核验中心尾字（偏正复合词如 贷[款]、快递[费]、车[票]、房[租]）；
                // 仅对 2 字词次查首字（如 [账]单 -> 付账），严禁对 3~4 字偏正复合词拿修饰语首字错配（如 `[用]户反馈+取` 误撞 `取用`）
                let tail_probe = (p_chars[p_chars.len() - 1], p_syls[p_syls.len() - 1], true);
                let head_probe = (p_chars.len() == 2).then(|| (p_chars[0], p_syls[0], false));
                for (o_char, o_syl, is_tail) in std::iter::once(tail_probe).chain(head_probe) {
                    if o_char == v_char
                        || matches!(
                            o_char,
                            '的' | '了' | '着' | '过' | '得' | '地' | '吗' | '呢' | '吧' | '啊' | '呀' | '啦' | '人' | '子' | '儿' | '头' | '们'
                        )
                    {
                        continue;
                    }
                    let limit = if is_tail { 13.8 } else { 12.6 };
                    let vo_key = format!("{v_syl}'{o_syl}");
                    let vo_text = format!("{v_char}{o_char}");
                    for id in lexicon.syllable_trie().exact_lookup(&vo_key) {
                        let entry = lexicon.entry(id);
                        if entry.text() == vo_text {
                            let c = entry.cost();
                            let takes_object = || {
                                is_separable_vo_object_char(o_char)
                                    || lexicon.bigram_bonus(v_char.encode_utf8(&mut [0u8; 4]), &prev_e.text) > 0.0
                            };
                            if c < limit && c < best_vo_cost && takes_object() {
                                best_vo_cost = c;
                            }
                            break;
                        }
                    }
                }
                if best_vo_cost.is_finite() {
                    // 统一给予温和的话题前置动宾补偿（不按 VO 静态词频拉大「借款(名词高词频)」与「结款(动词)」的差距）
                    bonus += 2.35;
                    direct_evidence += 1.60;
                }
            }
        }
    }

    // 0c2. 词库驱动的汉语正序动宾中心语素泛化（`0c` 的正序镜像：`V + [X + H]`，如「补+快递费」「付+快递费」
    //      「交/缴+快递费」「退+快递费」「免+快递费」「扣+快递费」「欠+物业费」「省+运费」「垫+快递费」「补+房租」「补+身份证」）
    //      与否定副词「不 / *不」（排除话语标记「要不」）不得直接修饰纯名词性费用/票证卡复合词的句法约束。
    if !has_common_exact_whole_word
        && !edge.is_fuzzy
        && edge.kind == EdgeKind::ChineseWord
        && !w.is_ascii()
    {
        if let Some(prev_e) = state.edges.iter().rev().find(|e| !e.text.is_empty()) {
            if !prev_e.is_fuzzy && direct_lex_bg == 0.0 {
                let is_neg_tail = prev_e.text == "不"
                    || (prev_e.text.ends_with('不')
                        && !(prev_e.text == "要不" && prev_e.start == 0));
                if is_neg_tail {
                    if pure_billing_or_doc_noun_head(w).is_some() {
                        // 撤销否定副词「不」在纯名词前不成立的虚词步长折扣并施加句法违例罚分；
                        // 若前词是已融合的 2~3 字否定短语（如 `不要不`、`绝不`、`从不`），需一并抵消其多字词长折扣，避免压死 `不要+补+快递费`
                        bonus -= if prev_e.text.chars().count() >= 2 {
                            6.50
                        } else {
                            2.15
                        };
                    }
                } else if prev_e.kind == EdgeKind::ChineseChar
                    && prev_e.syllable_count == 1
                    && prev_e.text.chars().count() == 1
                {
                    if let Some(v_char) = prev_e.text.chars().next() {
                        let v_syl = prev_e.code_key.trim_matches('\'');
                        let cond_opt = *edge_0c2_cache
                            .entry((prev_e.text.as_str(), v_syl))
                            .or_insert_with(|| {
                                head_morpheme_vo_support(lexicon, v_char, v_syl, w, &edge.code_key)
                            });
                        if let Some(cond_v_cost) = cond_opt {
                            let pmi_lift = (prev_e.base_cost - cond_v_cost).clamp(1.60, 4.65);
                            let step_refund = if paid_isolated_char_tax(prev_e) {
                                (1.50 - pair_colloc_bonus.max(0.0)).max(0.0)
                            } else {
                                0.0
                            };
                            bonus += pmi_lift + step_refund;
                            // 词库实证中心语素动宾（如 `补+快递费 ← 补费`、`欠+物业费 ← 欠费`）汇入直接证据通道，防止被模型翻成「不快地飞」
                            direct_evidence += (pmi_lift * 0.80).clamp(1.50, 2.65);
                        }
                    }
                }
            }
        }
    }

    // 0c3. 数据驱动的「连词/体副词 + 2字动作动词 + 动结补语（好/完/好了/完了）」构式校准（零硬编码动词表）：
    //      1) `并/刚/先/快/已/已经/刚刚/终于/总算/还没 + 动作动词`：利用百万级 Bigram 分布判定动作动词并给予统一搭配支撑（扣除已有 Bigram/词对奖分防双重计分）；
    //         单字 `先/刚/已` 仅在后接统计验证动作动词时退还 1.50 孤立单字步长差，避免全局虚词折扣误伤 `西安/一下班/我编译以后`；
    //      2) `非离合动作动词 + 好/完/好了/完了`（如 `编译+好`/`配置+好`/`修复+好`/`安装+好`/`整理+好`）：补全汉语动结式结果补语，
    //         通过词库拆开 Bigram（`吃完+饭`/`睡好+觉`/`开完+会`）自动排除离合动宾，避免 `吃饭晚了/睡觉晚了` 被误拉向 `完了`；
    //      3) `1 + 2 + 1/2` 完整动结短语框架（如 `并+编译+好`、`刚+编译+好`、`并+修复+好`、`并+整理+好`、`并+部署+好`）
    //         退还相对偶然双双切分（如 `*病变+一号`、`*病症+利好`、`*病休+符号`、`*并不+书号`）多背负的切分结构税。
    if !has_common_exact_whole_word && !edge.is_fuzzy && !w.is_ascii() {
        let mut rev_ne = state.edges.iter().rev().filter(|e| !e.text.is_empty());
        let prev_e_opt = rev_ne.next();
        let prev2_e_opt = rev_ne.next();
        if let Some(prev_e) = prev_e_opt {
            if !prev_e.is_fuzzy {
                // (1) 并列连词「并」与体副词「刚/先/快/已/已经/刚刚/终于/总算/还没」+ 2 字统计验证动作动词（单一真相源，消除原 `0c3` 与 `3.` 重复叠加）：
                //     - 「并 + 动作动词」补齐至目标 3.15；
                //     - 体副词 + 已在 `word_pair_collocation_bonus` 获 3.15 的常见终结动作动词不再额外叠分，
                //       仅对词库统计验证动作动词（或强直接二元搭配 `>= 0.85`）统一补足至 2.25，防止 `已极其` 等副词+副词组合误获动作奖分。
                if edge.kind == EdgeKind::ChineseWord
                    && edge.syllable_count == 2
                    && !is_chinese_numeral_word(w)
                    && !is_strict_unit_word(w)
                {
                    if prev_e.text == "并" && is_attested_action_verb(lexicon, w) {
                        let already = direct_lex_bg + pair_colloc_bonus.max(0.0);
                        let target = 3.15f32;
                        if target > already {
                            bonus += target - already;
                        }
                        // 词库统计实证的动作动词搭配（如「并+编译/修复/整理」）汇入直接证据通道，扣除已有直接二元分防重复计分。
                        direct_evidence += (PREVERB_ACTION_EVIDENCE - direct_lex_bg.max(0.0)).max(0.0);
                    } else if is_aspectual_preverb_adverb(&prev_e.text)
                        && (is_attested_action_verb(lexicon, w) || direct_lex_bg >= 0.85)
                    {
                        let already = pair_colloc_bonus.max(0.0);
                        let target = 2.25f32;
                        if target > already {
                            bonus += target - already;
                        }
                        // 仅对词库统计实证的动作动词（如「先+编译」「已+修复」「刚+打包」）汇入直接证据通道，
                        // 在中性上文下防止 0.5B 模型仅凭微小词频噪声翻成非动作词（如「还是先变异」），
                        // 同时保持强语境可覆盖（如「病毒|还是先变异」）。
                        if is_attested_action_verb(lexicon, w) {
                            direct_evidence += (PREVERB_ACTION_EVIDENCE - direct_lex_bg.max(0.0)).max(0.0);
                        }
                    }
                }
                // (2) 2 字统计验证非离合动作动词（或带体副词/否定/介词前缀的 3~4 字动词）+ 结果补语「好 / 完 / 好了 / 完了」
                let is_res_hao = (edge.kind == EdgeKind::ChineseChar && w == "好")
                    || (edge.kind == EdgeKind::ChineseWord && w == "好了");
                let is_res_wan = (edge.kind == EdgeKind::ChineseChar && w == "完")
                    || (edge.kind == EdgeKind::ChineseWord && w == "完了");
                if is_res_hao || is_res_wan {
                    let stripped_stem = if prev_e.text.chars().count() >= 3 {
                        ["刚刚", "已经", "终于", "总算", "还没", "并", "刚", "先", "快", "已", "没", "不", "在"]
                            .iter()
                            .find_map(|p| prev_e.text.strip_prefix(p))
                    } else {
                        None
                    };
                    let verb_stem = stripped_stem.unwrap_or(prev_e.text.as_str());
                    let has_single_preverb_frame = prev_e.kind == EdgeKind::ChineseWord
                        && prev_e.syllable_count == 2
                        && prev2_e_opt.is_some_and(|p2| {
                            !p2.is_fuzzy
                                && p2.kind == EdgeKind::ChineseChar
                                && is_preverb_conj_or_aspect_char(&p2.text)
                        });
                    let stripped_telic = stripped_stem.is_some_and(is_telic_action_verb);
                    let preceded_by_aspect_adv = stripped_telic
                        || prev2_e_opt
                            .is_some_and(|p2| is_aspectual_preverb_adverb(&p2.text));
                    let prev_verb_ok = if is_res_hao {
                        is_attested_action_verb(lexicon, verb_stem)
                            && !is_separable_vo(lexicon, verb_stem)
                    } else {
                        lexicon.bigram_bonus(verb_stem, "晚") < 0.85
                            && !is_separable_vo(lexicon, verb_stem)
                            && (is_telic_resultative_verb(lexicon, verb_stem)
                                || ((has_single_preverb_frame || stripped_stem.is_some())
                                    && is_attested_action_verb(lexicon, verb_stem)))
                    };
                    if prev_verb_ok {
                        let already = direct_lex_bg + pair_colloc_bonus.max(0.0);
                        let target = if is_res_wan { 3.35f32 } else { 3.10f32 };
                        if target > already {
                            bonus += target - already;
                        }
                        // (3) 多段动结短语步长结构税退还（互斥分支，杜绝单字框架与双字体副词框架重复叠加）：
                        //     - `1 + 2 + 1/2` 单字连词/体副词框架（如 `并+编译+好`、`并+编译+完`、`刚+收拾+完`、`先+整理+完`）：
                        //       退还 4.20 结构税；单字「完」不享虚词步长折扣（3.25 vs 「好」的 1.75）且单字基础代价更高，
                        //       额外补还 2.95 标尺差；对已移出全局虚词表的 `先/刚/已` 补还 1.50 孤立单字步长差；
                        //     - 其余 `V + 完`（双字体副词 `已经/刚刚/还没 + V + 完` 或无前缀 `收拾+完`）：
                        //       按是否有体副词前导补齐 3.65 / 2.95 相对预组三字词（处理完/下载完）的步长落差。
                        if has_single_preverb_frame {
                            bonus += 4.20;
                            if w == "完" {
                                bonus += 2.95;
                            }
                            if prev2_e_opt.is_some_and(|p2| {
                                matches!(p2.text.as_str(), "先" | "刚" | "已")
                            }) {
                                bonus += 1.50;
                            }
                        } else if w == "完" {
                            if is_telic_action_verb(&prev_e.text) || stripped_telic {
                                bonus += if preceded_by_aspect_adv { 3.65 } else { 2.95 };
                            } else if prev_e.text.chars().count() == 2
                                && preceded_by_aspect_adv
                                && !is_place_or_play_prefix(&prev_e.text)
                                && !is_chinese_numeral_word(&prev_e.text)
                                && !is_classifier_phrase(&prev_e.text)
                                && !matches!(prev_e.text.as_str(), "刚正" | "现正")
                            {
                                bonus += 4.35;
                            }
                        }
                    } else if w == "完"
                        && prev_e.text.chars().count() == 2
                        && !prev_e.text.is_ascii()
                        && preceded_by_aspect_adv
                        && lexicon.bigram_bonus(verb_stem, "晚") < 0.85
                        && !is_separable_vo(lexicon, verb_stem)
                        && !is_place_or_play_prefix(&prev_e.text)
                        && !is_chinese_numeral_word(&prev_e.text)
                        && !is_classifier_phrase(&prev_e.text)
                        && !matches!(prev_e.text.as_str(), "刚正" | "现正")
                    {
                        bonus += 4.35;
                    } else if w == "完了"
                        && direct_lex_bg == 0.0
                        && is_separable_vo(lexicon, verb_stem)
                    {
                        // 离合动宾（吃饭/睡觉/洗澡/开会）的完结补语应拆插在中间（吃完饭了/睡完觉了），
                        // 绝不在尾部直拼 `*吃饭完了` / `*睡觉完了`，抑制其凭低代价压过合法的「吃饭晚了 / 睡觉晚了」。
                        bonus -= 1.80;
                    }
                } else if w == "了" {
                    // 离合/时间动词 + 晚 + 了（兼容预组 3 字「吃饭晚+了」与拆段「吃饭+晚+了」），
                    // 同步汇入直接证据，避免端侧模型因「完了」先验翻回不合语法的 `*吃饭完了` / `*都吃饭完了`。
                    let wan_stem = if prev_e.kind == EdgeKind::ChineseWord
                        && prev_e.text.chars().count() == 3
                    {
                        prev_e.text.strip_suffix('晚')
                    } else if prev_e.text == "晚" {
                        prev2_e_opt
                            .filter(|p2| !p2.is_fuzzy && p2.text.chars().count() == 2)
                            .map(|p2| p2.text.as_str())
                    } else {
                        None
                    };
                    if let Some(stem) = wan_stem {
                        if is_separable_vo(lexicon, stem) || lexicon.bigram_bonus(stem, "晚") >= 0.85 {
                            direct_evidence += 1.45;
                        }
                    }
                } else if w == "晚了"
                    && prev_e.kind == EdgeKind::ChineseWord
                    && prev_e.text.chars().count() == 2
                {
                    // 未预组 3 字 `*晚` 的离合/时间动词 + 「晚了」（如「开会+晚了」「洗澡+晚了」「下班+晚了」）同样汇入直接证据
                    let stem = prev_e.text.as_str();
                    if is_separable_vo(lexicon, stem) || lexicon.bigram_bonus(stem, "晚") >= 0.85 {
                        direct_evidence += 1.45;
                    }
                }
            }
        }
    }

    // 0c4. 句中改期构式前移至 Beam 转移期：
    //      1) `[可改期主语] + (副词) + 改/改到/... + [日程时间词/时间/日期]`（以及重括切分 `改下/改这/改本 + 周/月/...`）：
    //         在到达时间词时即刻退还单字「改」与拆段副词的结构税（与 `clause_end_support` 严格去重，零双重计分），
    //         避免九宫格中途被「还(hai)/海峡/海狗/该州」挤死，并天然覆盖「快递改明天送了」「周一改周二了」「快递又改时间了」。
    //      2) `怎么/咋/如何/怎样 + 改 + [词库实证修改/更改对象名词]`（如「快递怎么改地址」「咋改地址」）：
    //         零硬编码名词表，直接以 `bg("修改", w)` / `bg("更改", w)` 校验合法修改对象。
    if !has_common_exact_whole_word
        && !edge.is_fuzzy
        && !w.is_ascii()
        && edge.kind != EdgeKind::AbbrevPinyin
        && edge.pronunciation_hint.is_none()
        && edge.code_key.bytes().filter(|&b| b != b'\'').count() == edge.end.saturating_sub(edge.start)
    {
        let mut rev_ne = state.edges.iter().rev().filter(|e| !e.text.is_empty());
        if let Some(prev_e) = rev_ne.next() {
            let prev_exact_full = !prev_e.is_fuzzy
                && prev_e.kind != EdgeKind::AbbrevPinyin
                && prev_e.pronunciation_hint.is_none()
                && prev_e.code_key.bytes().filter(|&b| b != b'\'').count()
                    == prev_e.end.saturating_sub(prev_e.start);
            if prev_exact_full {
                let verb = prev_e.text.as_str();
                let is_rebracketed_change = verb
                    .strip_prefix('改')
                    .is_some_and(|carry| is_split_schedule_time(carry, w));
                let is_fused_change = matches!(verb, "改到" | "改成" | "换到" | "推到" | "定在" | "挪到")
                    || verb.strip_suffix('改').is_some_and(is_change_adverb);
                let matches_time = is_reschedule_target(w) && (verb == "改" || is_fused_change);
                if matches_time || is_rebracketed_change {
                    let before_verb = rev_ne.next().map(|e| e.text.as_str());
                    let (split_adv, subj) = if (verb == "改" || is_rebracketed_change)
                        && before_verb.is_some_and(is_change_adverb)
                    {
                        let s = rev_ne
                            .next()
                            .map(|e| e.text.as_str())
                            .or_else(|| (!active_context.is_empty()).then_some(active_context));
                        (true, s)
                    } else {
                        let s = before_verb
                            .or_else(|| (!active_context.is_empty()).then_some(active_context));
                        (false, s)
                    };
                    if let Some(subject) = subj {
                        if is_reschedulable_pair(subject, w) {
                            let relief = if is_rebracketed_change {
                                if split_adv {
                                    5.80
                                } else if w.chars().count() == 1 {
                                    4.35
                                } else {
                                    2.40
                                }
                            } else if verb == "改" {
                                if split_adv { 7.50 } else { 4.35 }
                            } else {
                                2.85
                            };
                            bonus += relief;
                        }
                    }
                } else if edge.kind == EdgeKind::ChineseWord && edge.syllable_count == 2 {
                    let is_split_how_gai = verb == "改"
                        && rev_ne
                            .next()
                            .map(|e| e.text.as_str())
                            .or_else(|| (!active_context.is_empty()).then_some(active_context))
                            .is_some_and(ends_with_how);
                    let is_fused_how_gai = verb.strip_suffix('改').is_some_and(ends_with_how);
                    if (is_split_how_gai || is_fused_how_gai)
                        && (lexicon.bigram_bonus("修改", w) >= 0.80
                            || lexicon.bigram_bonus("更改", w) >= 0.80)
                    {
                        bonus += if is_split_how_gai { 2.60 } else { 1.80 };
                        direct_evidence += 1.45;
                    }
                }

                // 0c5. 口语疑问词「咋」+ 动作动词（Beam 转移期退还单字孤立税并复用同义词「怎么」的百万级 Bigram 统计）：
                //      彻底消除九宫格下同键 `92` 的「呀/压/鸭/哑/娃」凭 1.75 虚词步长与跨界词提前淘汰「咋+动词」；
                //      严格要求「咋」位于句首或主语/指代/副词后，且后词经「怎么」Bigram 或动作动词统计实证，不误伤「杂技/杂志」。
                if verb == "咋" && prev_e.code_key == "za" {
                    let prev2_e = rev_ne.next();
                    let valid_how_pos = prev_e.start == 0
                        || prev2_e.is_some_and(|p2| {
                            !p2.is_fuzzy
                                && (p2.text.chars().count() >= 2
                                    || matches!(
                                        p2.text.as_str(),
                                        "这" | "那" | "我" | "你" | "他" | "她" | "它" | "谁"
                                            | "就" | "都" | "也" | "又" | "还"
                                    ))
                        });
                    if valid_how_pos {
                        let zenme_bg = lexicon.bigram_bonus("怎么", w);
                        let is_pred_after_za = zenme_bg >= 0.65
                            || is_attested_action_verb(lexicon, w)
                            || lexicon.bigram_bonus(w, "了") >= 0.65;
                        if edge.end == n && edge.syllable_count == 2 && is_parcel_question("咋", w) {
                            bonus += 1.50 + 2.10;
                        } else if edge.kind == EdgeKind::ChineseWord
                            && edge.syllable_count == 2
                            && is_pred_after_za
                        {
                            let transfer = (zenme_bg - direct_lex_bg).clamp(0.0, 1.50);
                            bonus += 1.50 + transfer;
                        } else if edge.kind == EdgeKind::ChineseChar
                            && edge.syllable_count == 1
                            && zenme_bg >= 0.85
                        {
                            let transfer = (zenme_bg - direct_lex_bg).clamp(0.0, 1.50);
                            bonus += 1.50 + transfer;
                        }
                    }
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

            let check_ba_pred = w == "真"
                || (edge.is_fuzzy && w.starts_with('真'))
                || (!edge.is_fuzzy && edge.end < n && matches!(w, "正" | "整" | "搞" | "弄"));
            if check_ba_pred {
                let prev_is_fused_ba_np = !prev_e.is_fuzzy
                    && prev_e.kind == EdgeKind::ChineseWord
                    && is_fused_ba_object_np(&prev_e.text);
                let prev_is_split_ba_np = !prev_is_fused_ba_np
                    && !prev_e.is_fuzzy
                    && !prev_e.text.is_ascii()
                    && !prev_e.text.ends_with(['了', '着', '过', '完', '的'])
                    && !prev_is_num_meas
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
            }

            if !edge.is_fuzzy
                && prev_e.text == "整"
                && !prev_e.is_fuzzy
                && prev_e.code_key == "zheng"
                && !w.is_ascii()
                && edge.code_key.bytes().filter(|&b| b != b'\'').count()
                    == edge.end.saturating_sub(edge.start)
                && direct_lex_bg == 0.0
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
        if prev_is_numeral && edge_is_multi_unit {
            bonus += if edge.is_fuzzy { 3.20 } else { 4.00 };
        } else if n >= 6 && !edge.is_fuzzy && prev_is_num_meas {
            if edge.kind == EdgeKind::ChineseWord
                && edge.syllable_count >= 2
                && !is_non_nominal_function_or_modal_word(w)
            {
                bonus += 2.15;
            } else if w == "地" && prev_word.ends_with(['亩', '块', '片', '寸', '分']) {
                bonus += 3.35;
            }
        } else if n >= 7 && !edge.is_fuzzy {
            if (prev_is_numeral || prev_word == "几") && edge_is_single_meas {
                bonus += if prev_word == "几" { 3.15 } else { 1.65 };
            } else if prev_is_single_meas
                && state
                    .edges
                    .iter()
                    .rev()
                    .filter(|e| !e.text.is_empty())
                    .nth(1)
                    .is_some_and(|e| is_chinese_numeral_word(&e.text))
                && ((edge.kind == EdgeKind::ChineseWord
                    && !is_non_nominal_function_or_modal_word(w))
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
            // 若前段为简拼展开且句尾仅为单字节零声母「啊」（如 `fcka -> f'c'k[妇产科] + a[啊]`、`tbka -> t'b'k[太不可] + a[啊]`），
            // 不再额外给句末语气助词加分，避免简拼窃取尾音节声母而压过正常「简拼 + 全拼」（`非常+卡`/`特别+卡`）。
            let abbrev_steals_to_bare_a = w == "啊"
                && edge.end.saturating_sub(edge.start) == 1
                && state
                    .edges
                    .iter()
                    .rev()
                    .find(|e| !e.text.is_empty())
                    .is_some_and(|e| e.kind == EdgeKind::AbbrevPinyin);
            if !abbrev_steals_to_bare_a {
                if prev_word.chars().count() >= 2 {
                    bonus += 1.45;
                } else if !prev_word.is_empty() {
                    bonus += 0.95;
                }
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
        && is_ov_echo_content_verb(w)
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
            // 处所方位词后句末孤立「把」（如 `*文件夹里把`、`*花园里把`、`*合同里把`）绝不成句，加大句末惩罚防止进池被模型误选
            bonus -= if prev_word.ends_with(['里', '中', '内', '上', '下']) {
                4.20
            } else {
                1.65
            };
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
    let is_zai_verb_phrase = w.starts_with('在')
        && w.chars().count() >= 2
        && !is_lexical_zai_word
        && w != "你在"
        && w != "我在"
        && !w.strip_prefix('在').is_some_and(|rest| {
            is_zai_locative_target(rest) || is_zai_progressive_activity(rest)
        });

    if w == "再" {
        if matches!(
            prev_word,
            "现在" | "先" | "稍后" | "以后" | "回头" | "明天" | "下次" | "改天" | "等会"
                | "一会儿" | "之后" | "后来" | "然后" | "接着" | "不妨" | "不如" | "还要"
                | "还得" | "需要" | "可以" | "应该" | "决定" | "准备" | "重新" | "继续"
        ) || is_future_schedule_time(prev_word)
            || state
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
            // 抑制「现在 + 在」「现在 + 在研究」这类叠字进行体粘连（但豁免「在开会/在上班/在吃饭/在睡觉/在家里/在路上」）
            bonus -= if is_zai_verb_phrase { 2.65 } else { 0.95 };
        } else if is_zai_verb_phrase && is_future_schedule_time(prev_word) {
            // 明确将来时间词（下周/明天/后天/下个月/明年）后不能接进行体融合块「在+非处所动词」（如 `*下周在讨论`），
            // 处所「在公司/在家里」与高频活动「在开会」已由 `is_zai_verb_phrase` 豁免。
            bonus -= 2.20;
        }
    }

    if prev_word == "在" || prev_word == "你在" || prev_word == "我在" {
        if is_zai_locative_target(w) || is_zai_progressive_activity(w) {
            bonus += 1.45;
            // 若前两步为「现在 + 在」（为防「现在在研究一下」预扣 -0.95，而「现在 + 再」获 +1.45），
            // 当后词证实为处所或高频进行体活动（如「现在在睡觉/公司/学校/医院/休息/学习」）时，退还叠字惩罚并追平标尺。
            if prev_word == "在"
                && state
                    .edges
                    .iter()
                    .rev()
                    .filter(|e| !e.text.is_empty())
                    .nth(1)
                    .is_some_and(|p2| p2.text.ends_with('在'))
            {
                bonus += 4.35;
            }
        }
    } else if prev_word == "再" || prev_word == "你再" || prev_word == "我再" {
        let is_action_verb = matches!(
            w,
            "研究" | "优化" | "排查" | "检查" | "测试" | "修改" | "确认" | "考虑" | "讨论"
                | "分析" | "处理" | "解决" | "尝试" | "核对" | "完善" | "调整" | "沟通"
                | "联系" | "发" | "看" | "试" | "想" | "说" | "问" | "找" | "改" | "加"
                | "买" | "做" | "来" | "去"
        );
        if is_action_verb
            || (edge.kind == EdgeKind::ChineseWord
                && (state.edges.len() >= 2 || prev_word != "再")
                && !is_zai_locative_target(w)
                && !is_zai_progressive_activity(w))
        {
            bonus += 1.35;
        }
    }

    // 尝试/反复动量补语（一下/一遍/一次/一会儿/一点/一番/一趟/看看/试试/说说/想想）在现代汉语中与「再」强呼应，与进行体「在」语法互斥；
    // 豁免处所介词短语「在 + 处所词 + V + 一下」（如「我在家里休息一下」「在群里问一下」「你在手机上查一下」）。
    if matches!(
        w,
        "一下" | "一遍" | "一次" | "一会儿" | "一点" | "一番" | "一趟" | "看看" | "试试" | "说说" | "想想"
    ) {
        let recent: Vec<&str> = state
            .edges
            .iter()
            .rev()
            .filter(|e| !e.text.is_empty())
            .take(5)
            .map(|e| e.text.as_str())
            .collect();
        // `recent` 为倒序，索引 `rev_idx` 之后紧跟的第 1、2 个词分别在 `rev_idx - 1` 与 `rev_idx - 2`
        let followed_by_loc = |rev_idx: usize| -> bool {
            if rev_idx == 0 {
                return false;
            }
            let n1 = recent[rev_idx - 1];
            is_zai_locative_target(n1)
                || (rev_idx >= 2
                    && n1.chars().count() >= 2
                    && !is_non_nominal_function_or_modal_word(n1)
                    && is_locative_postposition(recent[rev_idx - 2]))
        };
        let has_zai_again = recent.iter().enumerate().any(|(rev_idx, &t)| {
            let is_again = matches!(t, "再" | "你再" | "我再" | "先再") || t.starts_with("再");
            is_again && !followed_by_loc(rev_idx)
        });
        let has_zai_prog = recent.iter().enumerate().any(|(rev_idx, &t)| {
            if matches!(t, "在" | "你在" | "我在") {
                !followed_by_loc(rev_idx)
            } else {
                t.starts_with('在')
                    && t.chars().count() >= 2
                    && !matches!(
                        t,
                        "在家" | "在场" | "在线" | "在内" | "在世" | "在职" | "在座" | "在乎" | "在意" | "在于"
                    )
                    && !t.strip_prefix('在').is_some_and(is_zai_locative_target)
            }
        });
        if has_zai_again {
            bonus += 1.85;
        } else if has_zai_prog {
            bonus -= 2.45;
        }
    }

    // 3. 结构助词/时态助词（的/了/着/过/地/得）与连动式目的地游玩构式（去/来/到 + 语料地名 + 玩）步长补偿
    //    （体副词 + 动作动词 + 动结补语「好/完」已统一收口至上方 `0c3`，避免重复计分）
    if !has_common_exact_whole_word
        && !edge.is_fuzzy
        && w == "玩"
        && edge.kind == EdgeKind::ChineseChar
        && prev_word.chars().count() >= 2
        && is_corpus_toponym(lexicon, prev_word)
    {
        // 连动式目的地游玩构式「去/来/到 + 语料地名 + 玩」（如「去冲绳玩」「去曲阜玩」「去海边玩」「我去冲绳玩」）：
        // 退还 `1+2+1` 连动切分相对偶然 `2+2` 纠错词（如 `*去重+声望`）多背负的切分结构税。
        if let Some(p2) = state
            .edges
            .iter()
            .rev()
            .filter(|e| !e.text.is_empty())
            .nth(1)
        {
            if !p2.is_fuzzy && p2.text.ends_with(['去', '来', '到']) {
                bonus += if p2.text.chars().count() == 1 {
                    2.95
                } else {
                    1.65
                };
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
                            direct_evidence += 2.2;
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

    TransitionScore {
        cost_relief: bonus,
        direct_evidence,
    }
}

