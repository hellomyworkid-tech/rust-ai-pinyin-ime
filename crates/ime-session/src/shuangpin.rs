//! 会话层的双拼。
//!
//! 按键串、光标、锁定的词块、改写的区间都按「按键」数位置；引擎、AI 和个人词库只认换成的全拼，按「字母」数。
//! 两边在这里换算：解码之前把锁定的词块换成字母位置，排完序再把候选换回按键位置，给界面的视图又是字母位置
//! （界面上显示的就是全拼，光标画在第几个字母后面照旧算）。
//!
//! 另外管两件只有双拼才有的事：在句子中间增删按键以后，后面的音节不跟着错位；按键正好也是英文词时，英文排在哪里。

use crate::KeySession;
use ime_core::shuangpin::{Reading, ShuangpinScheme, TypedPinyin, Unit};
use ime_core::{is_fuzzy_or_misread, Candidate, SegmentSpan};
use std::borrow::Cow;
use std::collections::HashMap;

/// 只有一个音节时，英文最多排在几个字后面
const MAX_CHARS_BEFORE_ENGLISH: usize = 5;

/// 三元模型给整串中文的概率（以 10 为底的对数，看上文）不低于它，才算读得通：拼出来的短语
const MEANINGFUL_PHRASE: f32 = -6.0;
/// 同上，词库里的词放宽 10 倍
const MEANINGFUL_WORD: f32 = -7.0;
/// 最后一个音节没敲完时，词库里的词是猜的（`key` 可以、`ppt` 撇脱），代价最多比英文高这么多才算
const GUESSED_WORD_COST_GAP: f32 = 1.0;

impl KeySession {
    /// 切换全键盘的拼音方案：方案的名字（见 [`ShuangpinScheme::id`]）；空的或者不认识的是全拼。
    /// 换了方案就清空没上屏的输入：同样的按键在两种方案里不是一回事。九宫格不受影响
    pub fn set_pinyin_scheme(&mut self, id: &str) {
        let scheme = ShuangpinScheme::by_id(id);
        if scheme.map(|s| s.id) == self.shuangpin.map(|s| s.id) {
            return;
        }
        self.shuangpin = scheme;
        if !self.t9_mode && self.is_composing() {
            self.cancel_composition();
        }
    }

