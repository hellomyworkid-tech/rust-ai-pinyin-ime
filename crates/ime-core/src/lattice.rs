//! `lattice`: 中英统一音形晶格图（Unified Bilingual Lattice / DAG）
//!
//! 将中文多字词、单字、简拼、词典规范大小写英文词、以及大写/音系违规触发的原样英文片段
//! 统一建模在同一张有向无环图（DAG）中，实现零 Shift 键的丝滑中英混输。

use crate::pinyin::{
    extract_syllable_spans, lookup_adjacent_valid_horizontal, FuzzyPinyinConfig,
    PhonotacticDetector, ShuangpinScheme, SpanOrigin, SyllableSpan,
};
use ime_lexicon::{CompiledLexicon, DomainTag};
use serde::{Deserialize, Serialize};

/// 晶格图中边的类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgeKind {
    /// 多音节中文词条（如 `bu'zai'yi'le` -> `"不在意了"`）
    ChineseWord,
    /// 单音节汉字（如 `wo` -> `"我"`）
    ChineseChar,
    /// 首字母简拼词条（如 `jsj` -> `"计算机"`, `bg` -> `"变更"`）
    AbbrevPinyin,
    /// 命中英文词库的规范大小写单词（如 `rust` -> `"Rust"`, `api` -> `"API"`, `github` -> `"GitHub"`）
    EnglishWord,
    /// 英文前缀自动补全（如 `typesc` -> `"TypeScript"`）
    EnglishPrefixCompletion,
    /// 大写字母引导或音系学违规触发的原样英文片段
    EnglishRaw,
}

/// 晶格图中的有向边 `(start -> end)`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatticeEdge {
    pub start: usize,
    pub end: usize,
    /// 候选上屏词文本
    pub text: String,
    /// 对应的拼音或英文键说明（用于 UI 预编辑展示与调试）
    pub code_key: String,
    /// 边的类型
    pub kind: EdgeKind,
    /// 词条静态基础负对数代价（越小越优先）
    pub base_cost: f32,
    /// 垂直领域标签
    pub domain: DomainTag,
    /// 覆盖的中文音节数量（英文词视为 1 个完整语义单元）
    pub syllable_count: usize,
    /// 是否由模糊音或拼写纠错产生
    #[serde(default)]
    pub is_fuzzy: bool,
    /// 常见易读错字词的正确读音提示（如 `"馄 (hun) 饨 (tun)"`）；常规词为 `None`
    #[serde(skip)]
    pub pronunciation_hint: Option<&'static str>,
}

/// 手动添加英文词条的边代价：低于内置英文词与 `EnglishRaw` 兜底，
/// 保证用户明确添加的词在相同编码下成为首选。
const MANUAL_ENGLISH_EDGE_COST: f32 = 1.0;

/// 手动英文词匹配区间 `[start, end)` 是否被合法拼音音节切在内部
/// （如 `zai` 里的 `ai` 不能当成英文词 `AI` 抢走拼音）。
fn range_cuts_syllable(spans_at: &[Vec<&SyllableSpan>], start: usize, end: usize) -> bool {
    spans_at.iter().flatten().any(|sp| {
        (sp.start < start && start < sp.end) || (sp.start < end && end < sp.end)
    })
}

/// 后缀 `[start, n)` 是否能完整切成中文拼音音节（双拼为 2 键音节对；全拼为合法音节）。
/// 用于判断大写开头的英文词在哪里结束：只有后面还能完整拼出中文时，才把英文词截到
/// 词典/手动词条边界，否则整段大写 token 都按英文处理（`KeePass` 不拆出 `ee`/`ass`）。
fn suffix_fully_coverable(
    raw_spans_at: &[Vec<&SyllableSpan>],
    n: usize,
    start: usize,
) -> bool {
    if start >= n {
        return true;
    }
    let mut reachable = vec![false; n + 1];
    reachable[start] = true;
    for pos in start..n {
        if !reachable[pos] {
            continue;
        }
        for sp in &raw_spans_at[pos] {
            if !sp.is_abbrev && sp.origin != SpanOrigin::AdjacentInvalid && sp.end <= n {
                reachable[sp.end] = true;
            }
        }
    }
    reachable[n]
}

