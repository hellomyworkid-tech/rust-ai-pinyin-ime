//! 拼音切分、音节对齐与盘古之白格式化辅助

use super::SegmentSpan;
use crate::lattice::{EdgeKind, LatticeEdge};

/// 智能盘古之白格式化：在中英文 Token 交界处自动插入半角空格
pub(super) fn format_segments<T: std::borrow::Borrow<LatticeEdge>>(edges: &[T], auto_space: bool) -> String {
    let mut out = String::new();
    let mut prev_is_ascii: Option<bool> = None;

    for edge in edges {
        let edge = edge.borrow();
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


/// 回填音节的全拼信息：当前分支把所有 span 的 `code_key` 都规范成全拼（含双拼模式），
/// 构造点用了 `..Default::default()` 导致 `pinyin` 留空。Nova 整句生成要求每个音节都有全拼
/// （见 ime-session 的 `nova_spans` 判定），因此在返回前统一用 `code_key` 补齐。
fn fill_pinyin(spans: &mut [SegmentSpan]) {
    for sp in spans.iter_mut() {
        if sp.pinyin.is_empty() {
            sp.pinyin = sp.code_key.clone();
        }
    }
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
    let cuts = crate::pinyin::split_pinyin_into_k_cuts(raw, k, false)
        .or_else(|| crate::pinyin::split_pinyin_into_k_cuts(raw, k, true))?;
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
    ..Default::default()

            });
            cur = next_end;
        }
    }
    fill_pinyin(&mut out);
    (out.len() == k).then_some(out)
}

/// 将单条晶格图边（如多字中文词 `0..9 "wo'shi'yong" -> "我使用"`）拆解为逐个独立音节区间
/// 这样预编辑音节栏中的每一个拼音音节都有精确对应的 `[start..end]` 字节范围与单字
pub(super) fn split_edge_into_syllables(
    input: &str,
    edge: &LatticeEdge,
    shuangpin: crate::pinyin::ShuangpinScheme,
) -> Vec<SegmentSpan> {
    if shuangpin != crate::pinyin::ShuangpinScheme::None {
        return split_shuangpin_edge_into_syllables(input, edge);
    }
    let is_t9 = crate::t9::is_t9_input(input);
    if !edge.code_key.contains('\'') {
        if !is_t9 {
            if let Some(spans) =
                split_raw_pinyin_to_char_spans(input, edge.start, edge.end, &edge.text)
            {
                return spans;
            }
        }
        let raw_code = if is_t9 {
            edge.code_key.trim_matches('\'')
        } else {
            input
                .get(edge.start..edge.end)
                .unwrap_or(edge.code_key.as_str())
                .trim_matches('\'')
        };
        let mut single = vec![SegmentSpan {
            start: edge.start,
            end: edge.end,
            text: edge.text.clone(),
            code_key: if raw_code.is_empty() {
                edge.code_key.clone()
            } else {
                raw_code.to_string()
            },
            ..Default::default()
        }];
        // 单音节/整词边同样要回填全拼，否则 Nova 整句会因 `pinyin` 为空跳过生成（如全拼单字 `shi`）。
        fill_pinyin(&mut single);
        return single;
    }

    let syls: Vec<&str> = edge
        .code_key
        .split('\'')
        .filter(|s| !s.is_empty())
        .collect();
    let chars: Vec<char> = edge.text.chars().collect();
    let total_syl_len: usize = syls.iter().map(|s| s.len()).sum();
    let span_len = edge.end.saturating_sub(edge.start);

    let raw_edge_slice = input.get(edge.start..edge.end).unwrap_or("");
    if is_t9 && !raw_edge_slice.is_empty() && edge.kind != EdgeKind::AbbrevPinyin && span_len != syls.len() {
        if let Some(aligned_ranges) = crate::t9::align_t9_edge_syllables(raw_edge_slice, &syls) {
            let mut aligned_out = Vec::with_capacity(aligned_ranges.len());
            for (idx, (rel_s, rel_e)) in aligned_ranges.into_iter().enumerate() {
                let s = edge.start + rel_s;
                let e = edge.start + rel_e;
                let ch_text = chars
                    .get(idx)
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| edge.text.clone());
                aligned_out.push(SegmentSpan {
                    start: s,
                    end: e,
                    text: ch_text,
                    code_key: syls[idx].to_string(),
                    ..Default::default()
                });
            }
            if !aligned_out.is_empty() {
                fill_pinyin(&mut aligned_out);
                return aligned_out;
            }
        }
    }

    // 若该边包含模糊音/纠错、半拼补全或显式隔音符，导致各音节与原输入字节并非逐段等长（例如 `gangshou` 模糊匹配到
    // `gan'shou` 时，贪心 `starts_with("gan")` 会把 `gang` 的韵尾 `g` 错误粘到后一音节成 `gshou`；
    // 又如 `gangsou` 匹配 `gan'shou` 时总长虽同为 7，但真实切分应为 `4 + 3` 而非 `3 + 4`），
    // 先在整条边内部做全音节回溯对齐，保证每个音节切在真实拼音边界上。
    let need_backtrack_align = !is_t9
        && !raw_edge_slice.is_empty()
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
                    ..Default::default()
                });
            }
            if !aligned_out.is_empty() {
                fill_pinyin(&mut aligned_out);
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
            let actual_code = if is_t9 {
                if edge.kind == EdgeKind::AbbrevPinyin || span_len == syls.len() {
                    syl.chars().next().map(|c| c.to_string()).unwrap_or_else(|| syl.to_string())
                } else {
                    syl.to_string()
                }
            } else {
                input
                    .get(cur..next_end)
                    .unwrap_or(syl)
                    .trim_matches('\'')
                    .to_string()
            };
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
    ..Default::default()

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
    ..Default::default()

        });
    }
    fill_pinyin(&mut out);
    out
}

