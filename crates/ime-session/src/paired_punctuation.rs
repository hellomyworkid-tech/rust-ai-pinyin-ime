//! 成对标点自动补全与选区包裹（对齐水杉 `PairedPunctuationPolicy` / `SelectionWrapPolicy` /
//! `PairedPunctuationHostPolicy.h`），Windows 客户端直接调用，iOS 侧在
//! `PunctuationMap.swift` + `PairedPunctuation.swift` 中保持同一套规则镜像。
//!
//! 只在中文标点模式生效（英文/代码模式原样输出单个符号，不破坏代码输入）：
//! - 输入一个左半符号 → 输出「左半 + 右半」，光标回退到两半之间；
//! - 选中文本后输入成对符号 → 一次输出「左半 + 选区 + 右半」，光标落在右半之后、撤销一步；
//! - 光标右侧正好是自动补出的右半时，按对应的闭合键只跨过它，不写出第二个右半；
//! - 引号共用物理键，成对模式下每次按键都开新的一对（把交替出的右引号改回左引号）。

/// 与栈深度上限对齐（水杉 `_pairedPunctuationStack` / iOS `PairedPunctuationStack.limit`）
pub const PAIRED_PUNCTUATION_MAX_DEPTH: usize = 16;

/// 左半标点 → 对应右半标点。覆盖本仓库中文标点表能输出的左半，以及符号面板的字面前标点。
pub fn paired_closing(opening: char) -> Option<char> {
    match opening {
        '“' => Some('”'),
        '‘' => Some('’'),
        '「' => Some('」'),
        '『' => Some('』'),
        '（' => Some('）'),
        '【' => Some('】'),
        '〖' => Some('〗'),
        '《' => Some('》'),
        '〈' => Some('〉'),
        '｛' => Some('｝'),
        '［' => Some('］'),
        '〔' => Some('〕'),
        _ => None,
    }
}

/// 闭合标点 → 触发它的物理键（用于判断按下的闭合键能否跨过自动补出的右半）。
pub fn closing_step_over_key(closing: char) -> Option<char> {
    match closing {
        '”' | '』' => Some('"'),
        '’' | '」' => Some('\''),
        '）' => Some(')'),
        '】' | '〗' | '］' | '〕' => Some(']'),
        '｝' => Some('}'),
        '》' | '〉' => Some('>'),
        _ => None,
    }
}

/// 成对模式下每按一次引号键都开一对新引号：把交替出的右引号改回同一组的左引号。
/// 不是该键组的右引号时原样返回。
pub fn reopen_paired_quote(key: char, mark: char) -> char {
    match (key, mark) {
        ('"', '”') => '“',
        ('"', '』') => '『',
        ('\'', '’') => '‘',
        ('\'', '」') => '「',
        _ => mark,
    }
}

/// 自动补出右半后，键盘应执行的动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairedAction {
    /// 不做成对处理，原样上屏 `resolved`
    Plain(String),
    /// 用 `opening + selection + closing` 一次替换选区（光标落在右半之后）
    WrapSelection(String),
    /// 上屏 `opening + closing`，光标回退 1 字符居中
    AutoPair(String),
    /// 只把光标右移 1 字符、跨过已自动补出的右半，不上屏任何文本
    StepOver,
}

/// 记录「键盘自动补出的右半」的栈，带编辑器/焦点标识，防止跨输入框或宿主删改后误跨过。
#[derive(Debug, Clone, Default)]
pub struct PairedPunctuationStack {
    entries: Vec<(char, u64)>,
}

impl PairedPunctuationStack {
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn push(&mut self, closing: char, editor: u64) {
        if editor == 0 {
            return;
        }
        self.entries.push((closing, editor));
        if self.entries.len() > PAIRED_PUNCTUATION_MAX_DEPTH {
            self.entries.remove(0);
        }
    }

    /// 按 `key` 上屏 `resolved` 时，判断是否跨过栈顶右半。
    /// `after` 是光标右侧文本：`Some` 时必须以栈顶右半开头（宿主已删改/鼠标移走则清栈），
    /// `None` 表示宿主不提供右侧文本，仅凭栈判断（与参考实现一致）。
    /// 返回 `true` 表示调用方应右移光标 1 字符、不写文本。
    pub fn step_over(&mut self, key: char, resolved: char, editor: u64, after: Option<&str>) -> bool {
        let Some(expected_key) = closing_step_over_key(resolved) else {
            return false;
        };
        let Some(&(top, top_editor)) = self.entries.last() else {
            return false;
        };
        // 键必须能触发这一类闭合符：物理闭合键或字面前标点本身
        if key != expected_key && key != top {
            self.clear();
            return false;
        }
        if top != resolved || top_editor != editor || editor == 0 {
            self.clear();
            return false;
        }
        if let Some(after) = after {
            if !after.starts_with(resolved) {
                self.clear();
                return false;
            }
        }
        self.entries.pop();
        true
    }
}