/// 大写字母开启的英文 token 掩码：中文拼音编码全小写，落在这些 token 内的区间不再参与
/// 中文拼音解码/同音字补齐（`KeePass` 不拆出「呃/啊」，`A` 只出英文）；大写之前的小写前缀
/// （`wozaiyongRust` 的 `wozaiyong`）不受影响。
///
/// token 的结束位置优先取「手动词条 / 内置英文词」边界，且要求其后缀还能完整切成中文拼音，
/// 这样 `Githubderrjm`（手动词 GitHub + `de rr jm`）只把 `Github` 当英文、后面照常出中文；
/// 找不到可用边界时退回整段连续字母数字 token（如单独输入 `KeePass`）。
fn uppercase_english_mask(
    input: &str,
    lower_input: &str,
    raw_spans_at: &[Vec<&SyllableSpan>],
    user_dict: &crate::user_dict::UserDict,
    lexicon: &CompiledLexicon,
) -> Vec<bool> {
    let bytes = input.as_bytes();
    let n = bytes.len();
    let mut mask = vec![false; n];
    let manual_codes: Vec<&str> = user_dict
        .records
        .values()
        .filter(|rec| {
            rec.manual
                && rec.text.is_ascii()
                && rec.text.bytes().any(|b| b.is_ascii_alphabetic())
                && !rec.code_key.is_empty()
                && rec
                    .code_key
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
        .map(|rec| rec.code_key.as_str())
        .collect();
    let mut i = 0usize;
    while i < n {
        if !bytes[i].is_ascii_uppercase() {
            i += 1;
            continue;
        }
        let mut token_end = i + 1;
        while token_end < n && bytes[token_end].is_ascii_alphanumeric() {
            token_end += 1;
        }
        let lower_rem = &lower_input[i..token_end];
        let mut cuts: Vec<usize> = Vec::new();
        for code in &manual_codes {
            if !code.is_empty() && lower_rem.starts_with(code) {
                cuts.push(i + code.len());
            }
        }
        for (len, _) in lexicon.english_trie().common_prefix_search(lower_rem) {
            if len >= 2 {
                cuts.push(i + len);
            }
        }
        for (len, _) in crate::supplement::english_supplement_trie().common_prefix_search(lower_rem)
        {
            if len >= 2 {
                cuts.push(i + len);
            }
        }
        cuts.sort_unstable_by(|a, b| b.cmp(a));
        cuts.dedup();
        let mut chosen: Option<usize> = None;
        for cut in cuts {
            if cut == token_end {
                chosen = Some(cut);
                break;
            }
            if suffix_fully_coverable(raw_spans_at, n, cut) {
                chosen = Some(cut);
                break;
            }
        }
        let end = chosen.unwrap_or(token_end);
        for p in i..end {
            mask[p] = true;
        }
        i = end.max(i + 1);
    }
    mask
}

/// 针对输入字符串构建的中英统一有向无环图
#[derive(Debug, Clone)]
pub struct BilingualLattice {
    pub input: String,
    /// `edges_from[i]` 存储所有从字符下标 `i` 出发的候选边
    pub edges_from: Vec<Vec<LatticeEdge>>,
    /// 当前输入采用的拼音方案（全拼 / 双拼）；T9 晶格恒为全拼
    pub shuangpin: ShuangpinScheme,
    /// 大写英文 token 掩码（见 `uppercase_english_mask`）
    uppercase_english: Vec<bool>,
}

impl BilingualLattice {
    /// 构建中英统一晶格图。`user_dict` 里手动添加的英文词条会按编码注入为英文边（保留用户大小写）。
    pub fn build(
        input: &str,
        lexicon: &CompiledLexicon,
        fuzzy: &FuzzyPinyinConfig,
        shuangpin: ShuangpinScheme,
        user_dict: &crate::user_dict::UserDict,
    ) -> Self {
        let n = input.len();
        let mut edges_from: Vec<Vec<LatticeEdge>> = vec![Vec::new(); n + 1];
        if n == 0 {
            return Self {
                input: String::new(),
                edges_from,
                shuangpin,
                uppercase_english: Vec::new(),
            };
        }

        // 1. 提取所有合法的全拼/模糊音/顺序手误/QWERTY 邻键纠错/双拼/单字母简拼音节步
        let lower_input = input.to_ascii_lowercase();
        let whole_input_is_english = crate::supplement::has_english_entry(lexicon, &lower_input);
        // 标记中英混输中明确嵌入的英文词区间（如 `chadaoyeyingchains` 中的 `chains`、`wozaiyongrustxieapi` 中的 `rust`）：
        // 要求词长 ≥ 4、起止均落在合理音节边界且含强英语音系特征（`english_cluster_score > 0`），
        // 避免 `fiannao`/`zhingguo`/`zhonhguo` 内部偶发的短英文片段（如 `ian`/`ing`/`hon`/`anna`）误杀邻键纠错
        let detector_for_adj = PhonotacticDetector::global();
        let mut in_embedded_english = vec![false; n];
        let lower_bytes = lower_input.as_bytes();
        if !whole_input_is_english && n >= 4 {
            for s in 0..n {
                if !lower_bytes[s].is_ascii_lowercase() {
                    continue;
                }
                let left_ok = s == 0
                    || (2..=6.min(s)).any(|l| {
                        lower_bytes[s - l..s].iter().all(|b| b.is_ascii_lowercase())
                            && lower_input
                                .get(s - l..s)
                                .is_some_and(crate::pinyin::is_valid_or_alias_syllable)
                    });
                if !left_ok {
                    continue;
                }
                let Some(rem_lower) = lower_input.get(s..) else {
                    continue;
                };
                for (matched_len, _) in lexicon.english_trie().common_prefix_search(rem_lower) {
                    if matched_len >= 4 {
                        let e = s + matched_len;
                        let right_ok = e == n
                            || (2..=6.min(n - e)).any(|l| {
                                lower_bytes[e..e + l].iter().all(|b| b.is_ascii_lowercase())
                                    && lower_input
                                        .get(e..e + l)
                                        .is_some_and(crate::pinyin::is_valid_or_alias_syllable)
                            });
                        let Some(slice) = lower_input.get(s..e) else {
                            continue;
                        };
                        if right_ok
                            && (detector_for_adj.english_cluster_score(slice) > 0.0
                                || !crate::pinyin::can_segment_as_clean_full_syllables(slice))
                        {
                            for p in s..e {
                                in_embedded_english[p] = true;
                            }
                        }
                    }
                }
            }
        }
        // 大写字母开启的英文词区间不再生成拼音音节步，避免 `KeePass` 这类大写英文词被拆出
        // `ee`/`ass` 的「呃/啊」等中文候选；`Githubderrjm` 这类「大写英文词 + 中文拼音」则按
        // 手动词条/英文词边界只遮住 `Github`，后面 `derrjm` 继续出中文；大写之前的小写前缀
        // （如 `wozaiyongRust` 的 `wozaiyong`）不受影响。
        let spans = extract_syllable_spans(input, fuzzy, shuangpin);
        let mut raw_spans_at: Vec<Vec<&SyllableSpan>> = vec![Vec::new(); n + 1];
        for sp in &spans {
            if !sp.is_abbrev {
                raw_spans_at[sp.start].push(sp);
            }
        }
        let uppercase_english = uppercase_english_mask(
            input,
            &lower_input,
            &raw_spans_at,
            user_dict,
            lexicon,
        );
        let mut spans_at: Vec<Vec<&SyllableSpan>> = vec![Vec::new(); n + 1];
        for sp in &spans {
            if sp.is_abbrev {
                continue;
            }
            // 中文拼音编码全小写：大写开启的英文 token 区间不建中文音节步，Shift+大写输入
            // 只出英文候选；中英混输的小写前缀不受影响。
            if uppercase_english
                .get(sp.start..sp.end)
                .is_some_and(|mask| mask.iter().any(|&v| v))
            {
                continue;
            }
            if sp.origin == SpanOrigin::AdjacentInvalid
                && (whole_input_is_english
                    || crate::supplement::has_english_entry(lexicon, &lower_input[sp.start..sp.end])
                    || in_embedded_english[sp.start..sp.end].iter().any(|&v| v))
            {
                continue;
            }
            spans_at[sp.start].push(sp);
        }
        // 精确音节永远先于顺序手误/模糊音/邻键纠错音节遍历（稳定排序保留各自内部由长到短的顺序），
        // 确保 `collect_chinese_edges` 判断 `has_common_exact_word_at_origin` 时同起点的精确多字词均已入列
        for bucket in &mut spans_at {
            bucket.sort_by_key(|sp| match sp.origin {
                SpanOrigin::Exact => 0u8,
                SpanOrigin::OrderTypo => 1u8,
                SpanOrigin::PhoneticFuzzy => 2u8,
                SpanOrigin::AdjacentInvalid => 3u8,
            });
        }
        // 区分「基础合法/模糊/顺序纠错音节」与「QWERTY 非法邻键猜测音节」：
        // 简拼与首声母混拼准入判定（`full_coverable`、`abbrev_ok_at`、`no_full_syl_at_start`）只看基础音节，
        // 杜绝 `hsdiannaohaogui` / `womenhsqu` 中的 `hs -> he/ha` 邻键边误阻断 `还是` / `公司` / `开始` 等正常双字母简拼！
        let has_base_syl_at: Vec<bool> = (0..=n)
            .map(|pos| {
                spans_at[pos]
                    .iter()
                    .any(|sp| sp.origin != SpanOrigin::AdjacentInvalid)
            })
            .collect();

        // 2. 基于 Trie 节点增量游走的零拷贝 DFS：枚举从位置 i 出发的 1~6 个连续中文音节路径，无前缀时立即剪枝
        let full_coverable =
            can_cover_with_full_pinyin(&lower_input, &spans_at, None, lexicon, false);
        let mut interior_of_full_syl = vec![false; n + 1];
        for bucket in &spans_at {
            for sp in bucket {
                if !sp.is_abbrev && sp.fuzzy_penalty == 0.0 {
                    for p in (sp.start + 1)..sp.end.min(n) {
                        interior_of_full_syl[p] = true;
                    }
                }
            }
        }
        let abbrev_ok_at: Vec<bool> = (0..=n)
            .map(|pos| !full_coverable && !has_base_syl_at[pos] && !interior_of_full_syl[pos])
            .collect();

        for start_pos in 0..n {
            if !input.is_char_boundary(start_pos) {
                continue;
            }
            if !spans_at[start_pos].is_empty() {
                collect_chinese_edges(
                    start_pos,
                    start_pos,
                    0,
                    0,
                    0.0,
                    0,
                    false,
                    false,
                    false,
                    false,
                    fuzzy.typo_correction && !whole_input_is_english,
                    false,
                    shuangpin,
                    &in_embedded_english,
                    input,
                    &spans_at,
                    lexicon,
                    &mut edges_from[start_pos],
                );
                crate::supplement::collect_supplement_edges(
                    start_pos,
                    input,
                    &spans_at,
                    shuangpin,
                    &mut edges_from[start_pos],
                );
                crate::corrector::collect_misread_edges(
                    start_pos,
                    input,
                    &spans_at,
                    &mut edges_from[start_pos],
                );
            }
            if !has_base_syl_at[start_pos] {
                if start_pos == 0
                    && (2..=6).contains(&n)
                    && has_base_syl_at[1]
                    && input.as_bytes()[0].is_ascii_lowercase()
                {
                    // 2.1 首音节声母简拼 + 后继全拼音节（短串混拼，如 `zme` -> 怎么、`sme` -> 什么、`wmen` -> 我们、`dfang` -> 地方）
                    let first_c = &input[0..1];
                    let sep_nodes = collect_first_initial_sep_nodes(lexicon, 0, first_c);
                    for sep_node in sep_nodes {
                        collect_chinese_edges_from_sep(
                            0,
                            1,
                            sep_node,
                            1,
                            1.35,
                            shuangpin,
                            input,
                            &spans_at,
                            lexicon,
                            &mut edges_from[0],
                        );
                    }
                } else if abbrev_ok_at[start_pos]
                    && start_pos + 1 < n
                    && input.as_bytes()[start_pos].is_ascii_lowercase()
                    && has_base_syl_at[start_pos + 1]
                    && !crate::supplement::has_english_prefix(lexicon, &lower_input[start_pos..])
                {
                    // 2.1b 长句非全拼可覆盖串中，在非音节内部且无基础全拼起头处允许孤立声母 + 后继全拼混拼
                    let first_c = &input[start_pos..start_pos + 1];
                    let sep_nodes = collect_first_initial_sep_nodes(lexicon, 0, first_c);
                    for sep_node in sep_nodes {
                        collect_chinese_edges_from_sep(
                            start_pos,
                            start_pos + 1,
                            sep_node,
                            1,
                            2.4,
                            shuangpin,
                            input,
                            &spans_at,
                            lexicon,
                            &mut edges_from[start_pos],
                        );
                    }
                }
            }
        }

        // 2.5 上下文感知二元语法边打捞（RC3）：
        // 长句中单字（句首前 4、句中前 8）与双音节词（前 6）因按单字静态词频截断可能漏掉低单字频但强搭配的正确字词
        // （如「戴围巾/戴耳钉/戴隐形眼镜」的「戴」、「药吃了吗」的「药」、「请了三天假」的「假」、「这把伞」的「伞」、「尾款付了吧」的「付」）。
        // 仅在存在统计 Bigram 表且串长 > 6 时，用相邻边与词库 Bigram/词法回退自动打捞被截断的精确字词，摆脱硬编码白名单。
        if lexicon.bigram_count() > 0 && n > 6 {
            rescue_pruned_edges_with_bigrams(input, &spans_at, lexicon, &mut edges_from, false);
        }

        // 3. 扫描首字母简拼前缀树 (`abbrev_trie`)，支持如 `jsj` -> `计算机`, `wzj` -> `为自己 / 我在... / 我...`
        // 双拼模式下按键串不是声母序列，跳过整段简拼/全拼前缀补全，避免 `aj` 被当成 a+j 简拼抢走「安静」
        for start_pos in 0..n {
            if shuangpin != ShuangpinScheme::None {
                continue;
            }
            if uppercase_english[start_pos] {
                continue;
            }
            let Some(suffix) = input.get(start_pos..) else {
                continue;
            };
            if !suffix.as_bytes()[0].is_ascii_lowercase() {
                continue;
            }
            let no_full_syl_at_start = !has_base_syl_at[start_pos];
            for (matched_len, entry_ids) in lexicon.abbrev_trie().common_prefix_search(suffix) {
                let end_pos = start_pos + matched_len;
                let span_str = &input[start_pos..end_pos];
                let is_whole_input = start_pos == 0 && end_pos == n;

                // 3.1 单字母声母简拼单字（如输入 `w`、`wzj` 中的 `w`/`z`/`j`、或句首/句中/句尾未成音节的孤立声母 `z`/`w`/`f`）：
                // 当该位置无完整全拼音节（`no_full_syl_at_start`）且句中不构成词典英文词前缀时，允许匹配高频声母单字，杜绝退化为原样英文字母
                if matched_len == 1 {
                    let has_eng_word_at_start =
                        crate::supplement::has_english_prefix(lexicon, &lower_input[start_pos..]);
                    if !no_full_syl_at_start
                        || (n > 6 && end_pos < n && has_eng_word_at_start)
                    {
                        continue;
                    }
                    let take_chars = if n == 1 {
                        30
                    } else if end_pos == n || n <= 6 {
                        6
                    } else {
                        3
                    };
                    let char_penalty = if n == 1 {
                        0.5
                    } else if n <= 6 {
                        2.6
                    } else if end_pos == n {
                        3.2
                    } else {
                        4.2
                    };
                    for id in entry_ids.iter().take(take_chars) {
                        let entry = lexicon.entry(id);
                        if entry.syllable_count() == 1 {
                            edges_from[start_pos].push(LatticeEdge {
                                start: start_pos,
                                end: end_pos,
                                text: entry.text().to_string(),
                                code_key: span_str.to_string(),
                                kind: EdgeKind::ChineseChar,
                                base_cost: entry.cost() + char_penalty,
                                domain: entry.domain(),
                                syllable_count: 1,
                                is_fuzzy: false,
                                pronunciation_hint: None,
                            });
                        }
                    }
                    continue;
                }

                // 3.2 多字母词组简拼（长度 >= 2）：
                // 若当前片段已被起始于同一位置的单个精确全拼音节覆盖（如 `shi` / `shiyong` 中的 `sh`），
                // 且并非整串输入，则直接跳过，杜绝全拼词首被拆成 `s'h -> 上海`
                let covered_by_single_full_syl = spans_at[start_pos]
                    .iter()
                    .any(|sp| sp.fuzzy_penalty == 0.0 && sp.end >= end_pos);
                if covered_by_single_full_syl && !is_whole_input {
                    continue;
                }
                let is_single_full_syl = crate::pinyin::is_valid_or_alias_syllable(span_str);
                let is_sentence_tail_abbrev = end_pos == n
                    && no_full_syl_at_start
                    && matched_len <= 4
                    && !crate::supplement::has_english_entry(
                        lexicon,
                        &lower_input[start_pos..end_pos],
                    );

                // 关键规则：若在长句中间（n > 6 且不在句尾纯声母处），仅当整串不可由全拼覆盖且该位置既不能起头
                // 全拼音节也不位于精确全拼音节内部（`abbrev_ok_at[start_pos]`，排除 `-n`/`-g` 韵尾窃取）时放行词组简拼；
                // 同时跳过精确命中词典英文词的片段（如 `amd`）
                if !is_whole_input && n > 6 && !is_sentence_tail_abbrev && !abbrev_ok_at[start_pos] {
                    continue;
                }
                if !is_whole_input
                    && crate::supplement::has_english_entry(
                        lexicon,
                        &lower_input[start_pos..end_pos],
                    )
                {
                    continue;
                }

                let clean_full_syls = matched_len >= 3
                    && crate::pinyin::can_segment_as_clean_full_syllables(
                        &lower_input[start_pos..end_pos],
                    );
                let (abbrev_penalty, take_limit) = if is_single_full_syl {
                    (4.2, 6)
                } else if is_whole_input && clean_full_syls {
                    // 整串本身已能完整切分为标准全拼音节（如 `zaya -> za'ya`、`jiewa -> jie'wa`）时，
                    // 四字成语简拼（如 `z'a'y'a -> 左岸右岸`）只能排在全拼候选之后兜底，绝不反超全拼
                    (8.5 + (matched_len as f32) * 1.0, 8)
                } else if is_whole_input {
                    (1.6 + (matched_len as f32) * 0.25, 24)
                } else if no_full_syl_at_start {
                    // 纯简拼串的前缀词组（如 `wzj` 中的 `wz`）或长句末尾简拼词（如 `keyiyouhuadedf` 中的 `df` -> 地方）
                    (2.2 + (matched_len as f32) * 0.35, 20)
                } else {
                    (6.8 + (matched_len as f32) * 1.8, 6)
                };

                for id in entry_ids.iter().take(take_limit) {
                    let entry = lexicon.entry(id);
                    if entry.syllable_count() < 2 {
                        continue;
                    }
                    edges_from[start_pos].push(LatticeEdge {
                        start: start_pos,
                        end: end_pos,
                        text: entry.text().to_string(),
                        code_key: entry.syllable_key().to_string(),
                        kind: EdgeKind::AbbrevPinyin,
                        base_cost: entry.cost() + abbrev_penalty,
                        domain: entry.domain(),
                        syllable_count: entry.syllable_count(),
                        is_fuzzy: false,
                        pronunciation_hint: None,
                    });
                }
            }

            if start_pos == 0
                && n >= 2
                && suffix.bytes().all(|b| b.is_ascii_lowercase())
                && !crate::pinyin::can_segment_as_clean_full_syllables(&lower_input)
            {
                let abbrev_pen = 1.6 + (n as f32) * 0.25;
                for sup in crate::supplement::lookup_supplement_abbrev(&lower_input) {
                    if !edges_from[0]
                        .iter()
                        .any(|e| e.end == n && e.text == sup.text)
                    {
                        edges_from[0].push(LatticeEdge {
                            start: 0,
                            end: n,
                            text: sup.text.to_string(),
                            code_key: sup.syllable_key.to_string(),
                            kind: EdgeKind::AbbrevPinyin,
                            base_cost: sup.cost + abbrev_pen,
                            domain: sup.domain,
                            syllable_count: sup.syllable_key.split('\'').count(),
                            is_fuzzy: false,
                            pronunciation_hint: None,
                        });
                    }
                }
            }

            // 3.3 句尾不完整单音节前缀补全（如输入 `zh`/`ch`/`sh`/`zho`/`zhon`/`sho`/`xio`/`dua` 等尚未敲完韵母的单字）
            let tail_len = n - start_pos;
            if (2..=5).contains(&tail_len)
                && suffix.bytes().all(|b| b.is_ascii_lowercase())
                && !crate::pinyin::is_valid_or_alias_syllable(suffix)
                && !crate::supplement::has_english_entry(lexicon, &lower_input[start_pos..n])
            {
                let take_inc = if start_pos == 0 { 24 } else { 6 };
                let inc_char_penalty = if start_pos == 0 { 1.25 } else { 2.85 };
                for id in collect_syllable_prefix_entries(lexicon, 0, suffix, false, take_inc) {
                    let entry = lexicon.entry(id);
                    if entry.syllable_count() == 1 && entry.text().chars().count() == 1 {
                        edges_from[start_pos].push(LatticeEdge {
                            start: start_pos,
                            end: n,
                            text: entry.text().to_string(),
                            code_key: suffix.to_string(),
                            kind: EdgeKind::ChineseChar,
                            base_cost: entry.cost() + inc_char_penalty,
                            domain: entry.domain(),
                            syllable_count: 1,
                            is_fuzzy: false,
                            pronunciation_hint: None,
                        });
                    }
                }
            }
        }

        // 3.4 双拼句尾孤立键（奇数键）按声母/零声母补全单字：如 `xmu` = xian + sh(是/时…)
        if shuangpin != ShuangpinScheme::None && n % 2 == 1 {
            let start_pos = n - 1;
            let b = input.as_bytes()[start_pos];
            if let Some(initial) = shuangpin.initial_for_key(b) {
                let take = if start_pos == 0 { 24 } else { 6 };
                let penalty = if start_pos == 0 { 1.25 } else { 2.85 };
                for id in collect_syllable_prefix_entries(lexicon, 0, initial, false, take) {
                    let entry = lexicon.entry(id);
                    if entry.syllable_count() == 1 && entry.text().chars().count() == 1 {
                        edges_from[start_pos].push(LatticeEdge {
                            start: start_pos,
                            end: n,
                            text: entry.text().to_string(),
                            code_key: entry.syllable_key().to_string(),
                            kind: EdgeKind::ChineseChar,
                            base_cost: entry.cost() + penalty,
                            domain: entry.domain(),
                            syllable_count: 1,
                            is_fuzzy: false,
                            pronunciation_hint: None,
                        });
                    }
                }
            }
        }

        // 4. 扫描英文与程序员规范词库 (`english_trie` + 专名补充树 + 形态合成)，实现无空格中英混输
        let detector = PhonotacticDetector::global();

        for start_pos in 0..n {
            let (Some(lower_suffix), Some(orig_suffix)) =
                (lower_input.get(start_pos..), input.get(start_pos..))
            else {
                continue;
            };
            if !orig_suffix.as_bytes()[0].is_ascii_alphabetic() {
                continue;
            }

            let starts_with_upper = orig_suffix.as_bytes()[0].is_ascii_uppercase();
            let push_or_upgrade_eng = |edges: &mut Vec<LatticeEdge>,
                                       end_pos: usize,
                                       text: String,
                                       code_key: String,
                                       base_cost: f32,
                                       domain: DomainTag| {
                if let Some(existing) = edges.iter_mut().find(|e| {
                    e.end == end_pos
                        && e.kind == EdgeKind::EnglishWord
                        && e.text.eq_ignore_ascii_case(&text)
                }) {
                    if base_cost < existing.base_cost {
                        existing.text = text;
                        existing.code_key = code_key;
                        existing.base_cost = base_cost;
                        existing.domain = domain;
                    }
                    return;
                }
                edges.push(LatticeEdge {
                    start: start_pos,
                    end: end_pos,
                    text,
                    code_key,
                    kind: EdgeKind::EnglishWord,
                    base_cost,
                    domain,
                    syllable_count: 1,
                    is_fuzzy: false,
                    pronunciation_hint: None,
                });
            };

            // 4.1 精确前缀匹配词典中的英文词（如 `rust`, `api`, `github`, `open`, `source`, `bug`）
            for (matched_len, entry_ids) in lexicon.english_trie().common_prefix_search(lower_suffix) {
                let end_pos = start_pos + matched_len;
                let raw_slice = &input[start_pos..end_pos];
                let cluster_score = detector.english_cluster_score(raw_slice);

                // 如果该英文词包含非拼音辅音簇（如 `rust` 含 `st`、`python` 含 `th`、`github` 含 `th/hb`）
                // 或以大写字母引导，则给予强力的音系学英文奖励，使其在长句混输中击败碎片化拼音
                let phonotactic_bonus = (cluster_score * 0.85).min(3.2)
                    + if starts_with_upper { 2.5 } else { 0.0 };

                // 短英文词（2~3字母如 `ai`, `ui`, `ok`, `api`, `bug`, `app`）在长句中间若完全符合合法拼音，需略微克制，交由 Bigram 或场景提权决胜
                let short_overlap_penalty = if matched_len <= 2 && !starts_with_upper && n > 2 {
                    2.6
                } else if matched_len == 3 && cluster_score == 0.0 && !starts_with_upper && n > 3 {
                    0.85
                } else {
                    0.0
                };

                for id in entry_ids.iter().take(4) {
                    let entry = lexicon.entry(id);
                    push_or_upgrade_eng(
                        &mut edges_from[start_pos],
                        end_pos,
                        entry.text().to_string(),
                        entry.flat_key().into_owned(),
                        (entry.cost() - phonotactic_bonus + short_overlap_penalty).max(0.2),
                        entry.domain(),
                    );
                }
            }

            // 4.1b 扫描专有名词、数码品牌与互联网高频缩写补充树（如 `iPhone`, `iPad`, `AirPods`, `MacBook`, `WeChat`, `YouTube`, `URL`, `HDMI`）
            for (matched_len, sup_ids) in crate::supplement::english_supplement_trie().common_prefix_search(lower_suffix) {
                let end_pos = start_pos + matched_len;
                let raw_slice = &input[start_pos..end_pos];
                let cluster_score = detector.english_cluster_score(raw_slice);
                let phonotactic_bonus = (cluster_score * 0.85).min(3.2)
                    + if starts_with_upper { 2.5 } else { 0.0 };
                let short_overlap_penalty = if matched_len <= 2 && !starts_with_upper && n > 2 {
                    2.6
                } else if matched_len == 3 && cluster_score == 0.0 && !starts_with_upper && n > 3 {
                    0.85
                } else {
                    0.0
                };
                for &id in sup_ids.iter().take(4) {
                    let sup = crate::supplement::english_supplement_entry(id);
                    push_or_upgrade_eng(
                        &mut edges_from[start_pos],
                        end_pos,
                        sup.text.to_string(),
                        sup.lower_key.to_string(),
                        (sup.cost - phonotactic_bonus + short_overlap_penalty).max(0.2),
                        sup.domain,
                    );
                }
            }

            // 4.1c 英语高产形态构词规则：`i` + 词库已知英文词根 -> 驼峰专名 `i<Stem>`（如 `iMovie`, `iBook`, `iWork`, `iLife`, `iCare`, `iPhoto`）。
            //      汉语拼音没有任何音节以 `i` 开头；当整词本身不在普通英文词典中（排除 `ideal`, `image`, `input` 等原生普通词），
            //      且不处于前接汉字复韵母 `ai/ei/ui/oi` 内部时，自动合成规范驼峰词边。
            if lower_suffix.starts_with('i')
                && lower_suffix.len() >= 4
                && (start_pos == 0
                    || !matches!(
                        lower_input.as_bytes()[start_pos - 1],
                        b'a' | b'e' | b'u' | b'o'
                    ))
            {
                for (stem_len, stem_ids) in lexicon.english_trie().common_prefix_search(&lower_suffix[1..]) {
                    if stem_len < 3 {
                        continue;
                    }
                    let whole_len = 1 + stem_len;
                    let whole_lower = &lower_suffix[..whole_len];
                    if crate::supplement::has_english_entry(lexicon, whole_lower) {
                        continue;
                    }
                    let Some(top_stem_id) = stem_ids.first() else {
                        continue;
                    };
                    let stem_entry = lexicon.entry(top_stem_id);
                    let stem_text = stem_entry.text();
                    if stem_entry.cost() > 16.5 || !stem_text.is_ascii() || stem_text.len() < 3 {
                        continue;
                    }
                    let mut chars = stem_text.chars();
                    let Some(first_ch) = chars.next() else {
                        continue;
                    };
                    if !first_ch.is_ascii_alphabetic() {
                        continue;
                    }
                    let camel = format!("i{}{}", first_ch.to_ascii_uppercase(), chars.as_str());
                    let end_pos = start_pos + whole_len;
                    let cluster_score = detector.english_cluster_score(&input[start_pos..end_pos]);
                    let phonotactic_bonus = (cluster_score * 0.85).min(3.2)
                        + if starts_with_upper { 2.0 } else { 0.8 };
                    push_or_upgrade_eng(
                        &mut edges_from[start_pos],
                        end_pos,
                        camel,
                        whole_lower.to_string(),
                        (stem_entry.cost().min(10.8) - phonotactic_bonus).max(0.5),
                        DomainTag::Tech,
                    );
                }
            }

            // 4.2 句尾长英文前缀自动补全（如输入 `typesc` 自动补全 `TypeScript`、`iphon` 自动补全 `iPhone`）
            if start_pos == 0 && n >= 4 {
                let mut prefix_cands: Vec<(f32, String, String, DomainTag)> = Vec::new();
                for id in lexicon.english_trie().prefix_lookup(lower_suffix).iter().take(4) {
                    let entry = lexicon.entry(id);
                    if entry.flat_key().len() > n {
                        prefix_cands.push((
                            entry.cost(),
                            entry.text().to_string(),
                            entry.flat_key().into_owned(),
                            entry.domain(),
                        ));
                    }
                }
                for &id in crate::supplement::english_supplement_trie()
                    .prefix_lookup(lower_suffix)
                    .iter()
                    .take(4)
                {
                    let sup = crate::supplement::english_supplement_entry(id);
                    if sup.lower_key.len() > n
                        && !prefix_cands
                            .iter()
                            .any(|(_, t, _, _)| t.eq_ignore_ascii_case(sup.text))
                    {
                        prefix_cands.push((
                            sup.cost,
                            sup.text.to_string(),
                            sup.lower_key.to_string(),
                            sup.domain,
                        ));
                    }
                }
                prefix_cands.sort_by(|a, b| a.0.total_cmp(&b.0));
                for (cost, text, code_key, domain) in prefix_cands.into_iter().take(4) {
                    edges_from[0].push(LatticeEdge {
                        start: 0,
                        end: n,
                        text,
                        code_key,
                        kind: EdgeKind::EnglishPrefixCompletion,
                        base_cost: cost + 1.5,
                        domain,
                        syllable_count: 1,
                        is_fuzzy: false,
                        pronunciation_hint: None,
                    });
                }
            }
        }

        // 4.3 未登录英文词整串音系学兜底边：
        //     当整串输入（3..=28 字节纯 ASCII 字母/数字）在词库中不存在任何单步整词（中文、简拼或英文），
        //     无法由合法全拼/纠错音节与词典英文词组合覆盖（含句尾未敲完的声母前缀），且具备显著非拼音英文特征
        //     （以 `i/u/v` 开头、包含英文辅音簇 `english_cluster_score >= 2.0`、或含大写字母/数字）时，补充一条整串原样英文边，
        //     防止未知英文专名/变量名被硬拆成 `u + 你 + 非法 + i` 之类乱码碎片，同时不污染已覆盖的「中文+词典英文」混输句。
        let has_leading_common_chinese_word = edges_from[0].iter().any(|e| {
            !e.is_fuzzy
                && e.kind == EdgeKind::ChineseWord
                && e.syllable_count >= 2
                && e.end >= 4
                && e.base_cost < 12.0
        });
        if (3..=20).contains(&n)
            && !has_leading_common_chinese_word
            && input.bytes().all(|b| b.is_ascii_alphanumeric())
            && input.bytes().any(|b| b.is_ascii_alphabetic())
            && lower_input
                .bytes()
                .any(|b| matches!(b, b'a' | b'e' | b'i' | b'o' | b'u' | b'v'))
            && !edges_from[0].iter().any(|e| e.end == n)
            && !can_cover_with_full_pinyin(&lower_input, &spans_at, Some(&edges_from), lexicon, true)
            && !has_reliable_chinese_prefix_with_short_tail(&lower_input, &edges_from, n)
            && !min_abbrev_letters_to_cover(&has_base_syl_at, &spans_at, &edges_from, n)
                .is_some_and(|k| 2 * k <= n)
            && (matches!(lower_input.as_bytes()[0], b'i' | b'u' | b'v')
                || detector.english_cluster_score(&lower_input) >= 2.0
                || input
                    .bytes()
                    .any(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
        {
            edges_from[0].push(LatticeEdge {
                start: 0,
                end: n,
                text: input.to_string(),
                code_key: lower_input.clone(),
                kind: EdgeKind::EnglishRaw,
                base_cost: 14.5 + (n as f32) * 1.15,
                domain: DomainTag::Tech,
                syllable_count: 1,
                is_fuzzy: false,
                pronunciation_hint: None,
            });
        }

        // 5. 大写字母引导的驼峰/原样英文 Token 或未知字符兜底边
        for start_pos in 0..n {
            if !input.is_char_boundary(start_pos) {
                continue;
            }
            let bytes = input.as_bytes();
            if bytes[start_pos] == b'\'' {
                // 显式分词符单步跳过
                edges_from[start_pos].push(LatticeEdge {
                    start: start_pos,
                    end: start_pos + 1,
                    text: String::new(),
                    code_key: "'".to_string(),
                    kind: EdgeKind::EnglishRaw,
                    base_cost: 0.0,
                    domain: DomainTag::General,
                    syllable_count: 0,
                    is_fuzzy: false,
                    pronunciation_hint: None,
                });
                continue;
            }

            if bytes[start_pos].is_ascii_uppercase() {
                // 原样英文兜底边只覆盖大写英文词本身（`Githubderrjm` 只到 `Github`），
                // 后面的中文拼音由正常音节边接管，不能把整段连续字母数字都吞成裸英文。
                let mut end_pos = start_pos + 1;
                while end_pos < n && uppercase_english[end_pos] {
                    end_pos += 1;
                }
                let raw_token = &input[start_pos..end_pos];
                edges_from[start_pos].push(LatticeEdge {
                    start: start_pos,
                    end: end_pos,
                    text: raw_token.to_string(),
                    code_key: raw_token.to_string(),
                    kind: EdgeKind::EnglishRaw,
                    base_cost: 4.5,
                    domain: DomainTag::Tech,
                    syllable_count: 1,
                    is_fuzzy: false,
                    pronunciation_hint: None,
                });
            }

            // 保证图在任意位置至少有一条单字符推进边（防止死路）
            if edges_from[start_pos].is_empty() {
                let ch = input[start_pos..].chars().next().unwrap();
                let end_pos = start_pos + ch.len_utf8();
                edges_from[start_pos].push(LatticeEdge {
                    start: start_pos,
                    end: end_pos,
                    text: ch.to_string(),
                    code_key: ch.to_string(),
                    kind: EdgeKind::EnglishRaw,
                    base_cost: 14.0,
                    domain: DomainTag::General,
                    syllable_count: 1,
                    is_fuzzy: false,
                    pronunciation_hint: None,
                });
            }
        }

        // 6. 手动添加的英文词条（UserDict `manual` 且纯 ASCII）：按编码在输入串中定位匹配区间，
        //    以用户填写的原始大小写建 `EnglishWord` 边（如添加 `KeePass` 后输入 `keepass` /
        //    `woyongkeepass` 首选出 `KeePass`），并压过 `EnglishRaw` 原样小写兜底。
        //    匹配区间不允许切在任何合法拼音音节内部（避免 `zai` 里的 `ai` 被英文词 `AI` 抢走）。
        if !user_dict.records.is_empty() {
            let mut manual_words: Vec<(&str, &str)> = user_dict
                .records
                .values()
                .filter(|rec| {
                    rec.manual
                        && rec.text.is_ascii()
                        && rec.text.bytes().any(|b| b.is_ascii_alphabetic())
                        && !rec.code_key.is_empty()
                        && rec
                            .code_key
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                })
                .map(|rec| (rec.code_key.as_str(), rec.text.as_str()))
                .collect();
            manual_words.sort_unstable();
            manual_words.dedup();
            for (code, text) in manual_words {
                let key = code.as_bytes();
                if key.len() > n {
                    continue;
                }
                for start_byte in 0..=(n - key.len()) {
                    let end_byte = start_byte + key.len();
                    if !lower_input
                        .as_bytes()
                        .get(start_byte..end_byte)
                        .is_some_and(|part| part == key)
                    {
                        continue;
                    }
                    // 双拼下每个相邻两键都是候选音节（滑动 2 字节窗口），任意奇数长度英文词都会
                    // 被某个窗口「跨过边界」；双拼编码本身是键位对而非全拼字母串，英文词不会像
                    // 全拼 `zai` 里的 `ai` 那样抢走拼音，因此只在全拼下做切音节保护。
                    if shuangpin == ShuangpinScheme::None
                        && range_cuts_syllable(&spans_at, start_byte, end_byte)
                    {
                        continue;
                    }
                    let same_text = edges_from[start_byte].iter_mut().find(|edge| {
                        edge.end == end_byte
                            && matches!(
                                edge.kind,
                                EdgeKind::EnglishWord
                                    | EdgeKind::EnglishPrefixCompletion
                                    | EdgeKind::EnglishRaw
                            )
                            && edge.text == text
                    });
                    if let Some(existing) = same_text {
                        existing.code_key = code.to_string();
                        existing.base_cost = existing.base_cost.min(MANUAL_ENGLISH_EDGE_COST);
                        existing.kind = EdgeKind::EnglishWord;
                        existing.domain = DomainTag::General;
                        continue;
                    }
                    // 原样回显边（如输入 `PC` 时的 `EnglishRaw`）：升级成手动大小写，不重复建边
                    let raw_same = edges_from[start_byte].iter_mut().find(|edge| {
                        edge.end == end_byte
                            && edge.kind == EdgeKind::EnglishRaw
                            && edge.text.eq_ignore_ascii_case(text)
                    });
                    if let Some(raw) = raw_same {
                        raw.text = text.to_string();
                        raw.code_key = code.to_string();
                        raw.base_cost = raw.base_cost.min(MANUAL_ENGLISH_EDGE_COST);
                        raw.kind = EdgeKind::EnglishWord;
                        raw.domain = DomainTag::General;
                        continue;
                    }
                    edges_from[start_byte].push(LatticeEdge {
                        start: start_byte,
                        end: end_byte,
                        text: text.to_string(),
                        code_key: code.to_string(),
                        kind: EdgeKind::EnglishWord,
                        base_cost: MANUAL_ENGLISH_EDGE_COST,
                        domain: DomainTag::General,
                        syllable_count: 1,
                        is_fuzzy: false,
                        pronunciation_hint: None,
                    });
                }
            }
        }

        Self {
            input: input.to_string(),
            edges_from,
            shuangpin,
            uppercase_english,
        }
    }

    /// 构建九宫格（T9 2–9 数字键）中文晶格图（零词库格式变更，直接复用 `AIMELX03` 音节树、简拼树与 Bigram）
    pub fn build_t9(
        input: &str,
        lexicon: &CompiledLexicon,
        fuzzy: &FuzzyPinyinConfig,
        locked_syllables: &std::collections::HashMap<usize, (usize, String)>,
        user_dict: &crate::user_dict::UserDict,
    ) -> Self {
        let n = input.len();
        let mut edges_from: Vec<Vec<LatticeEdge>> = vec![Vec::new(); n + 1];
        if n == 0 {
            return Self {
                input: String::new(),
                edges_from,
                shuangpin: ShuangpinScheme::None,
                uppercase_english: Vec::new(),
            };
        }

        // 1. 提取 T9 精确与模糊音节跨度（遵循用户音节筛选锁定与 `'` 隔音符）
        let spans = crate::t9::extract_t9_syllable_spans(input, fuzzy, locked_syllables);
        let mut spans_at: Vec<Vec<&SyllableSpan>> = vec![Vec::new(); n + 1];
        for sp in &spans {
            if !sp.is_abbrev {
                spans_at[sp.start].push(sp);
            }
        }
        for bucket in &mut spans_at {
            bucket.sort_by_key(|sp| match sp.origin {
                SpanOrigin::Exact => 0u8,
                SpanOrigin::OrderTypo => 1u8,
                SpanOrigin::PhoneticFuzzy => 2u8,
                SpanOrigin::AdjacentInvalid => 3u8,
            });
        }
        let has_exact_syl_at: Vec<bool> = (0..=n)
            .map(|pos| spans_at[pos].iter().any(|sp| sp.fuzzy_penalty == 0.0))
            .collect();
        let full_coverable = can_cover_with_full_pinyin(input, &spans_at, None, lexicon, false);
        let no_embedded_en = vec![false; n];

        // 2. 基于音节 Trie 增量 DFS 收集 1~6 音节中文词条与单字（以及内置补丁词/常见易错读音）
        for start_pos in 0..n {
            if !input.is_char_boundary(start_pos) {
                continue;
            }
            if !spans_at[start_pos].is_empty() {
                collect_chinese_edges(
                    start_pos,
                    start_pos,
                    0,
                    0,
                    0.0,
                    0,
                    false,
                    false,
                    false,
                    false,
                    false,
                    true,
                    ShuangpinScheme::None,
                    &no_embedded_en,
                    input,
                    &spans_at,
                    lexicon,
                    &mut edges_from[start_pos],
                );
                crate::supplement::collect_supplement_edges(
                    start_pos,
                    input,
                    &spans_at,
                    ShuangpinScheme::None,
                    &mut edges_from[start_pos],
                );
                crate::corrector::collect_misread_edges(
                    start_pos,
                    input,
                    &spans_at,
                    &mut edges_from[start_pos],
                );
            }
        }

        // 2.5 长句上下文感知 Bigram 边打捞
        if lexicon.bigram_count() > 0 && n > 6 {
            rescue_pruned_edges_with_bigrams(input, &spans_at, lexicon, &mut edges_from, true);
        }

        // 3. T9 简拼（声母/首字母）召回与句尾不完整音节前缀补全
        //    完整音节锁（如 `ni`）仍禁止简拼跨越；声母前缀锁（如 `w`/`s`/`n`/`zh`）则将起始声母约束为该锁并放行简拼与前缀补全。
        let bytes = input.as_bytes();
        let blocked_for_start = |pos: usize| -> bool {
            locked_syllables.iter().any(|(&ls, &(le, ref syl))| {
                if ls == pos {
                    !crate::t9::is_t9_initial_prefix_lock(crate::pinyin::canonical_syllable(syl))
                } else {
                    ls < pos && pos < le
                }
            })
        };
        let initial_lock_at = |pos: usize| -> Option<(usize, &str)> {
            locked_syllables.get(&pos).and_then(|(le, syl)| {
                let canon = crate::pinyin::canonical_syllable(syl);
                crate::t9::is_t9_initial_prefix_lock(canon).then_some(((*le).min(n), canon))
            })
        };
        let overlaps_other_lock = |origin: usize, s: usize, e: usize| -> bool {
            locked_syllables.iter().any(|(&ls, &(le, _))| {
                if ls == origin {
                    return false;
                }
                s < le && e > ls
            })
        };
        for start_pos in 0..n {
            if !crate::t9::is_t9_digit(bytes[start_pos]) {
                continue;
            }
            if blocked_for_start(start_pos) {
                continue;
            }
            let init_lock = initial_lock_at(start_pos);
            collect_t9_abbrev_edges(
                start_pos,
                input,
                locked_syllables,
                init_lock,
                full_coverable,
                has_exact_syl_at[start_pos],
                lexicon,
                &mut edges_from[start_pos],
            );

            // 3.1 句尾不完整单音节前缀补全（如输入 `9466` 尚未敲完 `zhong` 的末键 `4`，依然出「中/重/种」；
            //     或在声母锁 `zh` 后继续敲 `66` 时，仅补全以 `zh` 开头的音节前缀）
            let tail_len = n - start_pos;
            let min_end_ok = init_lock.map_or(true, |(le, _)| n >= le);
            if (2..=5).contains(&tail_len)
                && min_end_ok
                && !bytes[start_pos..n].contains(&b'\'')
                && !overlaps_other_lock(start_pos, start_pos, n)
                && !spans_at[start_pos]
                    .iter()
                    .any(|sp| sp.fuzzy_penalty == 0.0 && sp.end == n)
            {
                let pref_syls = crate::t9::prefix_syllables_for_digits(&input[start_pos..n]);
                if !pref_syls.is_empty() {
                    let take_inc = if start_pos == 0 { 24 } else { 6 };
                    let inc_char_penalty = if start_pos == 0 { 1.25 } else { 2.85 };
                    let mut best: Vec<(f32, u32, &'static str)> = Vec::new();
                    let mut checked = 0usize;
                    for &syl in pref_syls.iter() {
                        if let Some((_, prefix)) = init_lock {
                            if !syl.starts_with(prefix) {
                                continue;
                            }
                        }
                        if checked >= 16 {
                            break;
                        }
                        checked += 1;
                        for id in lexicon.syllable_trie().exact_lookup(syl).iter().take(6) {
                            let entry = lexicon.entry(id);
                            if entry.syllable_count() == 1 && entry.text().chars().count() == 1 {
                                best.push((entry.cost(), id, syl));
                            }
                        }
                    }
                    best.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let mut pushed = 0usize;
                    for (cost, id, syl) in best {
                        if pushed >= take_inc {
                            break;
                        }
                        let entry = lexicon.entry(id);
                        let text = entry.text();
                        if !edges_from[start_pos]
                            .iter()
                            .any(|e| e.end == n && e.text == text)
                        {
                            edges_from[start_pos].push(LatticeEdge {
                                start: start_pos,
                                end: n,
                                text: text.to_string(),
                                code_key: syl.to_string(),
                                kind: EdgeKind::ChineseChar,
                                base_cost: cost + inc_char_penalty,
                                domain: entry.domain(),
                                syllable_count: 1,
                                is_fuzzy: false,
                                pronunciation_hint: None,
                            });
                            pushed += 1;
                        }
                    }
                }
            }
        }

        // 4. 个人词库自定义整词召回（跨全拼与九宫格共享个人自造词）：
        //    严格校验显式 `'` 分词边界与所有已锁定音节/声母前缀，绝不越过用户明确指定的分词，也不因兼容锁定而误关召回
        if !user_dict.records.is_empty() {
            let clean_digits: String = input
                .bytes()
                .filter(|&b| crate::t9::is_t9_digit(b))
                .map(|b| b as char)
                .collect();
            if clean_digits.len() >= 2 {
                for rec in user_dict.t9_matching_records(&clean_digits, 8) {
                    let Some(aligned_code_key) = crate::t9::validate_t9_user_record_alignment(
                        input,
                        &rec.code_key,
                        rec.syllable_code.as_deref(),
                        &rec.text,
                        lexicon,
                        locked_syllables,
                    ) else {
                        continue;
                    };
                    if !edges_from[0]
                        .iter()
                        .any(|e| e.end == n && e.text == rec.text)
                    {
                        let syl_cnt = rec.text.chars().count().max(1);
                        // 仅在多次主动选词（或自造生词无高频重码竞争）时压低代价，
                        // 避免单次语境改选（如某上文下选了一次「拿包」）在无关上文下强行压过「那般」
                        let user_edge_cost = if rec.explicit_count >= 2 || rec.commit_count >= 3 {
                            9.5
                        } else {
                            11.5
                        };
                        edges_from[0].push(LatticeEdge {
                            start: 0,
                            end: n,
                            text: rec.text.clone(),
                            code_key: aligned_code_key,
                            kind: if syl_cnt == 1 {
                                EdgeKind::ChineseChar
                            } else {
                                EdgeKind::ChineseWord
                            },
                            base_cost: user_edge_cost,
                            domain: DomainTag::General,
                            syllable_count: syl_cnt,
                            is_fuzzy: false,
                            pronunciation_hint: None,
                        });
                    }
                }
            }
        }

        // 5. 隔音符 `'` 零代价跳过边与兜底单字节推进边
        for start_pos in 0..n {
            if bytes[start_pos] == b'\'' {
                edges_from[start_pos].push(LatticeEdge {
                    start: start_pos,
                    end: start_pos + 1,
                    text: String::new(),
                    code_key: "'".to_string(),
                    kind: EdgeKind::EnglishRaw,
                    base_cost: 0.0,
                    domain: DomainTag::General,
                    syllable_count: 0,
                    is_fuzzy: false,
                    pronunciation_hint: None,
                });
                continue;
            }
            if edges_from[start_pos].is_empty() {
                let ch = input[start_pos..].chars().next().unwrap();
                let end_pos = start_pos + ch.len_utf8();
                edges_from[start_pos].push(LatticeEdge {
                    start: start_pos,
                    end: end_pos,
                    text: ch.to_string(),
                    code_key: ch.to_string(),
                    kind: EdgeKind::EnglishRaw,
                    base_cost: 14.0,
                    domain: DomainTag::General,
                    syllable_count: 1,
                    is_fuzzy: false,
                    pronunciation_hint: None,
                });
            }
        }

        Self {
            input: input.to_string(),
            edges_from,
            shuangpin: ShuangpinScheme::None,
            uppercase_english: vec![false; n],
        }
    }

    /// `input[start..end]` 是否与任一大写英文 token 相交（不补中文同音单字/拆前缀单字）。
    pub(crate) fn range_in_uppercase_english(&self, start: usize, end: usize) -> bool {
        if start >= end {
            return false;
        }
        self.uppercase_english
            .get(start..end)
            .is_some_and(|mask| mask.iter().any(|&v| v))
    }
}

/// 在 `abbrev_trie` 上按九宫格数字键有界 DFS，召回 T9 单键高频单字与 2–6 键首字母简拼词条（如 `976 -> 为什么`、`64 -> 你好`）
///
/// 当 `locked_initial` 为 `Some((lock_end, prefix))`（如单字母声母 `"w"` 或双字母声母 `"zh"`/`"ch"`/`"sh"`）时，
/// 仅沿该声母首字母展开，并在双字母声母下校验词条 `syllable_key` 以该声母开头，确保点选声母筛选后仍能正常出字与续输简拼。
#[allow(clippy::too_many_arguments)]
fn collect_t9_abbrev_edges(
    start_pos: usize,
    input: &str,
    locked_syllables: &std::collections::HashMap<usize, (usize, String)>,
    locked_initial: Option<(usize, &str)>,
    full_coverable: bool,
    has_exact_syl_at_start: bool,
    lexicon: &CompiledLexicon,
    out_edges: &mut Vec<LatticeEdge>,
) {
    let n = input.len();
    let bytes = input.as_bytes();
    let max_depth = if start_pos == 0 && !full_coverable {
        (n - start_pos).min(6)
    } else if start_pos == 0 && n <= 4 {
        (n - start_pos).min(4)
    } else if !has_exact_syl_at_start {
        (n - start_pos).min(4)
    } else {
        // 长句全拼可覆盖时，中间位置仅允许深度 1 兜底，避免随机 2 键简拼干扰切分
        1
    };
    if max_depth == 0 {
        return;
    }

    let overlaps_other_lock = |s: usize, e: usize| -> bool {
        locked_syllables.iter().any(|(&ls, &(le, _))| {
            if ls == start_pos {
                return false;
            }
            s < le && e > ls
        })
    };

    let trie = lexicon.abbrev_trie();
    let mut single_chars: Vec<(f32, u32, u8)> = Vec::new();
    // 按匹配长度分桶保存候选词 `(cost, entry_id, end_pos)`，统一截断避免单一字母占满配额
    let mut multi_by_len: [Vec<(f32, u32, usize)>; 7] = Default::default();
    let mut budget = 256usize;
    let first_span_len = locked_initial
        .map(|(le, _)| le.saturating_sub(start_pos).max(1))
        .unwrap_or(1);
    let required_prefix = locked_initial.map(|(_, p)| p);

    #[allow(clippy::too_many_arguments)]
    fn dfs(
        pos: usize,
        depth: usize,
        max_depth: usize,
        node: u32,
        start_pos: usize,
        first_span_len: usize,
        required_prefix: Option<&str>,
        bytes: &[u8],
        trie: ime_lexicon::TrieView<'_>,
        lexicon: &CompiledLexicon,
        overlaps_other_lock: &dyn Fn(usize, usize) -> bool,
        budget: &mut usize,
        single_chars: &mut Vec<(f32, u32, u8)>,
        multi_by_len: &mut [Vec<(f32, u32, usize)>; 7],
    ) {
        if *budget == 0 || depth >= max_depth || pos >= bytes.len() {
            return;
        }
        let step_len = if depth == 0 { first_span_len } else { 1 };
        let next_pos = pos + step_len;
        if next_pos > bytes.len() {
            return;
        }
        if !bytes[pos..next_pos].iter().all(|&b| crate::t9::is_t9_digit(b))
            || overlaps_other_lock(start_pos, next_pos)
        {
            return;
        }
        let single_letter_buf = [required_prefix
            .and_then(|p| p.as_bytes().first().copied())
            .unwrap_or(0)];
        let letters: &[u8] = if depth == 0 && required_prefix.is_some() {
            &single_letter_buf
        } else {
            crate::t9::t9_letters_for_digit(bytes[pos])
        };
        for &letter in letters {
            if *budget == 0 || letter == 0 {
                break;
            }
            let Some(next_node) = trie.advance_node(node, std::str::from_utf8(&[letter]).unwrap_or("")) else {
                continue;
            };
            *budget -= 1;
            let next_depth = depth + 1;
            let exact = trie.exact_entries(next_node);
            if next_depth == 1 {
                let scan_cap = if required_prefix.is_some_and(|p| p.len() >= 2) {
                    64
                } else {
                    24
                };
                let mut taken = 0usize;
                for id in exact.iter().take(scan_cap) {
                    let entry = lexicon.entry(id);
                    if entry.syllable_count() != 1 {
                        continue;
                    }
                    if let Some(pref) = required_prefix {
                        if pref.len() >= 2 && !entry.syllable_key().starts_with(pref) {
                            continue;
                        }
                    }
                    single_chars.push((entry.cost(), id, letter));
                    taken += 1;
                    if taken >= 16 {
                        break;
                    }
                }
            } else if next_depth <= 6 {
                let scan_cap = if required_prefix.is_some_and(|p| p.len() >= 2) {
                    32
                } else {
                    12
                };
                let mut taken = 0usize;
                for id in exact.iter().take(scan_cap) {
                    let entry = lexicon.entry(id);
                    if entry.syllable_count() < 2 {
                        continue;
                    }
                    if let Some(pref) = required_prefix {
                        if pref.len() >= 2 && !entry.syllable_key().starts_with(pref) {
                            continue;
                        }
                    }
                    multi_by_len[next_depth].push((entry.cost(), id, next_pos));
                    taken += 1;
                    if taken >= 8 {
                        break;
                    }
                }
            }
            dfs(
                next_pos,
                next_depth,
                max_depth,
                next_node,
                start_pos,
                first_span_len,
                required_prefix,
                bytes,
                trie,
                lexicon,
                overlaps_other_lock,
                budget,
                single_chars,
                multi_by_len,
            );
        }
    }

    dfs(
        start_pos,
        0,
        max_depth,
        0,
        start_pos,
        first_span_len,
        required_prefix,
        bytes,
        trie,
        lexicon,
        &overlaps_other_lock,
        &mut budget,
        &mut single_chars,
        &mut multi_by_len,
    );

    // 1) 单键单字（如按 `9` 或锁定声母 `w`/`zh` 显示 `我/为/无/这/中`；或全拼无法覆盖时的单键兜底）
    let single_end = start_pos + first_span_len;
    if !single_chars.is_empty() && (single_end == n || !has_exact_syl_at_start) {
        single_chars.sort_by(|a, b| a.0.total_cmp(&b.0));
        let take_chars = if single_end == n {
            30
        } else if single_end == n || n <= 6 {
            6
        } else {
            3
        };
        let char_penalty = if single_end == n {
            0.5
        } else if n <= 6 {
            2.6
        } else if single_end == n {
            3.2
        } else {
            4.2
        };
        let mut pushed = 0usize;
        for (cost, id, letter) in single_chars {
            if pushed >= take_chars {
                break;
            }
            let entry = lexicon.entry(id);
            let text = entry.text();
            if !out_edges
                .iter()
                .any(|e| e.end == single_end && e.text == text)
            {
                let code_key = required_prefix
                    .map(str::to_string)
                    .unwrap_or_else(|| (letter as char).to_string());
                out_edges.push(LatticeEdge {
                    start: start_pos,
                    end: single_end,
                    text: text.to_string(),
                    code_key,
                    kind: EdgeKind::ChineseChar,
                    base_cost: cost + char_penalty,
                    domain: entry.domain(),
                    syllable_count: 1,
                    is_fuzzy: false,
                    pronunciation_hint: None,
                });
                pushed += 1;
            }
        }
    }

    // 2) 多键简拼词条（如 `976 -> 为什么`、`64 -> 你好`、`94 -> 一个/这个/中国`）
    for matched_len in 2..=max_depth.min(6) {
        let bucket = &mut multi_by_len[matched_len];
        if bucket.is_empty() {
            continue;
        }
        bucket.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut pushed = 0usize;
        for &(cost, id, end_pos) in bucket.iter() {
            let is_whole_input = start_pos == 0 && end_pos == n;
            if !is_whole_input && full_coverable && n > 4 {
                continue;
            }
            let (abbrev_penalty, take_limit) = if is_whole_input && !full_coverable {
                (1.4 + (matched_len as f32) * 0.25, 24)
            } else if is_whole_input {
                let extra = if matched_len == 2 { 2.75 } else { 5.8 + (matched_len as f32) * 0.8 };
                (extra, if matched_len == 2 { 12 } else { 6 })
            } else if !has_exact_syl_at_start {
                (2.2 + (matched_len as f32) * 0.35, 12)
            } else {
                (6.8 + (matched_len as f32) * 1.8, 4)
            };
            if pushed >= take_limit {
                break;
            }
            let entry = lexicon.entry(id);
            let text = entry.text();
            if !out_edges
                .iter()
                .any(|e| e.end == end_pos && e.text == text)
            {
                out_edges.push(LatticeEdge {
                    start: start_pos,
                    end: end_pos,
                    text: text.to_string(),
                    code_key: entry.syllable_key().to_string(),
                    kind: EdgeKind::AbbrevPinyin,
                    base_cost: cost + abbrev_penalty,
                    domain: entry.domain(),
                    syllable_count: entry.syllable_count(),
                    is_fuzzy: false,
                    pronunciation_hint: None,
                });
                pushed += 1;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_chinese_edges<'a>(
    origin_start: usize,
    curr_pos: usize,
    curr_trie_node: u32,
    depth: usize,
    accum_fuzzy: f32,
    fuzzy_syl_count: u8,
    adj_invalid_used: bool,
    adj_valid_used: bool,
    adj_consonant_attached: bool,
    adj_len2_used: bool,
    typo_correction: bool,
    t9_mode: bool,
    shuangpin: ShuangpinScheme,
    in_embedded_english: &[bool],
    input: &str,
    spans_at: &[Vec<&'a SyllableSpan>],
    lexicon: &CompiledLexicon,
    out_edges: &mut Vec<LatticeEdge>,
) {
    if depth >= 6 || curr_pos >= input.len() {
        return;
    }

    // 跳过可选的显式分隔符 `'`
    let effective_pos = if input.as_bytes()[curr_pos] == b'\'' && depth > 0 {
        curr_pos + 1
    } else {
        curr_pos
    };
    if effective_pos >= input.len() {
        return;
    }

    // 若不是首个音节，先在 Trie 中走一步分隔符 `'`；若当前节点没有后续音节分支，直接返回
    let base_node = if depth == 0 {
        curr_trie_node
    } else {
        match lexicon.syllable_trie().advance_node(curr_trie_node, "'") {
            Some(node) => node,
            None => return,
        }
    };

    let syl_count = depth + 1;
    let n = input.len();
    let is_short_single_input = n <= 4;
    // 长句 (>12 字母) 中单个词最多允许 1 处模糊音/邻键纠错；短词最多允许 2 处（单次邻键纠错每词最多 1 处）
    let max_fuzzy_syls: u8 = if n > 12 { 1 } else { 2 };
    let max_fuzzy_for_input: f32 = if adj_valid_used {
        6.0
    } else if n > 12 {
        2.4
    } else {
        3.6
    };
    /// 同行邻键误触导致“恰好敲成另一合法音节”（如 `fou->dou`、`huan->guan`）的高频词基础惩罚：
    /// 只捞回核心极高频词（2 字词 `cost < 8.4` 如「都是」，3+ 字词 `cost < 9.0` 如「没关系」）且要求 >200x 频次差，绝不误伤正常短语
    const ADJ_VALID_PENALTY: f32 = 5.4;
    /// 若同一 `[origin_start..end]` 区间已有精确多字词（如 `huangzhou`「黄州」、`zhuhuan`「朱鹮」、`zhonghuo`「中火」、`xiguan`「习惯」），
    /// 施加额外保护惩罚，确保原样精确词稳居首位
    const ADJ_VALID_EXACT_PROTECT: f32 = 4.0;
    /// 原串非合法音节邻键纠错（如 `duzie` 中的 `zie->xie` 产出「读写」）若与同区间已存在的精确词（`du'zi'e`「肚子饿」、`zi'ang`「子昂」）重合，
    /// 施加保护惩罚，确保用户明确敲出的精确词不被邻键误触边反超
    const ADJ_INVALID_EXACT_PROTECT: f32 = 3.5;

    for &sp in &spans_at[effective_pos] {
        // 已使用「合法音节 -> 邻键合法音节」纠错的词条，后续音节只允许精确匹配，防止组合爆炸与多重失真
        if adj_valid_used && sp.origin != SpanOrigin::Exact {
            continue;
        }
        let is_adj_invalid = sp.origin == SpanOrigin::AdjacentInvalid;
        if is_adj_invalid && adj_invalid_used {
            continue;
        }
        let new_fuzzy = accum_fuzzy + sp.fuzzy_penalty;
        let new_fuzzy_syls = fuzzy_syl_count + u8::from(sp.fuzzy_penalty > 0.0);
        if new_fuzzy > max_fuzzy_for_input || new_fuzzy_syls > max_fuzzy_syls {
            continue;
        }
        let new_adj_invalid = adj_invalid_used || is_adj_invalid;
        let sp_raw = &input[sp.start..sp.end];
        let sp_is_len2_adj = is_adj_invalid && sp_raw.len() == 2;
        let new_adj_len2 = adj_len2_used || sp_is_len2_adj;
        let sp_consonant_attached = is_adj_invalid
            && sp_raw.len() >= 3
            && ((crate::pinyin::is_valid_or_alias_syllable(&sp_raw[..sp_raw.len() - 1])
                && crate::pinyin::is_pinyin_initial_consonant(sp_raw.as_bytes()[sp_raw.len() - 1]))
                || (crate::pinyin::is_pinyin_initial_consonant(sp_raw.as_bytes()[0])
                    && crate::pinyin::is_valid_or_alias_syllable(&sp_raw[1..])));
        let new_adj_consonant_attached = adj_consonant_attached || sp_consonant_attached;

        // 在 Trie 上直接推进一个音节，若词库中根本不存在以该音节序列为前缀的词条，立即剪枝！
        if let Some(next_node) = lexicon.syllable_trie().advance_node(base_node, &sp.syllable) {
            let hit_ids = lexicon.syllable_trie().exact_entries(next_node);
            let raw_span = &input[origin_start..sp.end];
            let splits_single_syl =
                syl_count >= 2 && crate::pinyin::is_unapostrophed_single_syllable(raw_span);
            // 无隔音符强拆合法单音节惩罚（如 `jie -> ji'e 饥饿`、`yue -> yu'e 余额`、`tuan -> tu'an 图案`）：
            // 适度回补词库构建期对双音节词预扣的长度加成，使高频单音节字（接/解…、越/月/约/乐、先/现、团）稳居前排，
            // 同时让常用拆分词（饥饿、余额、西安、提案、企鹅）保留在靠后的合理位置而不被挤没；
            // 用户显式输入 `ji'e`、`yu'e`、`xi'an` 时包含 `'`，`splits_single_syl` 为 false，零惩罚。
            const SINGLE_SYLLABLE_SPLIT_PENALTY: f32 = 0.70;
            if !hit_ids.is_empty() && !(splits_single_syl && new_fuzzy > 0.0) {
                let is_invalid_typo_single = syl_count == 1
                    && matches!(sp.origin, SpanOrigin::AdjacentInvalid | SpanOrigin::OrderTypo);
                // 长句中形如「完整音节 + 单辅音」（如点选删改中的 `ta'm`）或「单辅音 + 完整音节」（如改写首音节中的 `w'hao`）
                // 的非法子串与正常单字母简拼/原位改写高度歧义：仅允许参与高频多字词匹配（如 `sgui -> shui'bu'zhao`、`xir -> xie'xie`），
                // 不生成孤立单字纠错边，也不匹配生僻词（如 `tam'zai -> 瘫在`）去吞并相邻的单字母声母
                let consonant_attached_adj_single =
                    is_invalid_typo_single && sp_consonant_attached && n > 6;
                // 2 字母非法邻键（如 `hs`、`gs`、`ks`、`lr`）与双字母简拼高度重合：
                // 单字纠错仅允许出现在长串句尾虚词位（如 `chifanlr -> 吃饭了`），句首与句中绝不发孤立单字边去抢占「还是/公司/开始」简拼！
                let blocked_len2_adj_single =
                    is_invalid_typo_single && sp_is_len2_adj && !(sp.end == n && origin_start >= 4);
                let take_limit = if t9_mode {
                    if syl_count == 1 {
                        if adj_valid_used || consonant_attached_adj_single || blocked_len2_adj_single {
                            0
                        } else if new_fuzzy > 0.0 {
                            if n > 6 { 0 } else { 2 }
                        } else if n > 6 {
                            8
                        } else if n > 4 {
                            12
                        } else {
                            20
                        }
                    } else if adj_valid_used {
                        2
                    } else if new_fuzzy > 0.0 {
                        if n > 8 { 1 } else { 3 }
                    } else if n > 8 {
                        6
                    } else {
                        8
                    }
                } else if syl_count == 1 {
                    if adj_valid_used || consonant_attached_adj_single || blocked_len2_adj_single {
                        0
                    } else if is_invalid_typo_single {
                        // 原串本身不是合法音节（如 `tamenfuomeishi` 的 `fuo->duo`、`jintianhso` 的 `hso->hao`、`chifanlr` 的 `lr->le`）：
                        // 即使在长句中也保留前 3 个高频纠错单字，避免因单字无多字搭配而退化为碎片
                        3
                    } else if new_fuzzy > 0.0 {
                        // 长句中绝不用模糊音单字去拼凑碎片；短输入时最多保留前 3 个高频模糊单字
                        if n > 6 { 0 } else { 3 }
                    } else if n > 6 {
                        // 句首与句中统一保留前 8 个高频单字（覆盖「补/省/盖/钱/区/饭/娃/账」等常用实词单字，避免句首单字动词被截断；其余低频动词由 RC3 按词库搭配打捞）
                        8
                    } else {
                        24
                    }
                } else if adj_valid_used {
                    2
                } else if new_fuzzy > 0.0 {
                    if n > 8 { 2 } else { 4 }
                } else if n > 8 {
                    6
                } else {
                    12
                };
                // 多音节词条的纠错惩罚校准到 AIMELX03 百万词尺度（`cost < 13.8`，对应 `wt >= ~2500`，涵盖「趁现在」「豪绅」「公家」「分账」）：
                // 当起始位置已存在精确多音节词条，或同一词累计了 2 次以上模糊音替换时，不给模糊音打折，杜绝「呈现再爱」「辞工甲方的」「骑缝章」反超精确输入
                let has_common_exact_word_at_origin = new_fuzzy > 0.0
                    && out_edges
                        .iter()
                        .any(|e| !e.is_fuzzy && e.syllable_count >= 2 && e.base_cost < 13.6);
                let has_common_exact_same_span = adj_valid_used
                    && out_edges.iter().any(|e| {
                        !e.is_fuzzy && e.end == sp.end && e.syllable_count >= 2
                    });
                let has_exact_same_span_for_adj_invalid = new_adj_invalid
                    && out_edges.iter().any(|e| {
                        !e.is_fuzzy && e.end == sp.end && e.syllable_count >= 2
                    });
                let effective_fuzzy = if adj_valid_used {
                    ADJ_VALID_PENALTY
                        + if has_common_exact_same_span {
                            ADJ_VALID_EXACT_PROTECT
                        } else {
                            0.0
                        }
                } else if syl_count >= 2 {
                    let base_eff = if new_fuzzy_syls >= 2 {
                        new_fuzzy * 1.45
                    } else if has_common_exact_word_at_origin || new_fuzzy >= 3.0 {
                        new_fuzzy * 1.15
                    } else {
                        new_fuzzy * 0.75
                    };
                    base_eff
                        + if has_exact_same_span_for_adj_invalid {
                            ADJ_INVALID_EXACT_PROTECT
                        } else {
                            0.0
                        }
                } else if is_short_single_input {
                    // 单音节短输入时提高模糊音单字惩罚（约需 36x 以上字频差），确保精确同音常用字（如 `si` 的「四/死/思/似/斯/司」）
                    // 排在模糊纠错单字（如 `shi` 的「是」）之前，同时仍高于生僻字
                    if is_invalid_typo_single {
                        new_fuzzy
                            + if has_exact_same_span_for_adj_invalid {
                                ADJ_INVALID_EXACT_PROTECT
                            } else {
                                0.0
                            }
                    } else {
                        new_fuzzy * 2.25
                    }
                } else {
                    new_fuzzy
                        + if has_exact_same_span_for_adj_invalid {
                            ADJ_INVALID_EXACT_PROTECT
                        } else {
                            0.0
                        }
                };
                let split_penalty = if splits_single_syl {
                    SINGLE_SYLLABLE_SPLIT_PENALTY
                } else {
                    0.0
                };

                let scan_cap = hit_ids.len().min(24);
                let len2_adj_single =
                    syl_count == 1 && is_adj_invalid && (sp.end - sp.start) == 2;
                let adj_valid_cost_cap = if syl_count >= 3 { 9.0 } else { 8.4 };
                for (idx, id) in hit_ids.iter().take(scan_cap).enumerate() {
                    let entry = lexicon.entry(id);
                    let raw_cost = entry.cost();
                    let entry_cost = if new_fuzzy == 0.0 && syl_count >= 2 {
                        calibrated_exact_word_cost(lexicon, entry.text(), syl_count, raw_cost)
                    } else {
                        raw_cost
                    };
                    if adj_valid_used && entry_cost >= adj_valid_cost_cap {
                        continue;
                    }
                    if len2_adj_single && entry_cost >= 7.5 {
                        continue;
                    }
                    if new_adj_len2 && syl_count >= 2 && entry_cost >= 11.0 {
                        continue;
                    }
                    if new_adj_consonant_attached && n > 6 && entry_cost >= 12.0 {
                        continue;
                    }
                    if idx >= take_limit {
                        // 封闭类语法单字（数词/常见度量衡单字，如 `qi` 的第 6 字「七」、`ling` 的第 7 字「零」、`jin` 的「斤」、`mu` 的「亩」）、
                        // 双音节复合数词（如 `qishi` 的第 7 词「七十」）、以及被词库静态低频占位（`w <= 30`）但受统计二元语法显著佐证的真实词条
                        // 在长句中不因原始静态位次被提前剪枝
                        let keep_closed = new_fuzzy == 0.0
                            && ((syl_count == 1 && is_closed_numeral_or_measure_char(entry.text()))
                                || (syl_count == 2 && is_closed_compound_numeral(entry.text()))
                                || (syl_count >= 2 && entry_cost + 1.5 < raw_cost));
                        if !keep_closed {
                            continue;
                        }
                    }
                    let rare_fuzzy_extra = if !adj_valid_used
                        && has_common_exact_word_at_origin
                        && syl_count >= 3
                        && entry_cost >= 14.8
                    {
                        2.5
                    } else {
                        0.0
                    };
                    out_edges.push(LatticeEdge {
                        start: origin_start,
                        end: sp.end,
                        text: entry.text().to_string(),
                        code_key: entry.syllable_key().to_string(),
                        kind: if syl_count >= 2 {
                            EdgeKind::ChineseWord
                        } else {
                            EdgeKind::ChineseChar
                        },
                        base_cost: entry_cost
                            + effective_fuzzy
                            + rare_fuzzy_extra
                            + split_penalty,
                        domain: entry.domain(),
                        syllable_count: syl_count,
                        is_fuzzy: new_fuzzy > 0.0,
                        pronunciation_hint: None,
                    });
                }
            }

            collect_chinese_edges(
                origin_start,
                sp.end,
                next_node,
                syl_count,
                new_fuzzy,
                new_fuzzy_syls,
                new_adj_invalid,
                adj_valid_used,
                new_adj_consonant_attached,
                new_adj_len2,
                typo_correction,
                t9_mode,
                shuangpin,
                in_embedded_english,
                input,
                spans_at,
                lexicon,
                out_edges,
            );
        }

        // Class 2: 同行横向邻键误触恰好敲成另一合法音节（如 `womenfoushizhongguoren` 的 `fou->dou`、
        // `meihuanxi` 的 `huan->guan`、`dianmao` 的 `mao->nao`）：
        // 仅在 0 先前模糊步、串长 ≥ 6 且目标形成高频多字词（`syl_count >= 2`, `cost < 11.2`）时按需走 Trie 探测，
        // 既避免在 spans_at 中引入组合爆炸，又对同区间已有常用精确词施加保护惩罚。
        if typo_correction
            && !adj_invalid_used
            && !adj_valid_used
            && accum_fuzzy == 0.0
            && sp.origin == SpanOrigin::Exact
            && (sp.end - sp.start) >= 2
            && n >= 6
            && !in_embedded_english
                .get(sp.start..sp.end)
                .is_some_and(|sl| sl.iter().any(|&v| v))
        {
            for &nb_syl in lookup_adjacent_valid_horizontal(&sp.syllable) {
                let Some(nb_node) = lexicon.syllable_trie().advance_node(base_node, nb_syl) else {
                    continue;
                };
                if syl_count >= 2 {
                    let hit_ids = lexicon.syllable_trie().exact_entries(nb_node);
                    let raw_span = &input[origin_start..sp.end];
                    let splits_single_syl =
                        crate::pinyin::is_unapostrophed_single_syllable(raw_span);
                    if !hit_ids.is_empty() && !splits_single_syl {
                        let has_common_exact_same_span = out_edges.iter().any(|e| {
                            !e.is_fuzzy && e.end == sp.end && e.syllable_count >= 2
                        });
                        let pen = ADJ_VALID_PENALTY
                            + if has_common_exact_same_span {
                                ADJ_VALID_EXACT_PROTECT
                            } else {
                                0.0
                            };
                        let adj_valid_cost_cap = if syl_count >= 3 { 9.0 } else { 8.4 };
                        for id in hit_ids.iter().take(2) {
                            let entry = lexicon.entry(id);
                            if entry.cost() >= adj_valid_cost_cap {
                                continue;
                            }
                            out_edges.push(LatticeEdge {
                                start: origin_start,
                                end: sp.end,
                                text: entry.text().to_string(),
                                code_key: entry.syllable_key().to_string(),
                                kind: EdgeKind::ChineseWord,
                                base_cost: entry.cost() + pen,
                                domain: entry.domain(),
                                syllable_count: syl_count,
                                is_fuzzy: true,
                                pronunciation_hint: None,
                            });
                        }
                    }
                }
                collect_chinese_edges(
                    origin_start,
                    sp.end,
                    nb_node,
                    syl_count,
                    ADJ_VALID_PENALTY,
                    1,
                    false,
                    true,
                    false,
                    false,
                    typo_correction,
                    t9_mode,
                    shuangpin,
                    in_embedded_english,
                    input,
                    spans_at,
                    lexicon,
                    out_edges,
                );
            }
        }
    }

    // 多音节词末尾不完整音节/声母补全（如 `keyiyouhuadedif` 中的 `di` + `f` -> `地方`，`zenm` -> `怎么`，`weishenm` -> `为什么`，`zenmy` -> `怎么样`）
    // 注意：若 `input[origin_start..n]` 本身已是单个合法完整音节（如 `qun`、`fan`、`zhuang`），绝不能将其韵尾（如 `qun` 中的 `n`）拆成第 2 个半音节去补全出「去年」等双字词！
    let whole_slice_lower = input[origin_start..n].to_ascii_lowercase();
    let whole_slice_is_single_syl = crate::pinyin::is_valid_or_alias_syllable(&whole_slice_lower);
    // 双拼模式跳过：剩余按键是双拼键位而非全拼字母片段（如小鹤 `bwzj` 的 `zj` 已是完整音节 zan，
    // 若按全拼半音节/双首字母补全会把 `zj` 当成 z+j 造出「被自己/被追究」压过精确词「被赞」）。
    if shuangpin == ShuangpinScheme::None
        && depth >= 1
        && accum_fuzzy == 0.0
        && effective_pos < n
        && !whole_slice_is_single_syl
    {
        let rem_tail = &input[effective_pos..n];
        if rem_tail.len() <= 5 && rem_tail.bytes().all(|b| b.is_ascii_lowercase()) {
            let tail_is_valid_syl = crate::pinyin::is_valid_syllable(rem_tail);
            let whole_slice_is_en = !lexicon
                .english_trie()
                .exact_lookup(&whole_slice_lower)
                .is_empty();
            let inc_penalty = if whole_slice_is_en {
                2.8
            } else if !tail_is_valid_syl {
                0.95
            } else {
                1.55
            };
            // 句尾已是完整音节（如 `zhongli` 的 `li`、`shima` 的 `ma`、`youjia` 的 `jia`、`renshe` 的 `she`）时：
            // 1) 若该完整音节本身已能与前文构成常用词（`AIMELX03` 代价 `< 12.6`，对应原词频 `>= ~9000`，
            //    如 `youjia` -> 油价、`xuji` -> 续集、`lingxia` -> 零下、`renshe` -> 人设、`shijia` -> 施加/是假），
            //    绝不再将其当作“未输完的半截音节”去扩展出 `you'jian`（邮件）、`ren'shen`（人身）等跨音节干扰项；
            // 2) 仅当原样完整音节无常用词（如 `zhonggu` 仅有生僻/低频词「中古」`cost ≈ 13.45`）且补全音节最多只多 1 个尾字母
            //    且补全词显著高频（如 `gu` -> `guo` 补全「中国」）时才允许补全。
            let exact_best_cost = if tail_is_valid_syl {
                lexicon
                    .syllable_trie()
                    .advance_node(base_node, rem_tail)
                    .and_then(|nd| lexicon.syllable_trie().exact_entries(nd).first())
                    .map(|id| lexicon.entry(id).cost())
            } else {
                None
            };
            let allow_tail_completion = if !tail_is_valid_syl {
                true
            } else {
                exact_best_cost.is_none_or(|best| best >= 12.6)
            };
            if allow_tail_completion {
                // 句尾已是完整合法音节时，判断该尾音节自身是否存在常用单字（cost < 11.5，排除极罕见方言音节如 `dia`）：
                // - 2 音节完整输入（`wo'wa`、`ta'wa`、`ni'che`）且尾音节本身是常规音节时，只允许极高频词（`cal_cost < 8.8`，
                //   如 `zhonggu -> 中国`、`xianza -> 现在`）借 +1 字母补全预测，防止中低频词（`我玩`/`塔外`/`塔湾`）劫持；
                // - 3+ 音节输入中途（`shizhongxi -> 市中心`、`baiwuliaola -> 百无聊赖`、`chongdianba -> 充电宝`）
                //   仍保留原有温和惩罚，避免打断多字词未输完预测。
                let tail_has_common_char = tail_is_valid_syl
                    && lexicon
                        .syllable_trie()
                        .advance_node(0, rem_tail)
                        .and_then(|nd| lexicon.syllable_trie().exact_entries(nd).first())
                        .is_some_and(|id| lexicon.entry(id).cost() < 11.5);
                let prefix_limit = if tail_is_valid_syl { 3 } else { 8 };
                for id in collect_syllable_prefix_entries(lexicon, base_node, rem_tail, false, prefix_limit) {
                    let entry = lexicon.entry(id);
                    let cal_cost = calibrated_exact_word_cost(
                        lexicon,
                        entry.text(),
                        entry.syllable_count(),
                        entry.cost(),
                    );
                    if tail_is_valid_syl {
                        let last_syl_len = entry
                            .syllables()
                            .next_back()
                            .map(|s| s.len())
                            .unwrap_or(0);
                        if last_syl_len > rem_tail.len() + 1 {
                            continue;
                        }
                        if syl_count == 2 && tail_has_common_char && cal_cost >= 8.8 {
                            continue;
                        }
                        if exact_best_cost.is_some_and(|best| cal_cost + 3.2 >= best) {
                            continue;
                        }
                    }
                    let extra_valid_tail_pen = if tail_is_valid_syl
                        && cal_cost >= 8.8
                        && exact_best_cost.is_none_or(|best| best >= 14.5)
                    {
                        2.6
                    } else {
                        0.0
                    };
                    out_edges.push(LatticeEdge {
                        start: origin_start,
                        end: n,
                        text: entry.text().to_string(),
                        code_key: entry.syllable_key().to_string(),
                        kind: EdgeKind::ChineseWord,
                        base_cost: cal_cost + inc_penalty + extra_valid_tail_pen,
                        domain: entry.domain(),
                        syllable_count: syl_count,
                        is_fuzzy: false,
                        pronunciation_hint: None,
                    });
                }
            }
            if rem_tail.len() == 2 && !tail_is_valid_syl && !whole_slice_is_en && syl_count + 1 <= 6 {
                for id in collect_two_initial_tail_entries(
                    lexicon,
                    base_node,
                    &rem_tail[0..1],
                    &rem_tail[1..2],
                    6,
                ) {
                    let entry = lexicon.entry(id);
                    out_edges.push(LatticeEdge {
                        start: origin_start,
                        end: n,
                        text: entry.text().to_string(),
                        code_key: entry.syllable_key().to_string(),
                        kind: EdgeKind::ChineseWord,
                        base_cost: entry.cost() + 1.35,
                        domain: entry.domain(),
                        syllable_count: syl_count + 1,
                        is_fuzzy: false,
                        pronunciation_hint: None,
                    });
                }
            }
        }
    }

    // 双拼句尾孤立键（奇数键）的词级补全：最后一键可能是下一个音节的声母（如小鹤 `wom` = wo + m(men)
    // -> 我们、`nid` -> 你的、`nihcm` = ni + hao + m(ma) -> 你好吗）。已完整匹配的音节沿 Trie 走到
    // `base_node`，再按该键对应的声母补出「整音节 + 声母」的完整多音节词；只接受音节数恰好为
    // `syl_count` 的词条，避免把没敲过的后续音节也带出来。
    // 注：必须与上面全拼半音节补全分开，双拼按键不是全拼字母片段（如 `bwzj` 的 `zj` 已是完整音节 zan）。
    if shuangpin != ShuangpinScheme::None
        && depth >= 1
        && accum_fuzzy == 0.0
        && effective_pos + 1 == n
    {
        let tail_key = input.as_bytes()[effective_pos];
        if tail_key.is_ascii_lowercase() {
            if let Some(initial) = shuangpin.initial_for_key(tail_key) {
                for id in collect_syllable_prefix_entries(lexicon, base_node, initial, false, 12) {
                    let entry = lexicon.entry(id);
                    if entry.syllable_count() != syl_count {
                        continue;
                    }
                    let cal_cost = calibrated_exact_word_cost(
                        lexicon,
                        entry.text(),
                        entry.syllable_count(),
                        entry.cost(),
                    );
                    out_edges.push(LatticeEdge {
                        start: origin_start,
                        end: n,
                        text: entry.text().to_string(),
                        code_key: entry.syllable_key().to_string(),
                        kind: EdgeKind::ChineseWord,
                        base_cost: cal_cost + 1.45,
                        domain: entry.domain(),
                        syllable_count: syl_count,
                        is_fuzzy: false,
                        pronunciation_hint: None,
                    });
                }
            }
        }
    }
}

/// 在 `syllable_trie` 中从 `start_node` 出发沿不完整音节前缀 `prefix_slice` 前进，
/// 收集其当前音节子树（不跨越下一个 `'`）中按 `cost` 升序排列的前 `limit` 个词条 ID。
fn collect_syllable_prefix_entries(
    lexicon: &CompiledLexicon,
    start_node: u32,
    prefix_slice: &str,
    include_self: bool,
    limit: usize,
) -> Vec<u32> {
    let syllable_trie = lexicon.syllable_trie();
    let Some(p_node) = syllable_trie.advance_node(start_node, prefix_slice) else {
        return Vec::new();
    };
    let mut stack = vec![(p_node, 0u8)];
    let mut cands: Vec<(f32, u32)> = Vec::new();
    while let Some((node_idx, depth)) = stack.pop() {
        let node = syllable_trie.node(node_idx);
        if depth > 0 || include_self {
            for id in node.exact_entries() {
                let entry = lexicon.entry(id);
                let cost = calibrated_exact_word_cost(
                    lexicon,
                    entry.text(),
                    entry.syllable_count(),
                    entry.cost(),
                );
                cands.push((cost, id));
            }
        }
        if depth < 5 {
            for (ch, child_idx) in node.transitions() {
                if ch.is_ascii_lowercase() {
                    stack.push((child_idx, depth + 1));
                }
            }
        }
    }
    cands.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    cands.dedup_by_key(|&mut (_, id)| id);
    cands.into_iter().take(limit).map(|(_, id)| id).collect()
}

/// 收集末尾连续两个声母（如 `zenmy` 中的 `m` + `y`、`shurf` 中的 `r` + `f`）对应的词条 ID
fn collect_two_initial_tail_entries(
    lexicon: &CompiledLexicon,
    start_node: u32,
    c1: &str,
    c2: &str,
    limit: usize,
) -> Vec<u32> {
    let syllable_trie = lexicon.syllable_trie();
    let Some(p1) = syllable_trie.advance_node(start_node, c1) else {
        return Vec::new();
    };
    let mut stack1 = vec![(p1, 0u8)];
    let mut after_sep_nodes = Vec::new();
    while let Some((node_idx, d)) = stack1.pop() {
        let node = syllable_trie.node(node_idx);
        if let Some(sep_child) = node.find_child(b'\'') {
            after_sep_nodes.push(sep_child);
        }
        if d < 5 {
            for (ch, child_idx) in node.transitions() {
                if ch.is_ascii_lowercase() {
                    stack1.push((child_idx, d + 1));
                }
            }
        }
    }
    let mut cands: Vec<(f32, u32)> = Vec::new();
    for sep_node in after_sep_nodes {
        for id in collect_syllable_prefix_entries(lexicon, sep_node, c2, true, limit) {
            cands.push((lexicon.entry(id).cost(), id));
        }
    }
    cands.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    cands.dedup_by_key(|&mut (_, id)| id);
    cands.into_iter().take(limit).map(|(_, id)| id).collect()
}

/// 收集从 `start_node` 起以单字母声母 `first_c` 起始且后接分隔符 `'` 的所有 Trie 节点（用于 `zme` -> 怎么、`zenmban` -> 怎么办）
fn collect_first_initial_sep_nodes(
    lexicon: &CompiledLexicon,
    start_node: u32,
    first_c: &str,
) -> Vec<u32> {
    let syllable_trie = lexicon.syllable_trie();
    let Some(p0) = syllable_trie.advance_node(start_node, first_c) else {
        return Vec::new();
    };
    let mut stack = vec![(p0, 0u8)];
    let mut sep_nodes = Vec::new();
    while let Some((node_idx, d)) = stack.pop() {
        let node = syllable_trie.node(node_idx);
        if let Some(sep_child) = node.find_child(b'\'') {
            sep_nodes.push(sep_child);
        }
        if d < 5 {
            for (ch, child_idx) in node.transitions() {
                if ch.is_ascii_lowercase() {
                    stack.push((child_idx, d + 1));
                }
            }
        }
    }
    sep_nodes
}

#[allow(clippy::too_many_arguments)]
fn collect_chinese_edges_from_sep<'a>(
    origin_start: usize,
    curr_pos: usize,
    sep_node: u32,
    depth: usize,
    base_penalty: f32,
    shuangpin: ShuangpinScheme,
    input: &str,
    spans_at: &[Vec<&'a SyllableSpan>],
    lexicon: &CompiledLexicon,
    out_edges: &mut Vec<LatticeEdge>,
) {
    let syl_count = depth + 1;
    for &sp in &spans_at[curr_pos] {
        if sp.fuzzy_penalty > 0.0 {
            continue;
        }
        let Some(next_node) = lexicon.syllable_trie().advance_node(sep_node, &sp.syllable) else {
            continue;
        };
        let hit_ids = lexicon.syllable_trie().exact_entries(next_node);
        for id in hit_ids.iter().take(6) {
            let entry = lexicon.entry(id);
            let cal_cost =
                calibrated_exact_word_cost(lexicon, entry.text(), syl_count, entry.cost());
            out_edges.push(LatticeEdge {
                start: origin_start,
                end: sp.end,
                text: entry.text().to_string(),
                code_key: entry.syllable_key().to_string(),
                kind: EdgeKind::ChineseWord,
                base_cost: cal_cost + base_penalty,
                domain: entry.domain(),
                syllable_count: syl_count,
                is_fuzzy: false,
                pronunciation_hint: None,
            });
        }
        if syl_count < 6 && sp.end < input.len() {
            collect_chinese_edges(
                origin_start,
                sp.end,
                next_node,
                syl_count,
                0.0,
                0,
                false,
                false,
                false,
                false,
                false,
                false,
                shuangpin,
                &[],
                input,
                spans_at,
                lexicon,
                out_edges,
            );
        }
    }
}

#[inline]
pub(crate) fn is_pure_numeral_char(c: char) -> bool {
    matches!(
        c,
        '一' | '二' | '两' | '三' | '四' | '五' | '六' | '七' | '八' | '九' | '十'
            | '百' | '千' | '万' | '亿' | '零' | '半' | '几'
    )
}

#[inline]
fn is_closed_numeral_or_measure_char(text: &str) -> bool {
    matches!(
        text,
        "一" | "二" | "两" | "三" | "四" | "五" | "六" | "七" | "八" | "九" | "十"
            | "百" | "千" | "万" | "亿" | "零" | "半" | "几" | "每" | "各" | "第"
            | "米" | "斤" | "克" | "吨" | "亩" | "升" | "度" | "元" | "块" | "角"
            | "毛" | "分" | "倍" | "成" | "折" | "层" | "楼" | "栋" | "号" | "岁"
            | "天" | "年" | "月" | "周" | "日" | "秒" | "瓦" | "匹" | "寸" | "尺"
            | "箱" | "盒" | "袋" | "瓶" | "杯" | "碗"
    )
}

#[inline]
fn is_closed_compound_numeral(text: &str) -> bool {
    let mut chars = text.chars();
    matches!((chars.next(), chars.next(), chars.next()), (Some(a), Some(b), None) if is_pure_numeral_char(a) && is_pure_numeral_char(b))
}

/// 基于词库内置统计二元语法表（`libime` PMI Bigram）的极低频占位异常词零拷贝代价校准：
/// 上游 `rime_ice_base` 中部分地名、专名与常用实体词（如「冲绳」「柏林」「潮州」「韶关」「海南省」「曲阜」「华润」「蒜末」「软糯」）
/// 因分表导入时保留了占位权重 `1..25`（静态 `cost >= 18.0`），远低于同词库二元语法表与派生词反映的真实语料频次。
/// 对静态 `cost < 18.0` 的 99.9% 常规词条单次比较即返回（零开销）；仅对 `cost >= 18.0` 的精确多音节词条，
/// 利用 `bigram_range` 出边搭配数与通用虚词语法探针入边搭配强度将占位异常词拉回合理中频区间 `[12.85, 14.85]`。
#[inline]
pub(crate) fn calibrated_exact_word_cost(
    lexicon: &CompiledLexicon,
    text: &str,
    syl_count: usize,
    raw_cost: f32,
) -> f32 {
    if syl_count < 2 || raw_cost < 18.0 || lexicon.bigram_count() == 0 {
        return raw_cost;
    }
    const SYNTACTIC_PROBES: [&str; 12] = [
        "的", "在", "是", "了", "有", "去", "到", "和", "与", "从", "对", "很",
    ];
    let out_cnt = lexicon.bigram_range(text).len();
    let mut in_hits = 0u32;
    let mut in_sum = 0.0f32;
    for probe in SYNTACTIC_PROBES {
        let b = lexicon.bigram_bonus(probe, text);
        if b > 0.0 {
            in_hits += 1;
            in_sum += b;
        }
    }
    if out_cnt == 0 && in_hits < 2 {
        return raw_cost;
    }
    let evidence = ((out_cnt as f32).ln_1p() * 0.85)
        + (in_hits as f32 * 0.55)
        + (in_sum.min(8.0) * 0.18);
    if evidence < 1.15 {
        return raw_cost;
    }
    let len_adj = if syl_count >= 3 { 0.25 } else { 0.0 };
    let target = (14.85 - evidence.min(4.75) * 0.42 - len_adj).max(12.85);
    raw_cost.min(target)
}

/// 上下文感知二元语法与动宾离合词边打捞（RC3）：
/// 1) 词与单字分桶收集相邻精确边（每位置各保前 12 词 + 前 8 字），防止高频单字挤掉「耳钉」等多字宾语；
/// 2) 对因静态单字/双字频排名靠后而被 `take_limit` 截断的精确候选，只要与相邻边存在统计 Bigram 支撑
///    或与前序 `V了/V过/V完/V着` 组成词库真高频离合词（`cost < 12.6`），即自动接回晶格图，不再依赖硬编码单字白名单。
fn rescue_pruned_edges_with_bigrams(
    input: &str,
    spans_at: &[Vec<&SyllableSpan>],
    lexicon: &CompiledLexicon,
    edges_from: &mut [Vec<LatticeEdge>],
    t9_mode: bool,
) {
    let n = input.len();
    let long_t9 = t9_mode && n > 14;
    let word_cap = if long_t9 { 8usize } else { 12usize };
    let char_cap = if long_t9 { 5usize } else { 8usize };
    let mut incoming_words: Vec<Vec<(f32, usize, String, String)>> = vec![Vec::new(); n + 1];
    let mut incoming_chars: Vec<Vec<(f32, usize, String, String)>> = vec![Vec::new(); n + 1];
    let mut outgoing_words: Vec<Vec<(f32, String, String)>> = vec![Vec::new(); n + 1];
    let mut outgoing_chars: Vec<Vec<(f32, String)>> = vec![Vec::new(); n + 1];

    for (pos, edges) in edges_from.iter().enumerate() {
        for e in edges {
            if e.is_fuzzy || e.text.is_empty() {
                continue;
            }
            match e.kind {
                EdgeKind::ChineseWord => {
                    if !outgoing_words[pos].iter().any(|(_, t, _)| t == &e.text) {
                        outgoing_words[pos].push((e.base_cost, e.text.clone(), e.code_key.clone()));
                    }
                    if e.end <= n
                        && !incoming_words[e.end]
                            .iter()
                            .any(|(_, _, t, _)| t == &e.text)
                    {
                        incoming_words[e.end].push((
                            e.base_cost,
                            pos,
                            e.text.clone(),
                            e.code_key.clone(),
                        ));
                    }
                }
                EdgeKind::ChineseChar => {
                    if !outgoing_chars[pos].iter().any(|(_, t)| t == &e.text) {
                        outgoing_chars[pos].push((e.base_cost, e.text.clone()));
                    }
                    if e.end <= n
                        && !incoming_chars[e.end]
                            .iter()
                            .any(|(_, _, t, _)| t == &e.text)
                    {
                        incoming_chars[e.end].push((
                            e.base_cost,
                            pos,
                            e.text.clone(),
                            e.code_key.clone(),
                        ));
                    }
                }
                _ => {}
            }
        }
    }
    for b in &mut incoming_words {
        if b.len() > word_cap {
            b.sort_by(|a, b| a.0.total_cmp(&b.0));
            b.truncate(word_cap);
        }
    }
    for b in &mut outgoing_words {
        if b.len() > word_cap {
            b.sort_by(|a, b| a.0.total_cmp(&b.0));
            b.truncate(word_cap);
        }
    }
    for b in &mut incoming_chars {
        if b.len() > char_cap {
            b.sort_by(|a, b| a.0.total_cmp(&b.0));
            b.truncate(char_cap);
        }
    }
    for b in &mut outgoing_chars {
        if b.len() > char_cap {
            b.sort_by(|a, b| a.0.total_cmp(&b.0));
            b.truncate(char_cap);
        }
    }

    const CHAR_RESCUE_THRESHOLD: f32 = 0.85;
    const WORD_RESCUE_THRESHOLD: f32 = 2.20;
    let syl_trie = lexicon.syllable_trie();
    let char_take_limit = 8usize;
    let char_scan_max = if long_t9 { 18usize } else if t9_mode { 26usize } else { 32usize };
    let word_scan_max = if long_t9 { 11usize } else { 18usize };

    for start_pos in 0..n {
        if t9_mode
            && start_pos > 0
            && incoming_words[start_pos].is_empty()
            && incoming_chars[start_pos].is_empty()
        {
            continue;
        }
        // 预先检查当前起点是否存在可能触发离合动宾打捞的前驱（含直接 V+了/过/完/着、中间修饰语或时量单位），
        // 绝大多数位置均无此类前驱，可整批跳过内层 LatticeEdge 分配与多轮词库探测（行为与逐字检查完全等价）
        let has_vo_pred = incoming_words[start_pos].iter().any(|(_, _, prev, _)| {
            prev.chars().next().is_some_and(crate::decoder::is_separable_vo_verb_char)
                || crate::decoder::is_vo_intervening_mod(prev)
                || crate::decoder::is_vo_duration_unit_candidate(prev)
        }) || incoming_chars[start_pos]
            .iter()
            .any(|(_, _, prev, _)| crate::decoder::is_vo_duration_unit_candidate(prev));
        let mut to_add: Vec<LatticeEdge> = Vec::new();

        for sp in &spans_at[start_pos] {
            if sp.fuzzy_penalty > 0.0 || sp.end > n {
                continue;
            }
            let Some(nd1) = syl_trie.advance_node(0, &sp.syllable) else {
                continue;
            };
            // 1. 精确单音节汉字打捞（扫描被截断的 #take_limit .. #char_scan_max）
            let hit_ids = syl_trie.exact_entries(nd1);
            if hit_ids.len() > char_take_limit {
                let scan_end = hit_ids.len().min(char_scan_max);
                for id in hit_ids.iter().take(scan_end).skip(char_take_limit) {
                    let entry = lexicon.entry(id);
                    let text = entry.text();
                    if edges_from[start_pos]
                        .iter()
                        .chain(to_add.iter())
                        .any(|e| !e.is_fuzzy && e.end == sp.end && e.text == text)
                    {
                        continue;
                    }
                    let bigram_supported = incoming_words[start_pos].iter().any(|(_, _, prev, _)| {
                        crate::decoder::effective_bigram_bonus(lexicon, prev, text) >= CHAR_RESCUE_THRESHOLD
                    }) || incoming_chars[start_pos].iter().any(|(_, _, prev, _)| {
                        crate::decoder::effective_bigram_bonus(lexicon, prev, text) >= CHAR_RESCUE_THRESHOLD
                    }) || outgoing_words[sp.end].iter().any(|(_, next, _)| {
                        crate::decoder::effective_bigram_bonus(lexicon, text, next) >= CHAR_RESCUE_THRESHOLD
                    }) || outgoing_chars[sp.end].iter().any(|(_, next)| {
                        crate::decoder::effective_bigram_bonus(lexicon, text, next) >= CHAR_RESCUE_THRESHOLD
                    });
                    // 词库中心语素正序动宾打捞（如 `付+快递费` ← `付费`、`欠+物业费` ← `欠费`、`缴+快递费` ← `缴费`、`垫+快递费` ← `垫付+付费`）
                    let head_vo_supported = !bigram_supported
                        && text.chars().next().is_some_and(|vc| {
                            outgoing_words[sp.end].iter().any(|(_, next_text, next_code)| {
                                crate::decoder::head_morpheme_vo_support(
                                    lexicon,
                                    vc,
                                    &sp.syllable,
                                    next_text,
                                    next_code,
                                )
                                .is_some()
                            })
                        });
                    let mut cand_edge = None;
                    let vo_supported = if has_vo_pred && !bigram_supported && !head_vo_supported {
                        let tmp = LatticeEdge {
                            start: start_pos,
                            end: sp.end,
                            text: text.to_string(),
                            code_key: entry.syllable_key().to_string(),
                            kind: EdgeKind::ChineseChar,
                            base_cost: entry.cost(),
                            domain: entry.domain(),
                            syllable_count: 1,
                            is_fuzzy: false,
                            pronunciation_hint: None,
                        };
                        let has_vo_verb_at = |v_end: usize, tmp: &LatticeEdge| -> bool {
                            let by_v_word =
                                incoming_words[v_end].iter().any(|(_, _, v_prev, v_code)| {
                                    crate::decoder::separable_vo_bonus_from_code(
                                        lexicon, v_prev, v_code, tmp,
                                    ) > 0.0
                                });
                            if by_v_word {
                                return true;
                            }
                            incoming_chars[v_end].iter().any(|(_, _, v_txt, v_code)| {
                                v_txt.chars().next().is_some_and(|vc| {
                                    crate::decoder::lookup_separable_vo_bonus(
                                        lexicon,
                                        vc,
                                        v_code.trim_matches('\''),
                                        tmp,
                                    ) > 0.0
                                })
                            })
                        };
                        let ok = incoming_words[start_pos].iter().any(|(_, mod_start, prev, prev_code)| {
                            if crate::decoder::separable_vo_bonus_from_code(lexicon, prev, prev_code, &tmp) > 0.0 {
                                return true;
                            }
                            if crate::decoder::is_vo_intervening_mod(prev) && has_vo_verb_at(*mod_start, &tmp) {
                                return true;
                            }
                            // 支持 2 段时量补语打捞：`V(了) + [数词/半(+个)] + [时量单位] + O`（如 `游了+半+小时+泳`、`请了+一个+月+假`）
                            if crate::decoder::is_vo_duration_unit_candidate(prev) {
                                let by_char_quant = incoming_chars[*mod_start].iter().any(|(_, q_start, q_txt, _)| {
                                    crate::decoder::is_vo_duration_pair(q_txt, prev)
                                        && has_vo_verb_at(*q_start, &tmp)
                                });
                                if by_char_quant {
                                    return true;
                                }
                                if incoming_words[*mod_start].iter().any(|(_, q_start, q_txt, _)| {
                                    crate::decoder::is_vo_duration_pair(q_txt, prev)
                                        && has_vo_verb_at(*q_start, &tmp)
                                }) {
                                    return true;
                                }
                            }
                            false
                        }) || incoming_chars[start_pos].iter().any(|(_, mod_start, prev, _)| {
                            crate::decoder::is_vo_duration_unit_candidate(prev)
                                && (incoming_chars[*mod_start].iter().any(|(_, q_start, q_txt, _)| {
                                    crate::decoder::is_vo_duration_pair(q_txt, prev)
                                        && has_vo_verb_at(*q_start, &tmp)
                                }) || incoming_words[*mod_start].iter().any(|(_, q_start, q_txt, _)| {
                                    crate::decoder::is_vo_duration_pair(q_txt, prev)
                                        && has_vo_verb_at(*q_start, &tmp)
                                }))
                        });
                        if ok {
                            cand_edge = Some(tmp);
                        }
                        ok
                    } else {
                        false
                    };
                    if bigram_supported || head_vo_supported || vo_supported {
                        to_add.push(cand_edge.unwrap_or_else(|| LatticeEdge {
                            start: start_pos,
                            end: sp.end,
                            text: text.to_string(),
                            code_key: entry.syllable_key().to_string(),
                            kind: EdgeKind::ChineseChar,
                            base_cost: entry.cost(),
                            domain: entry.domain(),
                            syllable_count: 1,
                            is_fuzzy: false,
                            pronunciation_hint: None,
                        }));
                    }
                }
            }

            // 2. 精确双音节词打捞（长句 n > 8 且句中位置 start_pos > 0 时扫描被截断的 #6 .. #18，避免句首多词挤掉首音节单字）
            if n > 8 && start_pos > 0 && sp.end < n {
                let mut next_pos = sp.end;
                while next_pos < n && input.as_bytes()[next_pos] == b'\'' {
                    next_pos += 1;
                }
                if let Some(sep_nd) = syl_trie.advance_node(nd1, "'") {
                    for sp2 in &spans_at[next_pos] {
                        if sp2.fuzzy_penalty > 0.0 || sp2.end > n {
                            continue;
                        }
                        let raw_span = &input[start_pos..sp2.end];
                        if crate::pinyin::is_unapostrophed_single_syllable(raw_span) {
                            continue;
                        }
                        let Some(nd2) = syl_trie.advance_node(sep_nd, &sp2.syllable) else {
                            continue;
                        };
                        let ids2 = syl_trie.exact_entries(nd2);
                        if ids2.len() <= 6 {
                            continue;
                        }
                        for id in ids2.iter().take(word_scan_max).skip(6) {
                            let entry = lexicon.entry(id);
                            let text = entry.text();
                            if edges_from[start_pos]
                                .iter()
                                .chain(to_add.iter())
                                .any(|e| !e.is_fuzzy && e.end == sp2.end && e.text == text)
                            {
                                continue;
                            }
                            let supported = incoming_words[start_pos].iter().any(|(_, _, prev, _)| {
                                crate::decoder::effective_bigram_bonus(lexicon, prev, text)
                                    >= WORD_RESCUE_THRESHOLD
                            }) || incoming_chars[start_pos].iter().any(|(_, _, prev, _)| {
                                crate::decoder::effective_bigram_bonus(lexicon, prev, text)
                                    >= WORD_RESCUE_THRESHOLD
                            }) || outgoing_words[sp2.end].iter().any(|(_, next, _)| {
                                crate::decoder::effective_bigram_bonus(lexicon, text, next)
                                    >= WORD_RESCUE_THRESHOLD
                            }) || outgoing_chars[sp2.end].iter().any(|(_, next)| {
                                crate::decoder::effective_bigram_bonus(lexicon, text, next)
                                    >= WORD_RESCUE_THRESHOLD
                            });
                            if supported {
                                to_add.push(LatticeEdge {
                                    start: start_pos,
                                    end: sp2.end,
                                    text: text.to_string(),
                                    code_key: entry.syllable_key().to_string(),
                                    kind: EdgeKind::ChineseWord,
                                    base_cost: calibrated_exact_word_cost(
                                        lexicon,
                                        text,
                                        2,
                                        entry.cost(),
                                    ),
                                    domain: entry.domain(),
                                    syllable_count: 2,
                                    is_fuzzy: false,
                                    pronunciation_hint: None,
                                });
                            }
                        }
                    }
                }
            }
        }

        if !to_add.is_empty() {
            edges_from[start_pos].extend(to_add);
        }
    }
}

/// 当存在光标前上文 `context_tail` 时，在句首 `pos = 0` 打捞与上文有强二元语法支撑、但因句首 `take_limit = 4` 被截断的单字
/// （例如上文为「尾款」、输入 `fuleba` 时自动打捞「付」）。
pub(crate) fn rescue_start_edges_with_context(
    input: &str,
    lexicon: &CompiledLexicon,
    context_tail: &[String],
    edges_at_0: &mut Vec<LatticeEdge>,
) {
    if context_tail.is_empty() || lexicon.bigram_count() == 0 || input.len() <= 6 {
        return;
    }
    let spans = extract_syllable_spans(input, &FuzzyPinyinConfig::default(), ShuangpinScheme::None);
    let syl_trie = lexicon.syllable_trie();
    let mut to_add: Vec<LatticeEdge> = Vec::new();
    for sp in spans.iter().filter(|sp| sp.start == 0 && !sp.is_abbrev && sp.fuzzy_penalty == 0.0) {
        let Some(nd) = syl_trie.advance_node(0, &sp.syllable) else {
            continue;
        };
        let ids = syl_trie.exact_entries(nd);
        for id in ids.iter().take(28).skip(4) {
            let entry = lexicon.entry(id);
            let text = entry.text();
            if edges_at_0
                .iter()
                .chain(to_add.iter())
                .any(|e| !e.is_fuzzy && e.end == sp.end && e.text == text)
            {
                continue;
            }
            if context_tail.iter().any(|ctx| {
                let bg = crate::decoder::effective_bigram_bonus(lexicon, ctx, text);
                let eff = if ctx.chars().count() == 1 && context_tail.len() >= 2 {
                    bg * 0.45
                } else {
                    bg
                };
                eff >= 0.90
            }) {
                to_add.push(LatticeEdge {
                    start: 0,
                    end: sp.end,
                    text: text.to_string(),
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
    if !to_add.is_empty() {
        edges_at_0.extend(to_add);
    }
}

/// 判断输入是否已由「可靠中文/中英混输前缀 + 末尾少量未成型编码」构成。
///
/// 打字过程中，当前几个词块已经能稳定解码（如 `telegramdeappfw` →「Telegram 的 App 服务」），
/// 用户继续敲下尚未成型的尾码（如再敲 `i`）时，不应把整串推翻成裸字母 `telegramdeappfwi`：
/// 应保留前缀中文候选，尾部未识别编码交给单字符推进边原样显示（「Telegram 的 App 服务 i」）。
///
/// 判据：只沿「可靠边」（多字中文词、合法全拼音节单字、词典英文词、≥2 字节词库简拼词）从 0 做
/// 最小累计代价 DP，排除整串 EnglishRaw 兜底边与第 5 段的单字符未识别推进边。若存在 `pos < n`
/// 使得：
///   1) 到 `pos` 的最小代价路径含中文输出；
///   2) 尾部残留 1~4 字节纯小写未成型编码；
///   3) 该路径单位字节代价低于阈值（真实高频词句子 ≈1.5~2.5，而 `asdfghjkl` / `qwertyuiop`
///      这类随机串只能靠简拼词硬凑 ≈4.6~5.2）；
/// 就认为是「中文为主 + 尾部未成型」，不生成覆盖整串的 EnglishRaw 边。
fn has_reliable_chinese_prefix_with_short_tail(
    lower_input: &str,
    edges_from: &[Vec<LatticeEdge>],
    n: usize,
) -> bool {
    const MAX_COST_PER_BYTE: f32 = 3.4;
    let mut best_cost = vec![f32::INFINITY; n + 1];
    let mut has_chinese = vec![false; n + 1];
    best_cost[0] = 0.0;
    for pos in 0..n {
        if !best_cost[pos].is_finite() {
            continue;
        }
        for e in &edges_from[pos] {
            if e.end <= pos || e.end > n {
                continue;
            }
            let reliable = match e.kind {
                EdgeKind::ChineseWord | EdgeKind::EnglishWord => true,
                // 仅认可 ≥2 字节的多字简拼词，排除单字母简拼碎片
                EdgeKind::AbbrevPinyin => e.syllable_count >= 2 && (e.end - e.start) >= 2,
                // 单字只认完整合法全拼音节（如 `de` → 的），排除靠简拼硬凑的碎片
                EdgeKind::ChineseChar => {
                    lower_input
                        .get(pos..e.end)
                        .is_some_and(|s| crate::pinyin::is_valid_syllable(s))
                }
                _ => false,
            };
            if !reliable {
                continue;
            }
            let cost = best_cost[pos] + e.base_cost;
            let chinese = has_chinese[pos]
                || matches!(
                    e.kind,
                    EdgeKind::ChineseWord | EdgeKind::ChineseChar | EdgeKind::AbbrevPinyin
                );
            if cost < best_cost[e.end] {
                best_cost[e.end] = cost;
                has_chinese[e.end] = chinese;
            }
        }
    }
    (6..n).any(|pos| {
        if !best_cost[pos].is_finite() || !has_chinese[pos] {
            return false;
        }
        let tail_len = n - pos;
        (1..=4).contains(&tail_len)
            && lower_input
                .get(pos..n)
                .is_some_and(|tail| tail.bytes().all(|b| b.is_ascii_lowercase()))
            && best_cost[pos] <= pos as f32 * MAX_COST_PER_BYTE
    })
}

/// 判断小写输入串是否能由合法非简拼拼音音节（含模糊音/手误纠错）与可选词典英文词组合覆盖，允许末尾残留尚未敲完的声母前缀
fn can_cover_with_full_pinyin(
    lower_input: &str,
    spans_at: &[Vec<&SyllableSpan>],
    edges_from: Option<&[Vec<LatticeEdge>]>,
    lexicon: &CompiledLexicon,
    allow_adjacent_invalid: bool,
) -> bool {
    let n = lower_input.len();
    if n == 0 {
        return false;
    }
    let mut reachable = vec![false; n + 1];
    reachable[0] = true;
    for pos in 0..n {
        if !reachable[pos] {
            continue;
        }
        for sp in &spans_at[pos] {
            if !sp.is_abbrev
                && (allow_adjacent_invalid || sp.origin != SpanOrigin::AdjacentInvalid)
                && sp.end <= n
            {
                reachable[sp.end] = true;
            }
        }
        if let Some(edges) = edges_from {
            for edge in &edges[pos] {
                if edge.kind == EdgeKind::EnglishWord && edge.end >= pos + 2 && edge.end <= n {
                    reachable[edge.end] = true;
                }
            }
        }
    }
    if reachable[n] {
        return true;
    }
    // 允许长句末尾残留 1~4 字节尚未敲完的合法拼音前缀（如 `keyiyouhuadedif` 的 `f`、`nihaozh` 的 `zh`）
    for pos in 1..n {
        if !reachable[pos] {
            continue;
        }
        let Some(tail) = lower_input.get(pos..n) else {
            continue;
        };
        if tail.len() <= 4
            && tail.bytes().all(|b| b.is_ascii_lowercase())
            && lexicon.syllable_trie().advance_node(0, tail).is_some()
        {
            return true;
        }
    }
    false
}

/// 计算使用「全拼音节（0 代价）+ 简拼词 / 孤立声母单字 / 首声母混拼词」覆盖 `[0..n]` 所需的最少简拼字母数；
/// 若无法覆盖则返回 `None`。用于判断 `xzdiannaohaogui` 这类简拼+全拼混输句不应退化为 `EnglishRaw`。
fn min_abbrev_letters_to_cover(
    has_base_syl_at: &[bool],
    spans_at: &[Vec<&SyllableSpan>],
    edges_from: &[Vec<LatticeEdge>],
    n: usize,
) -> Option<usize> {
    if n == 0 {
        return Some(0);
    }
    let mut dp = vec![usize::MAX; n + 1];
    dp[0] = 0;
    for pos in 0..n {
        let cur = dp[pos];
        if cur == usize::MAX {
            continue;
        }
        for sp in &spans_at[pos] {
            if !sp.is_abbrev && sp.origin != SpanOrigin::AdjacentInvalid && sp.end <= n {
                dp[sp.end] = dp[sp.end].min(cur);
            }
        }
        for edge in &edges_from[pos] {
            if edge.end > n || edge.end <= pos {
                continue;
            }
            let step_cost = match edge.kind {
                EdgeKind::AbbrevPinyin if edge.syllable_count >= 2 => Some(edge.end - pos),
                EdgeKind::ChineseChar if edge.end == pos + 1 && !has_base_syl_at[pos] => Some(1),
                EdgeKind::ChineseWord if !has_base_syl_at[pos] => Some(1),
                _ => None,
            };
            if let Some(c) = step_cost {
                dp[edge.end] = dp[edge.end].min(cur.saturating_add(c));
            }
        }
    }
    (dp[n] != usize::MAX).then_some(dp[n])
}
