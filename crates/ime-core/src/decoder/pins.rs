//! 用户在整句里选定的字

use super::{split_edge_into_syllables, SegmentSpan};
use crate::lattice::{BilingualLattice, EdgeKind, LatticeEdge};
use crate::shuangpin::TypedPinyin;
use ime_lexicon::{CompiledLexicon, DomainTag};
use std::borrow::Cow;
use std::collections::HashMap;

/// 用户选了哪些词，选的时候看到的是哪一句
#[derive(Clone, Default)]
pub struct UserPicks<'a> {
    /// 选定的词：起点 -> (终点, 文字)
    pub words: Cow<'a, HashMap<usize, (usize, String)>>,
    /// 选词时显示着的整句，每个字一段
    pub shown: Cow<'a, [SegmentSpan]>,
}

impl<'a> From<&'a HashMap<usize, (usize, String)>> for UserPicks<'a> {
    fn from(words: &'a HashMap<usize, (usize, String)>) -> Self {
        Self { words: Cow::Borrowed(words), shown: Cow::Borrowed(&[]) }
    }
}

/// 用户选定的字，和它们对别的词的要求。
///
/// 选定的是字，不是词的边界：盖过它们的词照样能用，只要那几个键上还是这几个字。
/// 所以接受了显示着的「目」，「项目」还是「项目」；选定「研」，就能带出「研究」。
///
/// 没选的字也有用：用户看着整句，只选了别处，它们多半是对的。换掉一个要多付 [`Self::CHANGE_COST`]：
/// 只是接受显示着的字，句子不变；改了一个字，旁边的要通顺得多才跟着变
#[derive(Default)]
pub(crate) struct PinnedWords {
    edges: Vec<LatticeEdge>,
    /// 选定的每个字占哪几个键；英文词是一整段
    chars: Vec<SegmentSpan>,
    /// 选词时显示着、用户没有选的字
    kept: Vec<SegmentSpan>,
    is_t9: bool,
}

impl PinnedWords {
    /// 选定的词连词库里也查不到时的代价，和少用的字差不多
    const UNLISTED_COST: f32 = 12.0;
    /// 换掉一个没动过的字
    const CHANGE_COST: f32 = 2.0;
    /// 全键盘：没动过的字，连音节都换了切法（`si'jie` 选了「司」变成「司机饿」）。切法一直显示着，用户点的就是音节
    const RESPLIT_COST: f32 = 10.0;

    pub(crate) fn new(lattice: &BilingualLattice, lexicon: &CompiledLexicon, picks: &UserPicks<'_>) -> Self {
        let typed = lattice.typed();
        let n = lattice.input.len();
        let mut edges: Vec<LatticeEdge> = picks
            .words
            .iter()
            .filter(|(&start, (end, text))| start < *end && *end <= n && !text.is_empty())
            .map(|(&start, (end, text))| {
                let same_keys = || lattice.edges_from[start].iter().filter(|e| e.end == *end);
                if let Some(edge) = same_keys().find(|e| e.text == *text) {
                    return edge.clone();
                }
                let char_count = text.chars().count();
                let is_ascii = text.is_ascii();
                // 音节怎么分（"shi'yong"）借同样长的词的；单字不借：「岳」不是 yu'e
                let code_key = same_keys()
                    .find(|e| !is_ascii && char_count >= 2 && e.code_key.contains('\'') && e.syllable_count == char_count)
                    .map_or_else(|| lattice.input[start..*end].to_string(), |e| e.code_key.clone());
                let char_cost = || {
                    let (ids, _) = typed.char_ids(start, *end, lexicon);
                    let same = ids.into_iter().map(|id| lexicon.entry(id)).filter(|e| e.text() == text);
                    same.map(|e| e.cost()).reduce(f32::min)
                };
                LatticeEdge {
                    start,
                    end: *end,
                    text: text.clone(),
                    code_key,
                    kind: match char_count {
                        _ if is_ascii => EdgeKind::EnglishWord,
                        1 => EdgeKind::ChineseChar,
                        _ => EdgeKind::ChineseWord,
                    },
                    base_cost: (char_count == 1).then(char_cost).flatten().unwrap_or(Self::UNLISTED_COST),
                    domain: DomainTag::General,
                    syllable_count: if is_ascii { 1 } else { char_count },
                    is_fuzzy: false,
                    pronunciation_hint: None,
                }
            })
            .collect();
        edges.sort_by_key(|e| e.start);
        let chars: Vec<SegmentSpan> = edges.iter().flat_map(|e| split_edge_into_syllables(typed, e)).collect();
        let is_picked = |s: &SegmentSpan| chars.iter().any(|c| c.start < s.end && s.start < c.end);
        let kept = picks.shown.iter().filter(|s| s.end <= n && !is_picked(s)).cloned().collect();
        Self { edges, chars, kept, is_t9: crate::t9::is_t9_input(&lattice.input) }
    }