/// 一次标点按键的统一决策。
///
/// - `key`：触发的物理键（ASCII，如 `"` `(` `)`，或字面前标点）
/// - `resolved`：`smart_chinese_punctuation` 解析出的标点串
/// - `selected_text`：宿主当前选区（空表示无选区）
/// - `after`：光标右侧文本，`None` 表示宿主不提供
/// - `editor`：编辑器/焦点标识，0 表示不做跨过判定
/// - `enabled`：成对符号开关（跟随中文标点模式 + 用户设置）
pub fn resolve_paired_action(
    key: char,
    resolved: &str,
    selected_text: &str,
    after: Option<&str>,
    editor: u64,
    enabled: bool,
    stack: &mut PairedPunctuationStack,
) -> PairedAction {
    if !enabled {
        stack.clear();
        return PairedAction::Plain(resolved.to_string());
    }
    let mut chars = resolved.chars();
    let Some(mark) = chars.next() else {
        return PairedAction::Plain(resolved.to_string());
    };
    // 多字符标点（`……`、`——` 等）不成对
    if chars.next().is_some() {
        return PairedAction::Plain(resolved.to_string());
    }

    // 1) 跨过光标右侧已自动补出的右半（无选区时优先于一切，避免 （内容 后再打 ） 变成 （内容）））；
    //    有选区时不能跨过，应让闭合键去包裹选区
    if selected_text.is_empty()
        && closing_step_over_key(mark).is_some()
        && stack.step_over(key, mark, editor, after)
    {
        return PairedAction::StepOver;
    }

    let opening = reopen_paired_quote(key, mark);
    let Some(closing) = paired_closing(opening) else {
        return PairedAction::Plain(resolved.to_string());
    };

    // 2) 选中文本后输入成对标点：一次写出「左半 + 选区 + 右半」，不动跨过栈
    //    （前后两半都写完，引号交替/书名号嵌套相当于原地两次，回到原处）
    if !selected_text.is_empty() {
        return PairedAction::WrapSelection(format!("{}{}{}", opening, selected_text, closing));
    }

    // 3) 单符号输入：补出右半并记入栈，光标回退到两半之间
    stack.push(closing, editor);
    PairedAction::AutoPair(format!("{}{}", opening, closing))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> u64 {
        42
    }

    #[test]
    fn opening_marks_are_paired() {
        for (open, close) in [
            ('“', '”'), ('‘', '’'), ('「', '」'), ('『', '』'),
            ('（', '）'), ('【', '】'), ('〖', '〗'), ('《', '》'),
            ('〈', '〉'), ('｛', '｝'), ('［', '］'), ('〔', '〕'),
        ] {
            assert_eq!(paired_closing(open), Some(close), "{open}");
            assert_eq!(closing_step_over_key(close).is_some(), true, "{close}");
        }
        for plain in ['。', '，', '、', '”', 'a', '1'] {
            assert_eq!(paired_closing(plain), None, "{plain}");
        }
    }

    #[test]
    fn every_quote_press_reopens_a_fresh_pair() {
        assert_eq!(reopen_paired_quote('"', '”'), '“');
        assert_eq!(reopen_paired_quote('"', '』'), '『');
        assert_eq!(reopen_paired_quote('\'', '’'), '‘');
        assert_eq!(reopen_paired_quote('\'', '」'), '「');
        assert_eq!(reopen_paired_quote('"', '『'), '『');
        assert_eq!(reopen_paired_quote('(', '）'), '）');
    }

    #[test]
    fn typing_opening_mark_auto_closes_and_centers() {
        let mut stack = PairedPunctuationStack::default();
        assert_eq!(
            resolve_paired_action('"', "“", "", Some(""), editor(), true, &mut stack),
            PairedAction::AutoPair("“”".into())
        );
        assert_eq!(
            resolve_paired_action('(', "（", "", Some(""), editor(), true, &mut stack),
            PairedAction::AutoPair("（）".into())
        );
        assert_eq!(
            resolve_paired_action('<', "《", "", Some(""), editor(), true, &mut stack),
            PairedAction::AutoPair("《》".into())
        );
    }

    #[test]
    fn closing_key_steps_over_auto_inserted_half() {
        let mut stack = PairedPunctuationStack::default();
        resolve_paired_action('(', "（", "", Some(""), editor(), true, &mut stack);
        // 光标在两半之间，右侧是自动补出的 ）：按 ) 只跨过
        assert_eq!(
            resolve_paired_action(')', "）", "", Some("）abc"), editor(), true, &mut stack),
            PairedAction::StepOver
        );
        assert!(stack.is_empty());
        // 再按一次 )：栈已空，正常输出
        assert_eq!(
            resolve_paired_action(')', "）", "", Some("abc"), editor(), true, &mut stack),
            PairedAction::Plain("）".into())
        );
    }

    #[test]
    fn quote_closing_key_steps_over_with_corner_style() {
        let mut stack = PairedPunctuationStack::default();
        resolve_paired_action('"', "『", "", Some(""), editor(), true, &mut stack);
        assert_eq!(
            resolve_paired_action('"', "』", "", Some("』"), editor(), true, &mut stack),
            PairedAction::StepOver
        );
    }

    #[test]
    fn step_over_declines_when_host_removed_the_closing_half() {
        let mut stack = PairedPunctuationStack::default();
        resolve_paired_action('(', "（", "", Some(""), editor(), true, &mut stack);
        assert_eq!(
            resolve_paired_action(')', "）", "", Some("abc"), editor(), true, &mut stack),
            PairedAction::Plain("）".into())
        );
        assert!(stack.is_empty());
    }

    #[test]
    fn step_over_declines_across_editors() {
        let mut stack = PairedPunctuationStack::default();
        resolve_paired_action('(', "（", "", Some(""), 1, true, &mut stack);
        assert_eq!(
            resolve_paired_action(')', "）", "", Some("）"), 2, true, &mut stack),
            PairedAction::Plain("）".into())
        );
    }

    #[test]
    fn selection_wraps_in_one_shot_and_keeps_stack() {
        let mut stack = PairedPunctuationStack::default();
        assert_eq!(
            resolve_paired_action('"', "”", "你好", Some(""), editor(), true, &mut stack),
            PairedAction::WrapSelection("“你好”".into())
        );
        assert!(stack.is_empty());
        assert_eq!(
            resolve_paired_action('(', "（", "内容", Some(""), editor(), true, &mut stack),
            PairedAction::WrapSelection("（内容）".into())
        );
        assert_eq!(
            resolve_paired_action('<', "《", "标题", Some(""), editor(), true, &mut stack),
            PairedAction::WrapSelection("《标题》".into())
        );
    }

    #[test]
    fn disabled_leaves_punctuation_untouched_and_clears_stack() {
        let mut stack = PairedPunctuationStack::default();
        resolve_paired_action('(', "（", "", Some(""), editor(), true, &mut stack);
        assert!(!stack.is_empty());
        assert_eq!(
            resolve_paired_action(')', "）", "", Some("）"), editor(), false, &mut stack),
            PairedAction::Plain("）".into())
        );
        assert!(stack.is_empty());
        assert_eq!(
            resolve_paired_action('(', "（", "内容", Some(""), editor(), false, &mut stack),
            PairedAction::Plain("（".into())
        );
    }

    #[test]
    fn multi_char_punctuation_is_never_paired() {
        let mut stack = PairedPunctuationStack::default();
        assert_eq!(
            resolve_paired_action('^', "……", "", Some(""), editor(), true, &mut stack),
            PairedAction::Plain("……".into())
        );
        assert!(stack.is_empty());
    }

    #[test]
    fn selection_takes_precedence_over_step_over() {
        let mut stack = PairedPunctuationStack::default();
        resolve_paired_action('(', "（", "", Some(""), editor(), true, &mut stack);
        // 光标右侧正好是自动补出的右半，但同时有选区：应包裹选区而不是跨过
        assert_eq!(
            resolve_paired_action('(', "（", "内容", Some("）"), editor(), true, &mut stack),
            PairedAction::WrapSelection("（内容）".into())
        );
    }

    #[test]
    fn stack_depth_is_capped() {
        let mut stack = PairedPunctuationStack::default();
        for _ in 0..PAIRED_PUNCTUATION_MAX_DEPTH + 5 {
            stack.push('）', editor());
        }
        assert_eq!(stack.entries.len(), PAIRED_PUNCTUATION_MAX_DEPTH);
    }
}