    /// 现在用的双拼方案；全拼和九宫格是 `None`
    pub fn shuangpin_scheme(&self) -> Option<&'static ShuangpinScheme> {
        self.shuangpin.filter(|_| !self.t9_mode)
    }

    /// 正在等一个音节的第二个键，而且方案里这个键是韵母（微软双拼的 `;`）。字母键不用问，总是收下的
    pub fn takes_final_key(&self, key: char) -> bool {
        let is_open = || {
            self.reading.as_ref().and_then(|r| r.unit_at_key(self.cursor_pos.checked_sub(1)?)).is_some_and(|u| u.is_open())
        };
        u8::try_from(key).is_ok_and(|key| self.shuangpin_scheme().is_some_and(|s| s.uses_key(key))) && is_open()
    }

    /// 没上屏的拼音有几个字母。双拼按换成的全拼算：一个键可以是好几个字母
    pub fn pinyin_len(&self) -> usize {
        self.pinyin().len()
    }

    /// 没上屏的拼音，个人记忆和 AI 缓存都用它当键。双拼是换成的全拼，换了方案也还认得
    pub(crate) fn pinyin(&self) -> &str {
        self.reading.as_ref().map_or(&self.input_buffer, Reading::letters)
    }

    /// 按键 `[start, end)` 的拼音
    pub(crate) fn pinyin_of_keys(&self, start: usize, end: usize) -> &str {
        let n = self.input_buffer.len();
        &self.pinyin()[self.pinyin_position(start.min(n))..self.pinyin_position(end.min(n))]
    }

    /// 按键位置在 [`Self::pinyin`] 里是第几个字母
    pub(crate) fn pinyin_position(&self, key: usize) -> usize {
        self.reading.as_ref().map_or(key, |reading| reading.letter_of_key(key))
    }

    /// 双拼里选的是照敲的英文（`code`）时，它的编码是敲的键，不是换成的全拼（cuo'de）
    pub(crate) fn typed_english_code(&self, text: &str, start: usize, end: usize) -> Option<String> {
        self.reading.as_ref()?;
        let keys = self.input_buffer.get(start..end)?;
        text.eq_ignore_ascii_case(keys).then(|| keys.to_ascii_lowercase())
    }

    /// 把按键换成全拼；全拼和九宫格是 `None`
    pub(crate) fn read_keys(&mut self) -> Option<Reading> {
        let scheme = self.shuangpin_scheme()?;
        // 正在原处改写的那一段自成一块，不和两边拼在一起
        self.key_breaks.extend(self.touch_edit_range.into_iter().flat_map(|(start, end)| [start, end]));
        let n = self.input_buffer.len();
        self.key_breaks.retain(|&pos| 0 < pos && pos < n);
        self.key_breaks.sort_unstable();
        self.key_breaks.dedup();
        let mut breaks = self.key_breaks.clone();
        breaks.extend(self.pinned_segments.iter().flat_map(|(&start, &(end, _))| [start, end]));
        Some(scheme.read(&self.input_buffer, &breaks, &self.core.lexicon))
    }

    /// 在 `pos` 插入了 `delta` 个键：插在句子中间时，后面的音节照旧
    pub(crate) fn shift_breaks_on_insert(&mut self, pos: usize, delta: usize) {
        if self.shuangpin_scheme().is_none() {
            return;
        }
        let after = self.reading.take().and_then(|r| r.unit_at_key(pos).filter(|u| u.keys.0 < pos).map(|u| u.keys.1));
        for edge in self.key_breaks.iter_mut().filter(|edge| **edge >= pos) {
            *edge += delta;
        }
        self.key_breaks.push(after.unwrap_or(pos) + delta);
    }

    /// 删掉了 `index` 处的键：同上
    pub(crate) fn shift_breaks_on_delete(&mut self, index: usize) {
        if self.shuangpin_scheme().is_none() {
            return;
        }
        let after = self.reading.take().and_then(|r| r.unit_at_key(index).map(|u| u.keys.1 - 1));
        for edge in self.key_breaks.iter_mut().filter(|edge| **edge > index) {
            *edge -= 1;
        }
        self.key_breaks.extend(after);
    }

    /// 锁定的词块，位置换成字母
    pub(crate) fn pins_in_letters<'a>(&'a self, reading: Option<&Reading>) -> Cow<'a, HashMap<usize, (usize, String)>> {
        let Some(reading) = reading else {
            return Cow::Borrowed(&self.pinned_segments);
        };
        Cow::Owned(
            self.pinned_segments
                .iter()
                .filter_map(|(&start, (end, text))| {
                    let (start, end) = reading.letters_of_keys(start, *end)?;
                    Some((start, (end, text.clone())))
                })
                .collect(),
        )
    }

    /// 敲的键正好也是英文词。双拼的两个键很容易凑成英文词，所以按中文读不读得通来排（见 [`reads_as_chinese`]）：
    /// - 读得通（`code` 错的）：中文在前，英文排第二；
    /// - 读不通（`home` 或么、`the` 唐二、`ppt` 撇脱）：英文在前；
    /// - 一个音节（`ui` 是、`go` 过）：总是读得通，英文和同音的字按词频一起排，最前第二（`ai` 的 AI），最后第六；
    ///   选过的也只到第二，免得每次打这个字都要多选一下。
    ///
    /// 选过的听用户的：和同样按键的中文比谁的记忆强，和全拼一样；在同样的上文下选过的，看最近一次选了谁。
    /// 读不通、又不是英文词的（中间有一对键拼不成音节），照敲的字母排在整串的候选后面。
    ///
    /// 读不成音节的英文（`rust`），和只敲了声母的（`sql`），引擎已经排好了，和敲全拼时一样
    pub(crate) fn place_typed_english(&self, reading: &Reading, candidates: &mut Vec<Candidate>) {
        let keys = self.input_buffer.as_str();
        let n = keys.len();
        if !self.pinned_segments.is_empty()
            || !(2..=12).contains(&n)
            || !keys.bytes().all(|b| b.is_ascii_alphabetic())
            || candidates.is_empty()
        {
            return;
        }
        let code = keys.to_ascii_lowercase();
        let is_typed = |text: &str| text.eq_ignore_ascii_case(keys);
        let Some((cost, word)) = ime_core::supplement::best_english_exact(&self.core.lexicon, &code) else {
            if !reading.is_all_shuangpin() && n >= 3 && !candidates.iter().any(|c| is_typed(&c.text)) {
                let after_whole = candidates.iter().position(|c| c.consumed_len < n).unwrap_or(candidates.len());
                candidates.insert(after_whole.max(1), typed_english(keys, keys, "[英文原词]"));
            }
            return;
        };
        if reading.typed().may_be_english(0, reading.letters().len()) {
            return;
        }
        // 字母和按键相同的（`line`），选过以后引擎会从个人词库里找出来，这里统一重排
        candidates.retain(|c| !is_typed(&c.text));

        let dict = &self.core.user_dict;
        let context = self.context_before_cursor();
        let choice_seq = |code: &str, is_this: &dyn Fn(&str) -> bool| {
            let choice = self.context_memory_enabled.then(|| dict.context_choice_entry(context, code)).flatten();
            choice.filter(|c| is_this(&c.text)).map(|c| c.seq)
        };
        let english_seq = choice_seq(&code, &is_typed);
        let chinese_seq = choice_seq(reading.letters(), &|text| candidates.first().is_some_and(|c| c.text == text));
        // 选过的写法（Code）可能和词表里的不一样
        let picked = dict.top_user_records(&code).into_iter().find(|r| is_typed(&r.text));
        let english_strength = picked.as_ref().map_or(0.0, |r| dict.user_boost(&code, &r.text));
        let chinese_strength = reading
            .typed()
            .user_records(dict)
            .into_iter()
            .filter(|r| !is_typed(&r.text))
            .map(|r| dict.user_boost(reading.letters(), &r.text))
            .fold(0.0, f32::max);
        let is_one_syllable = reading.is_all_shuangpin() && n == 2;
        let comes_first = !is_one_syllable
            && match (english_seq, chinese_seq) {
                (Some(english), Some(chinese)) => english > chinese,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) if english_strength > 0.0 || chinese_strength > 0.0 => {
                    english_strength > chinese_strength
                }
                (None, None) => !reads_as_chinese(candidates, reading, n, cost),
            };
        let at = if comes_first {
            0
        } else if is_one_syllable && picked.is_none() {
            let lexicon = &self.core.lexicon;
            let homophones = lexicon.syllable_trie().exact_lookup(reading.letters()).iter().map(|id| lexicon.entry(id));
            let more_common = homophones.filter(|e| e.cost() < cost && e.text().chars().count() == 1).count();
            more_common.clamp(1, MAX_CHARS_BEFORE_ENGLISH)
        } else {
            1
        };
        let tag = match &picked {
            _ if at == 0 && english_seq.is_some() => "[记忆·上文]".to_string(),
            Some(record) if at == 0 => format!("[记忆·{}次]", record.commit_count),
            _ if at == 0 => "[英文]".to_string(),
            _ => "[黄金英文位]".to_string(),
        };
        let text = picked.map_or_else(|| word.to_string(), |record| record.text);
        candidates.insert(at.min(candidates.len()), typed_english(&text, keys, &tag));
    }

    /// 单独改一个音节时，候选末尾照敲的字母，和全拼一样
    pub(crate) fn push_typed_letters(&self, start: usize, end: usize, candidates: &mut Vec<Candidate>) {
        let keys = &self.input_buffer[start..end];
        for (text, tag) in [(keys.to_ascii_uppercase(), "[英文大写]"), (keys.to_ascii_lowercase(), "[英文原词]")] {
            if !candidates.iter().any(|c| c.text == text) {
                let mut candidate = typed_english(&text, keys, tag);
                move_spans(&mut candidate.segment_spans, |pos| pos + start);
                move_spans(&mut candidate.syllable_spans, |pos| pos + start);
                candidates.push(candidate);
            }
        }
    }

    /// 全部候选里的 `[start, end)`，给界面用：双拼时位置换成字母的，和视图里的音节对得上
    pub fn shown_candidates(&self, start: usize, end: usize) -> Cow<'_, [Candidate]> {
        let end = end.min(self.current_candidates.len());
        let page = &self.current_candidates[start.min(end)..end];
        let Some(reading) = self.shown_reading() else {
            return Cow::Borrowed(page);
        };
        let mut page = page.to_vec();
        for candidate in &mut page {
            // 句中选词时，长度从那个词的开头算起
            let base = candidate.segment_spans.first().map_or(0, |s| s.start);
            candidate.consumed_len =
                reading.letter_of_key(base + candidate.consumed_len) - reading.letter_of_key(base);
            move_spans(&mut candidate.segment_spans, |pos| reading.letter_of_key(pos));
            move_spans(&mut candidate.syllable_spans, |pos| reading.letter_of_key(pos));
        }
        Cow::Owned(page)
    }

    /// 音节或词块的区间，同上
    pub(crate) fn shown_spans(&self, spans: &[SegmentSpan]) -> Vec<SegmentSpan> {
        let mut spans = spans.to_vec();
        move_spans(&mut spans, |pos| self.shown_position(pos));
        spans
    }

    /// 按键位置在界面上显示的拼音里是第几个字母
    pub(crate) fn shown_position(&self, key: usize) -> usize {
        self.shown_reading().map_or(key, |reading| reading.letter_of_key(key))
    }

    /// 界面上的拼音是换成的全拼；首选是照敲的英文（`code`）时，显示的就是敲的键，位置不用换
    fn shown_reading(&self) -> Option<&Reading> {
        let shows_keys = matches!(self.last_syllable_spans.as_slice(), [only] if only.code_key == self.input_buffer);
        self.reading.as_ref().filter(|_| !shows_keys)
    }
}