    /// 选定的词自己的边，按起点排
    pub(crate) fn edges(&self) -> &[LatticeEdge] {
        &self.edges
    }

    /// 从 `start` 开始的选定的词，如果 `listed` 里没有
    pub(crate) fn missing_edge(&self, start: usize, listed: &[LatticeEdge]) -> Option<LatticeEdge> {
        let mut own = self.edges.iter().filter(|e| e.start == start);
        own.find(|e| !listed.iter().any(|l| l.end == e.end && l.text == e.text)).cloned()
    }

    fn chars_in(&self, start: usize, end: usize) -> impl Iterator<Item = &SegmentSpan> + '_ {
        self.chars.iter().filter(move |c| c.start < end && start < c.end)
    }

    /// 这一段里有没有选定的字
    pub(crate) fn touches(&self, start: usize, end: usize) -> bool {
        self.chars_in(start, end).next().is_some()
    }

    /// 从 `start` 到 `end` 写成 `chars`，换掉了没动过的字，要多付多少
    pub(crate) fn change_cost(&self, start: usize, end: usize, chars: &[SegmentSpan]) -> f32 {
        let cost = |kept: &SegmentSpan| match chars.iter().find(|c| (c.start, c.end) == (kept.start, kept.end)) {
            Some(c) if c.text == kept.text => 0.0,
            None if !self.is_t9 => Self::RESPLIT_COST,
            _ => Self::CHANGE_COST,
        };
        self.kept.iter().filter(|c| (start..end).contains(&c.start)).map(cost).sum()
    }

    /// 用这个词，要为换掉没动过的字多付多少
    pub(crate) fn edge_change_cost(&self, input: TypedPinyin<'_>, edge: &LatticeEdge) -> f32 {
        if !self.kept.iter().any(|c| (edge.start..edge.end).contains(&c.start)) {
            return 0.0;
        }
        self.change_cost(edge.start, edge.end, &split_edge_into_syllables(input, edge))
    }

    /// 这个词里缺了选定的字，肯定不能用。绝大多数词到这一步就有结果，不用切音节；字在不在原处由 [`Self::fit`] 核对
    pub(crate) fn rules_out(&self, start: usize, end: usize, text: &str) -> bool {
        self.chars_in(start, end).any(|c| !text.contains(&c.text))
    }

    /// 和选定的字对得上的边；对不上的不能用。整条都是选定的字，就不再是纠错的猜测
    pub(crate) fn fit(&self, input: TypedPinyin<'_>, mut edge: LatticeEdge) -> Option<LatticeEdge> {
        if !self.touches(edge.start, edge.end) {
            return Some(edge);
        }
        if self.rules_out(edge.start, edge.end, &edge.text) {
            return None;
        }
        let own = split_edge_into_syllables(input, &edge);
        let is_kept = |c: &SegmentSpan| own.iter().any(|s| (s.start, s.end, &s.text) == (c.start, c.end, &c.text));
        if !self.chars_in(edge.start, edge.end).all(is_kept) {
            return None;
        }
        if self.chars_in(edge.start, edge.end).count() == own.len() {
            edge.is_fuzzy = false;
            edge.pronunciation_hint = None;
        }
        Some(edge)
    }

    /// 这一段是不是全由用户选定
    pub(crate) fn covers(&self, span: &SegmentSpan) -> bool {
        self.chars_in(span.start, span.end).map(|c| c.text.len()).sum::<usize>() == span.text.len()
    }
}