/// 在单条多音节边内部对原始输入切片 `raw` 与目标拼音序列 `syls` 做回溯边界对齐，
/// 返回每个音节在 `raw` 内的相对字节区间 `(start, end)`，杜绝前后鼻音模糊时把 `gang` 切成 `gan + g...`。
pub(super) fn align_edge_syllables(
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

/// 双拼边按「每个音节 2 键」切分：`code_key` 保留全拼音节（预编辑与学习都按全拼记），
/// `start..end` 指向用户敲的双拼按键区间。
fn split_shuangpin_edge_into_syllables(input: &str, edge: &LatticeEdge) -> Vec<SegmentSpan> {
    if edge.text.is_ascii() || edge.code_key.is_empty() {
        let mut single = vec![SegmentSpan {
            start: edge.start,
            end: edge.end,
            text: edge.text.clone(),
            code_key: edge.code_key.clone(),
            ..Default::default()
        }];
        fill_pinyin(&mut single);
        return single;
    }
    let syls: Vec<&str> = edge
        .code_key
        .split('\'')
        .filter(|s| !s.is_empty())
        .collect();
    let chars: Vec<char> = edge.text.chars().collect();
    let mut out = Vec::with_capacity(chars.len().max(syls.len()));
    let mut cur = edge.start;
    let mut idx = 0usize;
    while cur < edge.end && idx < chars.len().max(syls.len()) {
        let remaining = edge.end - cur;
        let is_last = idx + 1 >= chars.len().max(syls.len());
        let step = if is_last { remaining.min(2) } else { remaining.min(2) };
        let end = (cur + step).min(edge.end);
        if end <= cur {
            break;
        }
        let text = chars
            .get(idx)
            .map(|c| c.to_string())
            .unwrap_or_else(|| edge.text.clone());
        let code_key = syls
            .get(idx)
            .map(|s| s.to_string())
            .unwrap_or_else(|| input.get(cur..end).unwrap_or("").to_string());
        out.push(SegmentSpan {
            start: cur,
            end,
            text,
            code_key,
    ..Default::default()

        });
        cur = end;
        idx += 1;
    }
    if out.is_empty() {
        let mut single = vec![SegmentSpan {
            start: edge.start,
            end: edge.end,
            text: edge.text.clone(),
            code_key: edge.code_key.clone(),
            ..Default::default()
        }];
        fill_pinyin(&mut single);
        single
    } else {
        fill_pinyin(&mut out);
        out
    }
}