/// 候选的位置从字母换成按键。`start` 是解码的那一段从第几个字母起（候选的长度从那里算起）
pub(crate) fn to_key_positions(candidates: &mut [Candidate], reading: &Reading, start: usize) {
    for candidate in candidates {
        candidate.consumed_len =
            reading.key_end_of_letter(start + candidate.consumed_len) - reading.key_of_letter(start);
        for span in candidate.segment_spans.iter_mut().chain(&mut candidate.syllable_spans) {
            (span.start, span.end) = (reading.key_of_letter(span.start), reading.key_end_of_letter(span.end));
        }
    }
}

fn move_spans(spans: &mut [SegmentSpan], position: impl Fn(usize) -> usize) {
    for span in spans {
        (span.start, span.end) = (position(span.start), position(span.end));
    }
}

/// 照敲的整串英文
fn typed_english(text: &str, keys: &str, tag: &str) -> Candidate {
    let span = |code_key: &str| SegmentSpan {
        start: 0,
        end: keys.len(),
        text: text.to_string(),
        code_key: code_key.to_string(),
    };
    Candidate {
        text: text.to_string(),
        preedit: keys.to_string(),
        consumed_len: keys.len(),
        l1_cost: 2.0,
        final_score: 96.0,
        ai_boosted: false,
        tag: tag.to_string(),
        pronunciation_hint: None,
        segments: vec![text.to_string()],
        segment_spans: vec![span(keys)],
        syllable_spans: vec![span(keys)],
        l1_colloc_bonus: 0.0,
        l1_inferred_colloc_bonus: 0.0,
        l1_grammar_evidence: 0.0,
        l1_reading_penalty: 0.0,
        trigram_score: None,
    }
}

/// 敲的 `n` 个键有没有读得通的中文。三元模型打了分的看分。不打分的，拼出来的不算；词库里的词敲全了就算
/// （没装模型，或者是它不认得的词），没敲全的要和英文差不多常见，`english_cost` 是英文的代价。模糊音猜出来的都不算
fn reads_as_chinese(candidates: &[Candidate], reading: &Reading, n: usize, english_cost: f32) -> bool {
    let is_complete = !reading.units().last().is_some_and(Unit::is_open);
    candidates
        .iter()
        .filter(|c| c.consumed_len == n && !c.text.is_ascii() && !is_fuzzy_or_misread(c))
        .any(|c| {
            let is_word = c.segments.len() == 1;
            match c.trigram_score {
                Some(score) => score >= if is_word { MEANINGFUL_WORD } else { MEANINGFUL_PHRASE },
                None => is_word && (is_complete || c.l1_cost < english_cost + GUESSED_WORD_COST_GAP),
            }
        })
}

/// 引擎要的拼音：双拼是换成的全拼，其他是照敲的
pub(crate) fn typed_pinyin<'a>(reading: Option<&'a Reading>, input: &'a str) -> TypedPinyin<'a> {
    reading.map_or_else(|| input.into(), Reading::typed)
}

#[cfg(test)]
mod tests {
    use crate::{CandidateWindowViewModel, KeyAction, KeySession, VirtualKey};
    use ime_ai::DualModeAiOrchestrator;
    use ime_core::pinyin::VALID_PINYIN_SYLLABLES;
    use ime_core::shuangpin::XIAOHE;
    use ime_core::{Candidate, ImeCoreEngine};
    use ime_lexicon::{CompiledLexicon, TrigramLm};

    fn session(scheme: &str) -> KeySession {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let lexicon = CompiledLexicon::load_or_build_default(root).unwrap();
        let mut session = KeySession::new(ImeCoreEngine::new(lexicon), DualModeAiOrchestrator::default());
        session.touch_syllable_editing = true;
        session.context_memory_enabled = true;
        session.set_pinyin_scheme(scheme);
        session
    }

    /// 敲一串键。每次重新开始时光标前没有文字
    fn press(session: &mut KeySession, keys: &str) -> CandidateWindowViewModel {
        if !session.is_composing() {
            session.set_context_before_cursor("");
        }
        for key in keys.chars() {
            session.process_key(VirtualKey::Char(key));
        }
        session.build_view_model()
    }

    fn backspace(session: &mut KeySession) -> CandidateWindowViewModel {
        session.process_key(VirtualKey::Backspace);
        session.build_view_model()
    }

    fn position(session: &KeySession, text: &str) -> usize {
        let position = session.current_candidates.iter().position(|c| c.text == text);
        position.unwrap_or_else(|| panic!("{} 的候选里没有「{text}」", session.input_buffer))
    }

    /// 选叫 `text` 的候选；整串都选完时返回上屏的文字
    fn pick(session: &mut KeySession, text: &str) -> Option<String> {
        match session.select_candidate(position(session, text)) {
            KeyAction::EatAndCommit { committed_text, .. } => Some(committed_text),
            _ => None,
        }
    }

    /// 重新敲一遍，看前几个候选，不上屏
    fn top(session: &mut KeySession, keys: &str, count: usize) -> Vec<String> {
        session.cancel_composition();
        press(session, keys);
        let top = session.current_candidates.iter().take(count).map(|c| c.text.clone()).collect();
        session.cancel_composition();
        top
    }

    fn top_with_tag(session: &mut KeySession, keys: &str) -> (String, String) {
        session.cancel_composition();
        press(session, keys);
        let first = &session.current_candidates[0];
        let top = (first.text.clone(), first.tag.clone());
        session.cancel_composition();
        top
    }

    impl KeySession {
        /// 这些句子的前几个候选里带英文字母的
        fn english_in(&mut self, sentences: &[&str]) -> Vec<String> {
            let tops: Vec<String> = sentences.iter().flat_map(|keys| top(self, keys, 9)).collect();
            tops.into_iter().filter(|text| text.bytes().any(|b| b.is_ascii_alphabetic())).collect()
        }
    }

    /// 音节的拼音，用空格连起来
    fn syllables(view: &CandidateWindowViewModel) -> String {
        view.syllable_spans.iter().map(|s| s.code_key.as_str()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn every_syllable_gives_the_same_characters_as_full_pinyin() {
        let (mut full, mut xiaohe) = (session(""), session("xiaohe"));
        let (mut checked, mut different) = (0, Vec::new());
        for syllable in VALID_PINYIN_SYLLABLES {
            let Some(keys) = XIAOHE.keys_for(syllable) else { continue };
            // 只比正好读这个音的字。全拼有时还能切成两个音节（xian 西安），那些词不算
            let chars = |session: &mut KeySession, typed: &str| -> String {
                session.cancel_composition();
                press(session, typed);
                let is_exact = |c: &&Candidate| c.tag == "[词库]" && c.text.chars().count() == 1 && !c.text.is_ascii();
                session.current_candidates.iter().filter(is_exact).take(5).map(|c| c.text.as_str()).collect()
            };
            let (by_full, by_keys) = (chars(&mut full, syllable), chars(&mut xiaohe, &keys));
            if by_full != by_keys {
                different.push(format!("{syllable}（{keys}） 全拼 {by_full} 双拼 {by_keys}"));
            }
            checked += 1;
        }
        // luo 和 lo 是同样的两个键，先当 luo
        assert_eq!(different, ["lo（lo） 全拼 咯 双拼 落罗洛络裸"]);
        xiaohe.cancel_composition();
        press(&mut xiaohe, "lo");
        position(&xiaohe, "咯");
        assert!(checked > 400, "{checked}");
    }

    #[test]
    fn typing_and_deleting_go_key_by_key() {
        let mut s = session("xiaohe");
        let shown = |view: &CandidateWindowViewModel| (syllables(view), view.cursor_byte_pos);
        // 只敲了声母也有候选，光标在声母后面
        let view = press(&mut s, "v");
        assert_eq!(shown(&view), ("zh".to_string(), 2));
        assert_eq!(view.visible_candidates[0].text, "这");
        assert_eq!(shown(&press(&mut s, "s")), ("zhong".to_string(), 5));
        let view = press(&mut s, "g");
        assert_eq!(shown(&view), ("zhong g".to_string(), 6));
        assert_eq!(view.composed_full_sentence, "中国");
        let view = press(&mut s, "o");
        assert_eq!((view.preedit_text.as_str(), view.cursor_byte_pos), ("zhong'guo", 8));
        assert_eq!(view.composed_full_sentence, "中国");
        assert_eq!(view.visible_candidates[0].consumed_len, 8, "界面上的长度和音节一样，按全拼的字母算");
        // 退格一次删一个键
        for expected in ["zhong g", "zhong", "zh", ""] {
            assert_eq!(syllables(&backspace(&mut s)), expected);
        }
        assert!(!s.is_composing());

        // 回车上屏敲的键
        press(&mut s, "vsgo");
        let action = s.process_key(VirtualKey::Enter);
        assert!(matches!(&action, KeyAction::EatAndCommit { committed_text, .. } if committed_text == "vsgo"), "{action:?}");
    }

    #[test]
    fn a_tapped_syllable_can_be_picked_retyped_and_deleted() {
        let mut s = session("xiaohe");
        // 没（mei）敲成了 nei：点它重敲，后面的音节不动
        let view = press(&mut s, "vsgonwyzrf");
        assert_eq!(syllables(&view), "zhong guo nei you ren");
        s.click_pinyin_syllable(2, None);
        let view = press(&mut s, "m");
        assert_eq!((syllables(&view), view.edited_byte_range), ("zhong guo m you ren".to_string(), Some((8, 9))));
        let view = press(&mut s, "w");
        assert_eq!((syllables(&view), view.edited_byte_range), ("zhong guo mei you ren".to_string(), Some((8, 11))));
        assert_eq!(view.composed_full_sentence, "中国没有人");
        // 继续敲就多一个音节，删掉又回来
        assert_eq!(syllables(&press(&mut s, "l")), "zhong guo mei l you ren");
        let view = backspace(&mut s);
        assert_eq!((syllables(&view), view.edited_byte_range), ("zhong guo mei you ren".to_string(), Some((8, 11))));
        // 点着音节按退格，从它的最后一个键删起
        s.click_pinyin_syllable(3, None);
        let view = backspace(&mut s);
        assert_eq!((syllables(&view), view.edited_byte_range), ("zhong guo mei y ren".to_string(), Some((11, 12))));
        assert_eq!(syllables(&backspace(&mut s)), "zhong guo mei ren");
        s.cancel_composition();

        // 点音节选字：选定的字留在句子里，前后照常，撤销后又能重选
        press(&mut s, "woldceuiyixx");
        s.click_pinyin_syllable(2, None);
        let view = s.build_view_model();
        assert_eq!((view.active_syllable_index, view.cursor_byte_pos), (Some(2), 5));
        assert_eq!(pick(&mut s, "册"), None);
        assert_eq!(s.build_view_model().composed_full_sentence, "我来册试一下");
        s.click_pinyin_syllable(2, None);
        assert_eq!(backspace(&mut s).composed_full_sentence, "我来测试一下");
        assert_eq!(s.input_buffer, "woldceuiyixx");
        // 末尾可以选照敲的字母
        s.click_pinyin_syllable(2, None);
        assert_eq!(s.current_candidates.iter().rev().take(2).map(|c| c.text.as_str()).collect::<Vec<_>>(), ["ce", "CE"]);
        assert_eq!(pick(&mut s, "CE"), None);
        assert!(s.build_view_model().composed_full_sentence.contains("CE"));
    }

    #[test]
    fn words_can_be_picked_one_after_another() {
        let mut s = session("xiaohe");
        press(&mut s, "woldceuiyixx");
        assert_eq!(pick(&mut s, "我来"), None);
        let view = s.build_view_model();
        assert_eq!(view.full_sentence_parts, [("我来".to_string(), true), ("测试一下".to_string(), false)]);
        assert_eq!((view.active_syllable_index, view.cursor_byte_pos), (Some(2), 5));
        assert_eq!(view.visible_candidates[0].text, "测试一下");
        assert_eq!(pick(&mut s, "测试"), None);
        // 还没选完时接着敲，加在末尾
        assert_eq!(syllables(&press(&mut s, "ba")), "wo lai ce shi yi xia ba");
        assert_eq!(pick(&mut s, "一下吧").as_deref(), Some("我来测试一下吧"));
    }

    #[test]
    fn editing_in_the_middle_leaves_the_other_syllables_alone() {
        let mut s = session("xiaohe");
        s.touch_syllable_editing = false;
        press(&mut s, "woldceuiyixx");
        // 光标移到 shi 前面，删掉 ce 的 e，再补一个音节
        for _ in 0..3 {
            s.process_key(VirtualKey::Left);
        }
        assert_eq!(s.build_view_model().cursor_byte_pos, 7);
        let view = backspace(&mut s);
        assert_eq!((syllables(&view), view.cursor_byte_pos), ("wo lai c shi yi xia".to_string(), 6));
        assert_eq!(syllables(&press(&mut s, "e")), "wo lai ce shi yi xia");
        assert_eq!(syllables(&press(&mut s, "d")), "wo lai ce d shi yi xia");
        let view = press(&mut s, "e");
        assert_eq!((syllables(&view), view.cursor_byte_pos), ("wo lai ce de shi yi xia".to_string(), 9));
        // 光标停在一个音节的两个键之间：显示在声母后面，向后删的是第二个键
        s.process_key(VirtualKey::Right);
        assert_eq!(s.build_view_model().cursor_byte_pos, 11);
        s.process_key(VirtualKey::Delete);
        assert_eq!(syllables(&s.build_view_model()), "wo lai ce de sh yi xia");
        assert_eq!(s.input_buffer, "woldcedeuyixx");
    }

    /// 词和改过的整句按全拼记，换了方案也认得
    #[test]
    fn memories_are_shared_with_full_pinyin() {
        for (taught_in, used_in) in [("xiaohe", ""), ("", "xiaohe")] {
            let mut s = session(taught_in);
            let typed = |scheme: &str, full: &'static str, xiaohe: &'static str| if scheme.is_empty() { full } else { xiaohe };
            press(&mut s, typed(taught_in, "yishi", "yiui"));
            assert_eq!(pick(&mut s, "遗失").as_deref(), Some("遗失"));
            // 一段段拼出来的整句
            press(&mut s, typed(taught_in, "womenxiacizaitaolunshiyan", "womfxxcizdtclyuiyj"));
            for word in ["我们", "下次再", "讨论"] {
                assert_eq!(pick(&mut s, word), None, "{taught_in}");
            }
            assert_eq!(pick(&mut s, "誓言").as_deref(), Some("我们下次再讨论誓言"));
            // 新词
            press(&mut s, typed(taught_in, "zhangxiaoyan", "vhxnyj"));
            for word in ["章", "小"] {
                assert_eq!(pick(&mut s, word), None);
            }
            assert_eq!(pick(&mut s, "燕").as_deref(), Some("章小燕"));

            s.set_pinyin_scheme(used_in);
            assert_eq!(top(&mut s, typed(used_in, "yishi", "yiui"), 1), ["遗失"], "{taught_in} → {used_in}");
            let sentence = top_with_tag(&mut s, typed(used_in, "womenxiacizaitaolunshiyan", "womfxxcizdtclyuiyj"));
            assert_eq!(sentence, ("我们下次再讨论誓言".to_string(), "[记忆·整句]".to_string()), "{taught_in} → {used_in}");
            assert_eq!(top(&mut s, typed(used_in, "zhangxiaoyan", "vhxnyj"), 1), ["章小燕"], "{taught_in} → {used_in}");
        }
    }

    /// 敲的音节对得上才算同一个词：`xian` 在全拼里记的「西安」，双拼要敲两个音节才有
    #[test]
    fn memories_need_the_same_syllables() {
        let mut s = session("");
        press(&mut s, "xian");
        assert_eq!(pick(&mut s, "西安").as_deref(), Some("西安"));
        s.set_pinyin_scheme("xiaohe");
        assert_eq!(top(&mut s, "xian", 1), ["西安"]);
        press(&mut s, "xm");
        assert!(s.current_candidates.iter().all(|c| c.text != "西安"));
    }

    #[test]
    fn keys_that_also_spell_an_english_word() {
        let mut s = session("xiaohe");
        // 中文读得通的，中文在前，英文第二；选过一次就在前面，中文第二
        assert_eq!(top(&mut s, "code", 2), ["错的", "code"]);
        press(&mut s, "code");
        assert_eq!(pick(&mut s, "code").as_deref(), Some("code"));
        assert_eq!(top(&mut s, "code", 2), ["code", "错的"]);
        press(&mut s, "code");
        let view = s.build_view_model();
        assert_eq!((view.preedit_text.as_str(), view.cursor_byte_pos), ("code", 4));
        // 改选中文又换回来
        assert_eq!(pick(&mut s, "错的").as_deref(), Some("错的"));
        assert_eq!(top(&mut s, "code", 2), ["错的", "code"]);
        // 敲全拼时，cuode 没有 code
        s.set_pinyin_scheme("");
        assert!(!top(&mut s, "cuode", 50).contains(&"code".to_string()));
        assert_eq!(top(&mut s, "code", 1), ["code"]);
        s.set_pinyin_scheme("xiaohe");

        // 中文是硬拼出来的（或么、唐二），或者最后一个音节没敲完、猜的词比英文少见得多（撇脱）：英文在前
        for (keys, english) in [("home", "home"), ("the", "the"), ("ppt", "PPT")] {
            let list = top(&mut s, keys, 2);
            assert!(list[0] == english && !list[1].is_ascii(), "{list:?}");
        }
        assert_eq!(top(&mut s, "key", 2), ["可以", "key"]);
        // 字母和按键一样的（li'ne、de'mo）照同一条规则，不再另外猜 Line、democracy
        for keys in ["line", "demo"] {
            let list = top(&mut s, keys, 50);
            assert_eq!(list.iter().filter(|text| text.is_ascii()).collect::<Vec<_>>(), [keys]);
        }

        // 一个音节：和同音的字按词频一起排，最前第二，最后第六；选过也只到第二，单字不受影响
        assert_eq!(top(&mut s, "ai", 1), ["爱"]);
        press(&mut s, "ui");
        let without_emoji: Vec<_> = s.current_candidates.iter().filter(|c| c.tag != crate::emoji::EMOJI_TAG).collect();
        assert_eq!((without_emoji[0].text.as_str(), without_emoji[5].text.as_str()), ("是", "UI"));
        assert_eq!(pick(&mut s, "UI").as_deref(), Some("UI"));
        assert_eq!(top(&mut s, "ui", 1), ["是"]);
        press(&mut s, "ui");
        assert_eq!(s.current_candidates.iter().filter(|c| c.tag != crate::emoji::EMOJI_TAG).nth(1).unwrap().text, "UI");
        s.cancel_composition();

        // 只敲声母的两个键
        assert_eq!(top(&mut s, "hi", 2)[1], "hi");
        // 读不成中文的就是英文；夹在句子里也认得出来
        assert_eq!(top(&mut s, "work", 1), ["work"]);
        assert_eq!(top(&mut s, "wozdysrust", 1), ["我在用 Rust"]);
        assert_eq!(top(&mut s, "wodeAPI", 1), ["我的 API"]);
        // 敲错一个键、哪种都读不通：末尾照敲的字母也能选
        assert!(top(&mut s, "woaj", 9).contains(&"woaj".to_string()));
        // 中文句子里不冒出英文
        assert!(s.english_in(&["womfqulegsyr", "tauideliyy"]).is_empty());
    }

    /// 三元模型说读得通的短语（题的）也留在英文前面；同样是拼出来的，读不通的（或么）不留
    #[test]
    fn a_plausible_phrase_stays_ahead_of_the_english_word() {
        let mut s = session("xiaohe");
        let words = [("题", -2.0), ("的", -1.5), ("或", -4.0), ("么", -4.0)];
        s.core.set_trigram_lm(Some(small_trigram_lm(&words)));
        let is_phrase = |s: &mut KeySession, keys: &str, text: &str| {
            press(s, keys);
            let phrase = &s.current_candidates[position(s, text)];
            let is_phrase = phrase.segments.len() == 2 && phrase.trigram_score.is_some();
            s.cancel_composition();
            is_phrase
        };
        assert!(is_phrase(&mut s, "tide", "题的") && is_phrase(&mut s, "home", "或么"));
        assert_eq!(top(&mut s, "tide", 2)[1], "tide");
        assert_eq!(top(&mut s, "home", 1), ["home"]);
    }

    /// 只认得这几个字的三元模型（`log10` 概率）
    fn small_trigram_lm(words: &[(&str, f32)]) -> TrigramLm {
        let mut arpa = format!("\\data\\\nngram 1={}\n\n\\1-grams:\n-7.0\t<unk>\n-2.0\t<s>\t0.0\n", words.len() + 2);
        for (word, prob) in words {
            arpa.push_str(&format!("{prob}\t{word}\t0.0\n"));
        }
        arpa.push_str("\n\\end\\\n");
        let path = std::env::temp_dir().join(format!("shuangpin-{}.arpa", std::process::id()));
        std::fs::write(&path, arpa).unwrap();
        let bytes = TrigramLm::build_from_arpa(&path, None).unwrap();
        std::fs::remove_file(&path).unwrap();
        TrigramLm::from_bytes(bytes).unwrap()
    }

    #[test]
    fn a_snapshot_only_fits_the_scheme_it_was_taken_with() {
        let mut s = session("xiaohe");
        press(&mut s, "woldceuiyixx");
        s.click_pinyin_syllable(2, None);
        press(&mut s, "d");
        let view = s.build_view_model();
        assert_eq!((syllables(&view), view.edited_byte_range), ("wo lai d shi yi xia".to_string(), Some((5, 6))));
        let saved = serde_json::to_string(&s.composition_snapshot().unwrap()).unwrap();
        let load = || serde_json::from_str(&saved).unwrap();

        let mut other = session("");
        assert!(other.restore_composition_snapshot(load()).is_none());
        other.set_pinyin_scheme("xiaohe");
        let restored = other.restore_composition_snapshot(load()).unwrap();
        assert_eq!((syllables(&restored), restored.edited_byte_range), (syllables(&view), view.edited_byte_range));
        assert_eq!(syllables(&press(&mut other, "e")), "wo lai de shi yi xia");
        // 全拼的快照和以前一样，没有多出来的字段
        s.set_pinyin_scheme("");
        press(&mut s, "nihao");
        let saved = serde_json::to_string(&s.composition_snapshot().unwrap()).unwrap();
        assert!(!saved.contains("shuangpin") && !saved.contains("key_breaks"), "{saved}");
        assert!(other.restore_composition_snapshot(serde_json::from_str(&saved).unwrap()).is_none());
    }

    #[test]
    fn switching_the_scheme_drops_unfinished_input_and_never_touches_nine_key() {
        let mut s = session("");
        press(&mut s, "nihao");
        s.set_pinyin_scheme("");
        s.set_pinyin_scheme("no such scheme");
        assert!(s.is_composing(), "还是全拼");
        s.set_pinyin_scheme("xiaohe");
        assert!(!s.is_composing());
        assert_eq!(top(&mut s, "nihc", 1), ["你好"]);

        s.set_t9_mode(true);
        assert!(s.shuangpin_scheme().is_none());
        let mut plain = session("");
        plain.set_t9_mode(true);
        for keys in ["64426", "94664486", "9663694224924826586744926"] {
            assert_eq!(top(&mut s, keys, 20), top(&mut plain, keys, 20));
        }
        press(&mut s, "64426");
        s.set_pinyin_scheme("");
        assert!(s.is_composing(), "九宫格的输入不受影响");
    }
}
