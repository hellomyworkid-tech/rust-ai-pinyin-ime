//! 引擎封装与 C 接口的集成测试。用仓库里的词库（没有完整词库时退回种子词库）。

use ime_ffi::*;
use serde_json::Value;
use std::ffi::{c_char, CStr, CString};
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

/// 词库文件路径；文件不存在时先用种子词表生成一份
fn lexicon_path() -> PathBuf {
    let root = repo_root();
    ime_lexicon::CompiledLexicon::load_or_build_default(root.clone()).expect("lexicon");
    root.join("data/compiled/merged_lexicon.bin")
}

fn engine() -> ImeEngine {
    ImeEngine::open(&lexicon_path(), None).expect("open engine")
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("bad JSON {text}: {e}"))
}

fn type_letters(engine: &ImeEngine, letters: &str) -> Value {
    let mut last = Value::Null;
    for ch in letters.chars() {
        last = json(&engine.key(IME_KEY_CHAR, ch as u32));
        assert_eq!(last["action"], "update", "typing {ch:?} in {letters:?}: {last}");
    }
    last
}

/// 等到最后这一键的模型结果。前面某一键的结果也会发通知，收到一次不代表等到了
fn wait_for_ai(engine: &ImeEngine, rx: &mpsc::Receiver<()>) {
    while engine.ai_result_pending() && rx.recv_timeout(Duration::from_secs(20)).is_ok() {}
    assert!(!engine.ai_result_pending(), "模型一直没有结果");
}

fn top_text(envelope: &Value) -> &str {
    envelope["view"]["visible_candidates"][0]["text"]
        .as_str()
        .unwrap_or("")
}

#[test]
fn typing_and_space_commits_top_candidate() {
    let engine = engine();
    assert!(!engine.is_composing());
    let last = type_letters(&engine, "nihao");
    assert!(engine.is_composing());
    assert_eq!(top_text(&last), "你好");
    assert_eq!(last["view"]["visible"], true);
    assert_eq!(last["view"]["preedit_text"], "ni'hao");
    assert_eq!(last["view"]["page_size"], DEFAULT_PAGE_SIZE);
    assert_eq!(last["view"]["composed_full_sentence"], "你好");
    assert_eq!(last["view"]["syllable_spans"][1]["code_key"], "hao");

    let commit = json(&engine.key(IME_KEY_SPACE, 0));
    assert_eq!(commit["action"], "commit");
    assert_eq!(commit["text"], "你好");
    assert_eq!(commit["view"]["visible"], false);
    assert!(!engine.is_composing());
    assert_eq!(json(&engine.view())["visible"], false);
}

#[test]
fn candidates_carry_only_the_fields_the_host_uses() {
    let engine = engine();
    let last = type_letters(&engine, "nihao");
    let candidate = last["view"]["visible_candidates"][0].as_object().unwrap();
    let mut keys: Vec<&str> = candidate.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["ai_boosted", "consumed_len", "preedit", "tag", "text"]);
    assert_eq!(candidate["consumed_len"], 5);
    // 整句预览的分段是 ["文字", 是否已选定] 这样的二元组
    assert_eq!(last["view"]["full_sentence_parts"][0][0], "你好");
    assert_eq!(last["view"]["full_sentence_parts"][0][1], false);
}

#[test]
fn idle_keys_pass_through() {
    let engine = engine();
    for kind in [
        IME_KEY_SPACE,
        IME_KEY_ENTER,
        IME_KEY_BACKSPACE,
        IME_KEY_ESCAPE,
        IME_KEY_PAGE_UP,
        IME_KEY_PAGE_DOWN,
        IME_KEY_CURSOR_LEFT,
        IME_KEY_CURSOR_RIGHT,
        99,
    ] {
        assert_eq!(json(&engine.key(kind, 0))["action"], "pass", "kind {kind}");
    }
    assert_eq!(json(&engine.select_candidate(0))["action"], "pass");
    assert_eq!(json(&engine.tap_syllable(0))["action"], "pass");
    assert_eq!(json(&engine.commit_full_sentence())["action"], "pass");
    // 空闲时的大写字母、标点、数字、非法码点都交还给宿主
    for value in ['A' as u32, ',' as u32, '1' as u32, '\'' as u32, '你' as u32, 0xD800] {
        assert_eq!(json(&engine.key(IME_KEY_CHAR, value))["action"], "pass", "{value:#x}");
    }
    assert!(!engine.is_composing());
}

#[test]
fn punctuation_never_joins_the_composition() {
    let engine = engine();
    type_letters(&engine, "nihao");
    assert_eq!(json(&engine.key(IME_KEY_CHAR, ',' as u32))["action"], "pass");
    assert_eq!(json(&engine.key(IME_KEY_CHAR, '5' as u32))["action"], "pass");
    assert_eq!(json(&engine.view())["preedit_text"], "ni'hao");
    // 宿主的做法：先整句上屏，再自己插入标点
    let commit = json(&engine.commit_full_sentence());
    assert_eq!(commit["action"], "commit");
    assert_eq!(commit["text"], "你好");
}

#[test]
fn enter_commits_raw_letters_and_escape_cancels() {
    let engine = engine();
    type_letters(&engine, "nihao");
    let commit = json(&engine.key(IME_KEY_ENTER, 0));
    assert_eq!(commit["action"], "commit");
    assert_eq!(commit["text"], "nihao");

    type_letters(&engine, "nihao");
    let cancelled = json(&engine.key(IME_KEY_ESCAPE, 0));
    assert_eq!(cancelled["action"], "update");
    assert_eq!(cancelled["view"]["visible"], false);
    assert!(!engine.is_composing());

    type_letters(&engine, "ni");
    engine.reset();
    assert!(!engine.is_composing());
    assert_eq!(json(&engine.view())["visible"], false);
}

#[test]
fn backspace_edits_then_empties_the_composition() {
    let engine = engine();
    type_letters(&engine, "ni");
    let one = json(&engine.key(IME_KEY_BACKSPACE, 0));
    assert_eq!(one["action"], "update");
    assert_eq!(one["view"]["preedit_text"], "n");
    let none = json(&engine.key(IME_KEY_BACKSPACE, 0));
    assert_eq!(none["action"], "update");
    assert_eq!(none["view"]["visible"], false);
    assert!(!engine.is_composing());
    assert_eq!(json(&engine.key(IME_KEY_BACKSPACE, 0))["action"], "pass");
}

#[test]
fn english_toggle() {
    let engine = engine();
    assert!(!engine.is_english());
    let toggled = json(&engine.key(IME_KEY_TOGGLE_ENGLISH, 0));
    assert_eq!(toggled["action"], "update");
    assert_eq!(toggled["view"]["visible"], false);
    assert!(engine.is_english());
    assert_eq!(json(&engine.key(IME_KEY_CHAR, 'n' as u32))["action"], "pass");
    assert_eq!(json(&engine.key(IME_KEY_SPACE, 0))["action"], "pass");
    engine.key(IME_KEY_TOGGLE_ENGLISH, 0);
    assert!(!engine.is_english());

    // 输入中途切换：原样字母上屏，进入英文
    type_letters(&engine, "nihao");
    let commit = json(&engine.key(IME_KEY_TOGGLE_ENGLISH, 0));
    assert_eq!(commit["action"], "commit");
    assert_eq!(commit["text"], "nihao");
    assert!(engine.is_english());
    assert!(!engine.is_composing());
}

#[test]
fn uppercase_is_kept_inside_a_composition() {
    let engine = engine();
    type_letters(&engine, "wozaiyong");
    let upper = json(&engine.key(IME_KEY_CHAR, 'R' as u32));
    assert_eq!(upper["action"], "update");
    assert!(engine.is_composing());
}

#[test]
fn selecting_a_prefix_candidate_pins_it_and_the_rest_follows() {
    let engine = engine();
    let last = type_letters(&engine, "jintiantianqihenhao");
    let candidates = last["view"]["visible_candidates"].as_array().unwrap();
    // 找一个只覆盖前半段的候选（「今天」）
    let (index, _) = candidates
        .iter()
        .enumerate()
        .find(|(_, c)| c["text"] == "今天")
        .expect("prefix candidate 今天");
    let pinned = json(&engine.select_candidate(index));
    assert_eq!(pinned["action"], "update", "{pinned}");
    assert!(engine.is_composing());
    let parts = pinned["view"]["full_sentence_parts"].as_array().unwrap();
    assert_eq!(parts[0][0], "今天");
    assert_eq!(parts[0][1], true);
    assert!(pinned["view"]["active_syllable_index"].as_u64().is_some());

    // 越界下标只刷新视图
    let out_of_range = json(&engine.select_candidate(100_000));
    assert_eq!(out_of_range["action"], "update");

    let commit = json(&engine.commit_full_sentence());
    assert_eq!(commit["action"], "commit");
    assert!(commit["text"].as_str().unwrap().starts_with("今天"));
    assert!(!engine.is_composing());
}

#[test]
fn tapping_a_syllable_toggles_single_syllable_mode() {
    let engine = engine();
    type_letters(&engine, "nihao");
    let tapped = json(&engine.tap_syllable(0));
    assert_eq!(tapped["action"], "update");
    assert_eq!(tapped["view"]["active_syllable_index"], 0);
    assert_eq!(tapped["view"]["cursor_byte_pos"], 0);
    let again = json(&engine.tap_syllable(0));
    assert_eq!(again["view"]["active_syllable_index"], Value::Null);
    assert_eq!(top_text(&again), "你好");
    // 不存在的音节：视图不变
    let missing = json(&engine.tap_syllable(42));
    assert_eq!(missing["action"], "update");
    assert_eq!(missing["view"]["active_syllable_index"], Value::Null);
}

#[test]
fn typing_after_tapping_a_syllable_replaces_that_syllable() {
    let engine = engine();
    type_letters(&engine, "zhongguoneiyoueuv");
    let tapped = json(&engine.tap_syllable(2));
    assert_eq!(tapped["view"]["active_syllable_index"], 2);
    assert_eq!(tapped["view"]["syllable_spans"][2]["code_key"], "nei");

    let edited = type_letters(&engine, "mei");
    assert_eq!(edited["view"]["active_syllable_index"], Value::Null);
    assert_eq!(edited["view"]["edited_byte_range"], serde_json::json!([8, 11]));
    assert_eq!(edited["view"]["syllable_spans"][2]["code_key"], "mei");
    assert_eq!(edited["view"]["syllable_spans"][3]["code_key"], "you");
    assert!(
        top_text(&edited).starts_with("中国没有"),
        "expected top candidate to start with 中国没有, got {}",
        top_text(&edited)
    );

    // 单音节改写为双音节（wo -> tamen）：edited_byte_range 覆盖 ta 与 men，再点 ta 进入单音节选词并清除 edited_byte_range
    engine.reset();
    let initial = type_letters(&engine, "nihaowozaizheli");
    assert!(initial["view"].get("edited_byte_range").is_none());
    engine.tap_syllable(2);
    let rewritten = type_letters(&engine, "tamen");
    assert_eq!(rewritten["view"]["edited_byte_range"], serde_json::json!([5, 10]));
    assert_eq!(rewritten["view"]["composed_full_sentence"], "你好他们在这里");
    let retapped = json(&engine.tap_syllable(2));
    assert!(retapped["view"].get("edited_byte_range").is_none());
    assert_eq!(retapped["view"]["active_syllable_index"], 2);

    // 再点一次同一音节退出单音节选中后，打字照常接在句尾
    engine.reset();
    type_letters(&engine, "nihao");
    engine.tap_syllable(0);
    engine.tap_syllable(0);
    let appended = type_letters(&engine, "ma");
    assert_eq!(appended["view"]["preedit_text"], "ni'hao'ma");

    // 已满 MAX_COMPOSITION_BYTES 时，点选一个音节仍可用不超过剩余空间的字母改写它
    engine.reset();
    let full = "nihao".repeat(MAX_COMPOSITION_BYTES / 5);
    type_letters(&engine, &full);
    engine.tap_syllable(0); // 选中 "ni"（2 字节）
    let m1 = json(&engine.key(IME_KEY_CHAR, 'w' as u32));
    assert_eq!(m1["view"]["syllable_spans"][0]["code_key"], "w");
    let m2 = json(&engine.key(IME_KEY_CHAR, 'o' as u32));
    assert_eq!(m2["view"]["syllable_spans"][0]["code_key"], "wo");
    // 再次达到 100 字节上限：第 3 个字母被吃掉
    let swallowed = json(&engine.key(IME_KEY_CHAR, 'a' as u32));
    assert_eq!(swallowed["view"], m2["view"]);
}

#[test]
fn cursor_keys_move_by_syllable() {
    let engine = engine();
    type_letters(&engine, "nihao");
    let left = json(&engine.key(IME_KEY_CURSOR_LEFT, 0));
    assert_eq!(left["view"]["active_syllable_index"], 1);
    let left = json(&engine.key(IME_KEY_CURSOR_LEFT, 0));
    assert_eq!(left["view"]["active_syllable_index"], 0);
    let right = json(&engine.key(IME_KEY_CURSOR_RIGHT, 0));
    assert_eq!(right["view"]["active_syllable_index"], 1);
    let right = json(&engine.key(IME_KEY_CURSOR_RIGHT, 0));
    assert_eq!(right["view"]["active_syllable_index"], Value::Null);
}

#[test]
fn paging() {
    let engine = engine();
    engine.configure(r#"{"page_size":3}"#).unwrap();
    let first = type_letters(&engine, "shi");
    assert_eq!(first["view"]["page_size"], 3);
    assert_eq!(first["view"]["page_index"], 0);
    assert_eq!(first["view"]["visible_candidates"].as_array().unwrap().len(), 3);
    let total = first["view"]["total_candidates"].as_u64().unwrap();
    assert!(total > 3, "shi should have more than one page, got {total}");
    let second = json(&engine.key(IME_KEY_PAGE_DOWN, 0));
    assert_eq!(second["view"]["page_index"], 1);
    assert_ne!(top_text(&second), top_text(&first));
    let back = json(&engine.key(IME_KEY_PAGE_UP, 0));
    assert_eq!(back["view"]["page_index"], 0);
    assert_eq!(top_text(&back), top_text(&first));
}

#[test]
fn space_after_paging_commits_the_first_candidate() {
    // 触屏键盘翻页只是为了多取候选，高亮的始终是全部候选里的第 0 个。
    // 以前空格提交的是「引擎停着的那一页」的第一个：shi、翻一页、空格，上屏的是第 30 个候选「诗」
    for letters in ["shi", "woxiangqugongyuan"] {
        let plain = engine();
        let first = type_letters(&plain, letters);
        let expected = json(&plain.key(IME_KEY_SPACE, 0));
        assert_eq!(expected["action"], "commit", "{letters}");
        assert_eq!(expected["text"], top_text(&first), "{letters}");

        let paged = engine();
        let first = type_letters(&paged, letters);
        let total = first["view"]["total_candidates"].as_u64().unwrap();
        assert!(total > DEFAULT_PAGE_SIZE as u64, "{letters} needs a second page, got {total}");
        let second = json(&paged.key(IME_KEY_PAGE_DOWN, 0));
        assert_eq!(second["view"]["page_index"], 1);
        assert_ne!(top_text(&second), top_text(&first));
        let commit = json(&paged.key(IME_KEY_SPACE, 0));
        assert_eq!(commit, expected, "{letters}: paging must not change what Space commits");
        assert!(!paged.is_composing());
    }
}

#[test]
fn candidates_returns_any_range_without_moving_the_engine() {
    let engine = engine();
    // 没有输入：空
    assert_eq!(json(&engine.candidates(0, 30)), json(r#"{"total":0,"offset":0,"candidates":[]}"#));

    let first = type_letters(&engine, "shi");
    let total = first["view"]["total_candidates"].as_u64().unwrap() as usize;
    assert!(total > 2 * DEFAULT_PAGE_SIZE, "shi should fill more than two pages, got {total}");

    // 第 0 段与视图里的第一页相同，候选对象的字段也相同
    let head = json(&engine.candidates(0, DEFAULT_PAGE_SIZE));
    assert_eq!(head["total"], total);
    assert_eq!(head["offset"], 0);
    assert_eq!(head["candidates"], first["view"]["visible_candidates"]);

    // 后面的段与翻页看到的相同（另开一个引擎去翻页，对照用）
    let reference = engine_with_input("shi");
    let second_page = json(&reference.key(IME_KEY_PAGE_DOWN, 0));
    let more = json(&engine.candidates(DEFAULT_PAGE_SIZE, DEFAULT_PAGE_SIZE));
    assert_eq!(more["total"], total);
    assert_eq!(more["offset"], DEFAULT_PAGE_SIZE);
    assert_eq!(more["candidates"], second_page["view"]["visible_candidates"]);

    // 任意起点和长度；末尾不足的只给剩下的；越界给空
    let tail = json(&engine.candidates(total - 2, 10));
    assert_eq!(tail["candidates"].as_array().unwrap().len(), 2);
    assert_eq!(tail["offset"], total - 2);
    let beyond = json(&engine.candidates(total + 5, 10));
    assert_eq!(beyond["total"], total);
    assert_eq!(beyond["offset"], total + 5);
    assert_eq!(beyond["candidates"].as_array().unwrap().len(), 0);
    assert_eq!(json(&engine.candidates(0, 0))["candidates"].as_array().unwrap().len(), 0);
    assert_eq!(json(&engine.candidates(usize::MAX, usize::MAX))["candidates"].as_array().unwrap().len(), 0);
    // 一次最多 MAX_CANDIDATES_PER_CALL 个
    let all = json(&engine.candidates(0, usize::MAX));
    assert_eq!(all["candidates"].as_array().unwrap().len(), total.min(MAX_CANDIDATES_PER_CALL));

    // 引擎一直停在第 0 页：视图没变，空格提交的还是第一个候选，下标与点选一致
    let view = json(&engine.view());
    assert_eq!(view, first["view"]);
    let picked = more["candidates"][3]["text"].as_str().unwrap().to_string();
    let commit = json(&engine.select_candidate(DEFAULT_PAGE_SIZE + 3));
    assert_eq!(commit["text"], picked.as_str());

    // （刚才的点选被个人词库记住了，首选可能已经换了：与这一次的首选比）
    let again = type_letters(&engine, "shi");
    engine.candidates(DEFAULT_PAGE_SIZE, DEFAULT_PAGE_SIZE);
    let commit = json(&engine.key(IME_KEY_SPACE, 0));
    assert_eq!(commit["text"], top_text(&again));
}

fn engine_with_input(letters: &str) -> ImeEngine {
    let engine = engine();
    type_letters(&engine, letters);
    engine
}

/// 在已选定的多音节片段里再次改选：前面剩下的 `s` 和后面锁定的 `hui` 可以拼成一个音节
fn repick_inside_a_picked_word(engine: &ImeEngine) -> Value {
    let typed = type_letters(engine, "shyuan");
    let prefix = typed["view"]["visible_candidates"].as_array().unwrap().iter().position(|c| c["text"] == "时候");
    assert_eq!(json(&engine.select_candidate(prefix.expect("前缀词「时候」")))["action"], "update");
    type_letters(engine, "hao");
    let tapped = json(&engine.tap_syllable(1));
    let picked = tapped["view"]["visible_candidates"][1]["text"].as_str().unwrap().to_string();
    let out = json(&engine.select_candidate(1));
    assert_eq!(out["action"], "update");
    assert!(engine.is_composing());
    assert!(top_text(&out).ends_with(&picked), "首选里要有刚选的「{picked}」：{out}");
    assert_eq!(out["view"]["composed_full_sentence"], out["view"]["visible_candidates"][0]["text"]);
    out
}

#[test]
fn repicking_inside_a_picked_word_can_be_committed() {
    // 回车：已选定的词加剩下的字母原样
    let by_enter = engine();
    repick_inside_a_picked_word(&by_enter);
    let raw = json(&by_enter.key(IME_KEY_ENTER, 0));
    assert_eq!(raw["action"], "commit");
    assert!(raw["text"].as_str().unwrap().starts_with('s'), "{raw}");

    // 整句上屏和空格：首选
    let by_commit = engine();
    let shown = repick_inside_a_picked_word(&by_commit);
    let commit = json(&by_commit.commit_full_sentence());
    assert_eq!(commit["action"], "commit");
    assert_eq!(commit["text"], top_text(&shown));
    assert!(!by_commit.is_composing());

    let by_space = engine();
    let shown = repick_inside_a_picked_word(&by_space);
    let commit = json(&by_space.key(IME_KEY_SPACE, 0));
    assert_eq!(commit["action"], "commit");
    assert_eq!(commit["text"], top_text(&shown));
    assert!(!by_space.is_composing());
}

#[test]
fn cursor_keys_never_pass_while_composing() {
    let engine = engine();
    repick_inside_a_picked_word(&engine);
    // 以前：没有音节可移动时光标右移返回 pass，宿主会去移动输入框里的光标
    for kind in [IME_KEY_CURSOR_RIGHT, IME_KEY_CURSOR_LEFT, IME_KEY_CURSOR_RIGHT] {
        let moved = json(&engine.key(kind, 0));
        assert_eq!(moved["action"], "update", "kind {kind}");
        assert_eq!(moved["view"]["visible"], true);
        assert!(engine.is_composing());
    }
    engine.reset();
    // 空闲时照旧放行
    assert_eq!(json(&engine.key(IME_KEY_CURSOR_RIGHT, 0))["action"], "pass");
    assert_eq!(json(&engine.key(IME_KEY_CURSOR_LEFT, 0))["action"], "pass");
}

#[test]
fn composition_length_is_capped() {
    let engine = engine();
    let syllables = "nihao".repeat(MAX_COMPOSITION_BYTES / 5);
    assert_eq!(syllables.len(), MAX_COMPOSITION_BYTES);
    let full = type_letters(&engine, &syllables);
    let letters_in = |view: &Value| -> usize {
        view["preedit_text"].as_str().unwrap().chars().filter(|c| c.is_ascii_alphabetic()).count()
    };
    assert_eq!(letters_in(&full["view"]), MAX_COMPOSITION_BYTES);

    // 到了上限：字母和分词符被吃掉，视图原样返回
    for ch in ['a', 'Z', '\''] {
        let swallowed = json(&engine.key(IME_KEY_CHAR, ch as u32));
        assert_eq!(swallowed["action"], "update", "{ch:?}");
        assert_eq!(swallowed["view"], full["view"], "{ch:?}");
    }
    assert_eq!(json(&engine.view()), full["view"]);
    // 标点和数字照旧交还宿主
    assert_eq!(json(&engine.key(IME_KEY_CHAR, ',' as u32))["action"], "pass");

    // 退格腾出位置之后又可以输入；仍然不能超过上限
    let shorter = json(&engine.key(IME_KEY_BACKSPACE, 0));
    assert_eq!(letters_in(&shorter["view"]), MAX_COMPOSITION_BYTES - 1);
    let again = json(&engine.key(IME_KEY_CHAR, 'o' as u32));
    assert_eq!(letters_in(&again["view"]), MAX_COMPOSITION_BYTES);
    let swallowed = json(&engine.key(IME_KEY_CHAR, 'n' as u32));
    assert_eq!(swallowed["view"], again["view"]);

    // 照常上屏
    let commit = json(&engine.commit_full_sentence());
    assert_eq!(commit["action"], "commit");
    assert!(commit["text"].as_str().unwrap().starts_with("你好"), "{commit}");
    assert!(!engine.is_composing());
}

#[test]
fn configure_applies_fuzzy_and_scene_and_rejects_bad_json() {
    let engine = engine();
    assert!(engine.configure("not json").is_err());
    assert!(engine.configure(r#"{"scene":"Nowhere"}"#).is_err());
    assert!(engine.configure("{}").is_ok());
    assert!(engine
        .configure(r#"{"fuzzy":{"z_zh":false,"c_ch":false,"s_sh":false,"n_l":false,"f_h":false,"in_ing":false,"en_eng":false,"an_ang":false,"typo_correction":true},"scene":"Chat","unknown":1}"#)
        .is_ok());

    // 模糊音 s/sh：关掉时 "si" 的候选里没有「是」，打开后有
    let has = |engine: &ImeEngine, text: &str| -> bool {
        let last = type_letters(engine, "si");
        let found = last["view"]["visible_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["text"] == text);
        engine.reset();
        found
    };
    assert!(!has(&engine, "是"));
    engine.configure(r#"{"fuzzy":{"s_sh":true}}"#).unwrap();
    assert!(has(&engine, "是"));
}

/// 双拼时视图里的拼音、音节、光标和候选长度都按换成的全拼算，和敲全拼时一样
#[test]
fn shuangpin_views_look_like_full_pinyin() {
    let full = engine();
    let double = engine();
    double.configure(r#"{"pinyin_scheme":"xiaohe"}"#).unwrap();
    let expected = type_letters(&full, "womenxiawujian");
    let shown = type_letters(&double, "womfxxwujm");
    assert_eq!(top_text(&shown), "我们下午见");
    for field in ["preedit_text", "cursor_byte_pos", "composed_full_sentence"] {
        assert_eq!(shown["view"][field], expected["view"][field], "{field}");
    }
    let codes = |v: &Value| -> Vec<(Value, Value, Value)> {
        let spans = v["view"]["syllable_spans"].as_array().unwrap();
        spans.iter().map(|s| (s["start"].clone(), s["end"].clone(), s["code_key"].clone())).collect()
    };
    assert_eq!(codes(&shown), codes(&expected));
    // 前缀候选的长度也是全拼的字母数；分页接着要的候选和视图里的一样
    let list = json(&double.candidates(0, 200));
    let prefix = list["candidates"].as_array().unwrap().iter().find(|c| c["text"] == "我们").unwrap();
    assert_eq!(prefix["consumed_len"], "women".len());
    assert_eq!(list["candidates"][0], shown["view"]["visible_candidates"][0]);

    // 退格一次退一个键，再敲完
    assert_eq!(json(&double.key(IME_KEY_BACKSPACE, 0))["view"]["preedit_text"], "wo'men'xia'wu'j");
    assert_eq!(json(&double.key(IME_KEY_CHAR, 'm' as u32))["view"], shown["view"]);
    assert_eq!(json(&double.key(IME_KEY_SPACE, 0))["text"], "我们下午见");

    // 换回全拼（空的和不认识的方案都是全拼），放弃没上屏的输入
    for scheme in ["", "no-such-scheme"] {
        double.configure(r#"{"pinyin_scheme":"xiaohe"}"#).unwrap();
        type_letters(&double, "ni");
        double.configure(&format!(r#"{{"pinyin_scheme":"{scheme}"}}"#)).unwrap();
        assert!(!double.is_composing());
        assert_eq!(top_text(&type_letters(&double, "women")), "我们");
    }
    // 别的设置不动方案，也不打断输入
    double.configure(r#"{"pinyin_scheme":"xiaohe"}"#).unwrap();
    let has_emoji = |view: &Value| {
        view["visible_candidates"].as_array().unwrap().iter().any(|c| c["tag"] == "[表情]")
    };
    assert!(has_emoji(&type_letters(&double, "mc")["view"]));
    double.configure(r#"{"emoji":false,"pinyin_scheme":"xiaohe"}"#).unwrap();
    let view = json(&double.view());
    assert_eq!(view["preedit_text"], "mao");
    assert!(!has_emoji(&view), "{view}");
}

/// 双拼：选字、点音节以后，没动过的音节读法不变；敲错的一对键改对一个就拼回来；收起键盘再打开也一样
#[test]
fn shuangpin_keeps_its_reading_while_editing() {
    let open = || {
        let engine = engine();
        engine.configure(r#"{"pinyin_scheme":"xiaohe"}"#).unwrap();
        engine
    };
    let engine = open();
    let typed = type_letters(&engine, "wmhc");
    assert_eq!(typed["view"]["preedit_text"], "w'm'hao");
    let list = json(&engine.candidates(0, 200));
    let me = list["candidates"].as_array().unwrap().iter().position(|c| c["text"] == "我").unwrap();
    let picked = json(&engine.select_candidate(me));
    assert_eq!((&picked["action"], &picked["view"]["preedit_text"]), (&Value::from("update"), &Value::from("w'm'hao")));
    let restored = json(&open().restore_snapshot(&engine.snapshot().unwrap()));
    assert_eq!(restored["view"], picked["view"]);
    // 打开别的设置不动读法
    engine.configure(r#"{"emoji":false,"fuzzy":{"s_sh":true}}"#).unwrap();
    assert_eq!(json(&engine.view())["preedit_text"], "w'm'hao");
    engine.reset();

    type_letters(&engine, "wobvnihc");
    assert_eq!(json(&engine.tap_syllable(2))["view"]["preedit_text"], "wo'b'zh'ni'hao");
    let fixed = type_letters(&engine, "u");
    assert_eq!(fixed["view"]["preedit_text"], "wo'bu'ni'hao");
    assert_eq!(fixed["view"]["composed_full_sentence"], "我不你好");
    let restored = json(&open().restore_snapshot(&engine.snapshot().unwrap()));
    assert_eq!(restored["view"], fixed["view"]);
}

/// 1.6.0 的个人词库里可能有单敲 `a` 选「安」留下的 `a` → 安：不影响敲全了的 a，也不从文件里删掉
#[test]
fn unfinished_syllables_in_an_old_user_dictionary_do_no_harm() {
    let dir = std::env::temp_dir().join(format!("ime-ffi-unfinished-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("user_dict.json");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let record = |code: &str, text: &str| {
        serde_json::json!({"text": text, "code_key": code, "dynamic_score": 12.0, "last_updated_secs": now,
            "commit_count": 5, "last_seq": 5, "explicit_count": 5})
    };
    let saved = serde_json::json!({
        "records": {"a\t安": record("a", "安"), "shiyan\t誓言": record("shiyan", "誓言")},
        "custom_words": {"a": ["安"], "shiyan": ["誓言"]},
        "user_bigrams": {}, "decay_lambda": 0.0000011, "next_seq": 6
    });
    std::fs::write(&path, saved.to_string()).unwrap();
    let engine = ImeEngine::open(&lexicon_path(), Some(&path)).unwrap();
    let top = |keys: &str| {
        let top = top_text(&type_letters(&engine, keys)).to_string();
        engine.reset();
        top
    };
    assert_eq!((top("a").as_str(), top("shiyan").as_str()), ("啊", "誓言"));
    engine.configure(r#"{"pinyin_scheme":"xiaohe"}"#).unwrap();
    assert_eq!((top("aa").as_str(), top("a").as_str(), top("uiyj").as_str()), ("啊", "安", "誓言"));
    assert_eq!(engine.user_dict_count(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 长度上限管的是解码要处理的字母数，双拼也按换成的全拼算
#[test]
fn shuangpin_length_is_capped_by_letters() {
    let engine = engine();
    engine.configure(r#"{"pinyin_scheme":"xiaohe"}"#).unwrap();
    // 双 ul：两个键，六个字母
    let full = type_letters(&engine, &"ul".repeat(MAX_COMPOSITION_BYTES));
    let letters = full["view"]["preedit_text"].as_str().unwrap().replace('\'', "");
    assert!((MAX_COMPOSITION_BYTES..MAX_COMPOSITION_BYTES + 6).contains(&letters.len()), "{}", letters.len());
    assert_eq!(json(&engine.key(IME_KEY_CHAR, 'n' as u32))["view"], full["view"]);
}

/// 设置里列方案、键帽上标韵母用的表
#[test]
fn shuangpin_schemes_list_what_each_key_types() {
    let text = unsafe {
        let raw = ime_shuangpin_schemes();
        let text = CStr::from_ptr(raw).to_str().unwrap().to_string();
        ime_string_free(raw);
        text
    };
    let schemes = json(&text);
    let xiaohe = &schemes[0];
    assert_eq!((&xiaohe["id"], &xiaohe["name"]), (&Value::from("xiaohe"), &Value::from("小鹤双拼")));
    assert_eq!(xiaohe["keys"].as_object().unwrap().len(), 26);
    assert_eq!(xiaohe["keys"]["v"], serde_json::json!({"initial": "zh", "finals": ["ui", "ü"]}));
    assert_eq!(xiaohe["keys"]["l"], serde_json::json!({"initial": null, "finals": ["iang", "uang"]}));
    // 每个方案都能用它的 id 打开
    let engine = engine();
    for scheme in schemes.as_array().unwrap() {
        engine.configure(&serde_json::json!({ "pinyin_scheme": scheme["id"] }).to_string()).unwrap();
        type_letters(&engine, "v");
        assert_eq!(json(&engine.view())["preedit_text"], "zh", "{}", scheme["id"]);
    }
}

#[test]
fn context_changes_the_ranking() {
    let engine = engine();
    engine.configure(r#"{"scene":"Academic"}"#).unwrap();
    engine.set_context(Some("这道微积分题需要展开成傅里叶"));
    let math = type_letters(&engine, "jishu");
    assert_eq!(top_text(&math), "级数");
    engine.reset();

    engine.configure(r#"{"scene":"CodeEditor"}"#).unwrap();
    engine.set_context(Some("我们团队正在攻关核心计算机"));
    let code = type_letters(&engine, "jishu");
    assert_eq!(top_text(&code), "技术");
    engine.reset();
    engine.set_context(None);
}

#[test]
fn user_dictionary_is_written_to_the_given_path() {
    let dir = std::env::temp_dir().join(format!("ime-ffi-test-{}", std::process::id()));
    let path = dir.join("nested").join("user_dict.json");
    let _ = std::fs::remove_dir_all(&dir);
    {
        let engine = ImeEngine::open(&lexicon_path(), Some(&path)).expect("open");
        let last = type_letters(&engine, "shiyan");
        let candidates = last["view"]["visible_candidates"].as_array().unwrap();
        assert!(candidates.len() >= 2);
        // 主动改选首选之后的第一个词，个人词库会记住
        let commit = json(&engine.select_candidate(second_word_index(&last)));
        assert_eq!(commit["action"], "commit");
    }
    // 写盘在后台线程
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !path.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(path.exists(), "user dict should be saved at {}", path.display());
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("shi"), "{saved}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 输入 `letters`，改选第 1 个候选（不是首选），返回它的文字。个人词库会记住这次改选
/// 首选之后的第一个词候选的下标（跳过表情候选：表情选中后不进个人词库）
fn second_word_index(view: &Value) -> usize {
    view["view"]["visible_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, c)| c["tag"] != "[表情]")
        .map(|(i, _)| i)
        .expect("首选之后应还有词候选")
}

fn pick_second_candidate(engine: &ImeEngine, letters: &str) -> String {
    let last = type_letters(engine, letters);
    let index = second_word_index(&last);
    let chosen = last["view"]["visible_candidates"][index]["text"].as_str().unwrap().to_string();
    let commit = json(&engine.select_candidate(index));
    assert_eq!(commit["action"], "commit");
    assert_eq!(commit["text"], chosen.as_str());
    chosen
}

fn top_for(engine: &ImeEngine, letters: &str) -> String {
    let top = top_text(&type_letters(engine, letters)).to_string();
    engine.reset();
    top
}

/// 反复调用 `reload_user_dict` 直到它报告「重新读入了」（另一个引擎的写盘在后台线程上）
fn reload_until_changed(engine: &ImeEngine) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if engine.reload_user_dict().expect("reload") {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "the other engine's write never showed up");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn engines_sharing_one_user_dictionary_do_not_erase_each_other() {
    // iOS 给每个宿主 App 各开一个键盘进程，它们共用一个词库文件，各自在内存里有一份。
    // 以前：先打开的 B 下一次上屏会用自己的旧快照把 A 学的东西盖掉
    let dir = std::env::temp_dir().join(format!("ime-ffi-shared-{}", std::process::id()));
    let path = dir.join("user_dict.json");
    let _ = std::fs::remove_dir_all(&dir);
    let lexicon = lexicon_path();

    let b = ImeEngine::open(&lexicon, Some(&path)).expect("open b");
    let a = ImeEngine::open(&lexicon, Some(&path)).expect("open a");
    let default_shiyan = top_for(&b, "shiyan");
    let default_jishu = top_for(&b, "jishu");
    assert!(!b.reload_user_dict().expect("reload"), "nothing has been written yet");

    // A 学到一个改选
    let learned_by_a = pick_second_candidate(&a, "shiyan");
    assert_ne!(learned_by_a, default_shiyan);
    assert_eq!(top_for(&a, "shiyan"), learned_by_a);

    // B 的键盘出现：重新读入，看到 A 学的；再问一次就没有变化了
    assert_eq!(top_for(&b, "shiyan"), default_shiyan);
    reload_until_changed(&b);
    assert_eq!(top_for(&b, "shiyan"), learned_by_a);
    assert!(!b.reload_user_dict().expect("reload"));

    // B 自己再学一个别的，然后关掉（销毁时等写盘完成）
    let learned_by_b = pick_second_candidate(&b, "jishu");
    assert_ne!(learned_by_b, default_jishu);
    drop(b);

    // 之后打开的引擎两样都有
    let c = ImeEngine::open(&lexicon, Some(&path)).expect("open c");
    assert_eq!(top_for(&c, "shiyan"), learned_by_a, "A's learning must survive B's write");
    assert_eq!(top_for(&c, "jishu"), learned_by_b);

    // A 一直开着：它的键盘再出现时也跟上 B
    assert_eq!(top_for(&a, "jishu"), default_jishu);
    reload_until_changed(&a);
    assert_eq!(top_for(&a, "jishu"), learned_by_b);

    // 正在输入时重新读入：候选按新词库重算。文件被写坏：报错，内存里的词库不变
    type_letters(&c, "shiyan");
    let learned_by_a_again = {
        let last = type_letters(&a, "gongshi");
        let chosen = last["view"]["visible_candidates"][1]["text"].as_str().unwrap().to_string();
        assert_eq!(json(&a.select_candidate(1))["action"], "commit");
        chosen
    };
    reload_until_changed(&c);
    assert!(c.is_composing());
    assert_eq!(json(&c.view())["visible_candidates"][0]["text"], learned_by_a.as_str());
    c.reset();
    assert_eq!(top_for(&c, "gongshi"), learned_by_a_again);

    drop(a);
    std::fs::write(&path, b"{ not json").unwrap();
    assert!(c.reload_user_dict().is_err());
    assert_eq!(top_for(&c, "shiyan"), learned_by_a);

    // 没有个人词库文件的引擎：没有可读的
    assert!(!engine().reload_user_dict().expect("reload"));
    drop(c);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_reports_a_missing_lexicon() {
    let error = ImeEngine::open(&repo_root().join("no/such/lexicon.bin"), None)
        .err()
        .expect("must fail");
    assert!(error.contains("lexicon.bin"), "{error}");
}

// ---------------------------------------------------------------------------
// C 接口
// ---------------------------------------------------------------------------

unsafe fn take(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null());
    let text = CStr::from_ptr(ptr).to_str().unwrap().to_string();
    ime_string_free(ptr);
    text
}

#[test]
fn c_abi_round_trip() {
    let lexicon = CString::new(lexicon_path().to_str().unwrap()).unwrap();
    unsafe {
        assert_eq!(ime_ffi_abi_version(), IME_FFI_ABI_VERSION);
        let mut error: *mut c_char = std::ptr::null_mut();
        let engine = ime_engine_new(lexicon.as_ptr(), std::ptr::null(), &mut error);
        assert!(!engine.is_null());
        assert!(error.is_null());

        for ch in "nihao".chars() {
            let envelope = json(&take(ime_engine_key(engine, IME_KEY_CHAR, ch as u32)));
            assert_eq!(envelope["action"], "update");
        }
        assert!(ime_engine_is_composing(engine));
        assert!(!ime_engine_is_english(engine));
        let view = json(&take(ime_engine_view(engine)));
        assert_eq!(view["visible_candidates"][0]["text"], "你好");
        let refreshed = json(&take(ime_engine_refresh_after_ai(engine)));
        assert_eq!(refreshed["visible_candidates"][0]["text"], "你好");

        let context = CString::new("你好").unwrap();
        ime_engine_set_context(engine, context.as_ptr());
        ime_engine_set_context(engine, std::ptr::null());

        let settings = CString::new(r#"{"page_size":10}"#).unwrap();
        assert_eq!(ime_engine_configure(engine, settings.as_ptr()), 0);
        let bad = CString::new("[").unwrap();
        assert_eq!(ime_engine_configure(engine, bad.as_ptr()), -1);
        assert_eq!(ime_engine_configure(engine, std::ptr::null()), -1);

        let tapped = json(&take(ime_engine_tap_syllable(engine, 1)));
        assert_eq!(tapped["view"]["active_syllable_index"], 1);
        take(ime_engine_tap_syllable(engine, 1));

        let commit = json(&take(ime_engine_select_candidate(engine, 0)));
        assert_eq!(commit["action"], "commit");
        assert_eq!(commit["text"], "你好");
        assert!(!ime_engine_is_composing(engine));
        assert_eq!(json(&take(ime_engine_commit_full_sentence(engine)))["action"], "pass");

        ime_engine_reset(engine);
        ime_engine_free(engine);
    }
}

#[test]
fn c_abi_space_after_paging_and_candidates() {
    let lexicon = CString::new(lexicon_path().to_str().unwrap()).unwrap();
    unsafe {
        let engine = ime_engine_new(lexicon.as_ptr(), std::ptr::null(), std::ptr::null_mut());
        assert!(!engine.is_null());
        // 没有输入
        let idle = json(&take(ime_engine_candidates(engine, 0, 30)));
        assert_eq!(idle, json(r#"{"total":0,"offset":0,"candidates":[]}"#));

        let mut first = Value::Null;
        for ch in "shi".chars() {
            first = json(&take(ime_engine_key(engine, IME_KEY_CHAR, ch as u32)));
        }
        let top = top_text(&first).to_string();
        let total = first["view"]["total_candidates"].as_u64().unwrap();
        assert!(total > 30);

        // 加载更多：不动引擎
        let more = json(&take(ime_engine_candidates(engine, 30, 30)));
        assert_eq!(more["total"], total);
        assert_eq!(more["offset"], 30);
        assert_eq!(more["candidates"].as_array().unwrap().len() as u64, (total - 30).min(30));
        let candidate = more["candidates"][0].as_object().unwrap();
        let mut keys: Vec<&str> = candidate.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["ai_boosted", "consumed_len", "preedit", "tag", "text"]);
        assert_eq!(json(&take(ime_engine_view(engine)))["page_index"], 0);
        assert_eq!(
            json(&take(ime_engine_candidates(engine, 0, u32::MAX)))["candidates"].as_array().unwrap().len() as u64,
            total.min(MAX_CANDIDATES_PER_CALL as u64)
        );
        assert_eq!(
            json(&take(ime_engine_candidates(engine, u32::MAX, u32::MAX)))["candidates"].as_array().unwrap().len(),
            0
        );

        // 别的宿主真的翻了页：视图换页，空格提交的仍然是全部候选里的第 0 个
        let second = json(&take(ime_engine_key(engine, IME_KEY_PAGE_DOWN, 0)));
        assert_eq!(second["view"]["page_index"], 1);
        assert_eq!(second["view"]["visible_candidates"], more["candidates"]);
        let commit = json(&take(ime_engine_key(engine, IME_KEY_SPACE, 0)));
        assert_eq!(commit["action"], "commit");
        assert_eq!(commit["text"], top.as_str());
        assert!(!ime_engine_is_composing(engine));

        assert!(ime_engine_candidates(std::ptr::null_mut(), 0, 30).is_null());
        ime_engine_free(engine);
    }
}

#[test]
fn c_abi_clear_user_dict_leaves_no_copy_behind() {
    let dir = std::env::temp_dir().join(format!("ime-ffi-c-clear-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("user_dict.json");
    {
        let engine = ImeEngine::open(&lexicon_path(), Some(&path)).expect("open");
        let default_shiyan = top_for(&engine, "shiyan");
        let learned = pick_second_candidate(&engine, "shiyan");
        pick_second_candidate(&engine, "jishu");
        // 清空时正在输入：候选按空词库重算
        type_letters(&engine, "shiyan");
        assert_eq!(engine.user_dict_count(), 2);
        engine.clear_user_dict().expect("clear");
        assert_eq!(engine.user_dict_count(), 0);
        let view = json(&engine.view());
        assert_eq!(view["visible_candidates"][0]["text"], default_shiyan.as_str());
        assert_ne!(learned, default_shiyan);
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "词库、备份、临时文件都没了");

    let lexicon = CString::new(lexicon_path().to_str().unwrap()).unwrap();
    let dict = CString::new(path.to_str().unwrap()).unwrap();
    unsafe {
        assert_eq!(ime_engine_clear_user_dict(std::ptr::null_mut()), -1);
        for dict in [std::ptr::null(), dict.as_ptr()] {
            let engine = ime_engine_new(lexicon.as_ptr(), dict, std::ptr::null_mut());
            assert_eq!(ime_engine_clear_user_dict(engine), 0);
            ime_engine_free(engine);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c_abi_reload_user_dict() {
    let dir = std::env::temp_dir().join(format!("ime-ffi-c-reload-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let lexicon = CString::new(lexicon_path().to_str().unwrap()).unwrap();
    let dict = CString::new(dir.join("user_dict.json").to_str().unwrap()).unwrap();
    unsafe {
        assert_eq!(ime_engine_reload_user_dict(std::ptr::null_mut()), -1);
        // 没有启用持久化
        let plain = ime_engine_new(lexicon.as_ptr(), std::ptr::null(), std::ptr::null_mut());
        assert_eq!(ime_engine_reload_user_dict(plain), 0);
        ime_engine_free(plain);

        let reader = ime_engine_new(lexicon.as_ptr(), dict.as_ptr(), std::ptr::null_mut());
        let writer = ime_engine_new(lexicon.as_ptr(), dict.as_ptr(), std::ptr::null_mut());
        assert!(!reader.is_null() && !writer.is_null());
        assert_eq!(ime_engine_reload_user_dict(reader), 0);

        let mut last = Value::Null;
        for ch in "shiyan".chars() {
            last = json(&take(ime_engine_key(writer, IME_KEY_CHAR, ch as u32)));
        }
        let index = second_word_index(&last);
        let learned = last["view"]["visible_candidates"][index]["text"].as_str().unwrap().to_string();
        assert_eq!(json(&take(ime_engine_select_candidate(writer, index as u32)))["action"], "commit");
        // 销毁时等写盘完成
        ime_engine_free(writer);

        assert_eq!(ime_engine_reload_user_dict(reader), 1);
        assert_eq!(ime_engine_reload_user_dict(reader), 0);
        for ch in "shiyan".chars() {
            last = json(&take(ime_engine_key(reader, IME_KEY_CHAR, ch as u32)));
        }
        assert_eq!(top_text(&last), learned);
        ime_engine_reset(reader);

        // 读不出来：-1，内存里的词库不变
        std::fs::write(dir.join("user_dict.json"), b"[").unwrap();
        assert_eq!(ime_engine_reload_user_dict(reader), -1);
        for ch in "shiyan".chars() {
            last = json(&take(ime_engine_key(reader, IME_KEY_CHAR, ch as u32)));
        }
        assert_eq!(top_text(&last), learned);
        ime_engine_free(reader);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c_abi_tolerates_null_and_bad_arguments() {
    unsafe {
        let mut error: *mut c_char = std::ptr::null_mut();
        let missing = CString::new("/no/such/lexicon.bin").unwrap();
        assert!(ime_engine_new(missing.as_ptr(), std::ptr::null(), &mut error).is_null());
        assert!(!error.is_null());
        assert!(take(error).contains("lexicon.bin"));
        assert!(ime_engine_new(std::ptr::null(), std::ptr::null(), std::ptr::null_mut()).is_null());

        // 个人词库路径给了却不是 UTF-8：报错，而不是悄悄当成「不持久化」
        let lexicon = CString::new(lexicon_path().to_str().unwrap()).unwrap();
        let not_utf8 = CString::new(vec![b'/', b't', b'm', b'p', b'/', 0xFF, 0xFE]).unwrap();
        let mut error: *mut c_char = std::ptr::null_mut();
        assert!(ime_engine_new(lexicon.as_ptr(), not_utf8.as_ptr(), &mut error).is_null());
        assert!(!error.is_null());
        assert!(take(error).contains("user_dict_path"));
        assert!(ime_engine_new(lexicon.as_ptr(), not_utf8.as_ptr(), std::ptr::null_mut()).is_null());

        let null: *mut ime_engine = std::ptr::null_mut();
        assert!(ime_engine_key(null, IME_KEY_CHAR, 'a' as u32).is_null());
        assert!(ime_engine_view(null).is_null());
        assert!(ime_engine_voice_vocabulary(null, 50).is_null());
        let sample = CString::new("你好世界").unwrap();
        assert!(ime_engine_correct_voice_text(null, sample.as_ptr()).is_null());
        assert!(!ime_engine_is_composing(null));
        assert!(!ime_engine_is_english(null));
        ime_engine_set_context(null, std::ptr::null());
        ime_engine_hold_ai(null, true);
        ime_engine_reset(null);
        ime_engine_set_ai_notify(null, None, std::ptr::null_mut());
        ime_engine_free(null);
        ime_string_free(std::ptr::null_mut());
    }
}

#[test]
fn footprint_is_reported_on_apple_platforms() {
    let bytes = ime_phys_footprint();
    if cfg!(any(target_os = "macos", target_os = "ios")) {
        assert!(bytes > 1024 * 1024, "footprint {bytes}");
    } else {
        assert_eq!(bytes, 0);
    }
}

#[test]
fn engine_is_usable_from_several_threads() {
    let engine = std::sync::Arc::new(engine());
    let mut workers = Vec::new();
    for _ in 0..4 {
        let engine = std::sync::Arc::clone(&engine);
        workers.push(std::thread::spawn(move || {
            for _ in 0..25 {
                json(&engine.key(IME_KEY_CHAR, 'n' as u32));
                json(&engine.key(IME_KEY_CHAR, 'i' as u32));
                json(&engine.view());
                engine.is_composing();
                engine.reset();
            }
        }));
    }
    for worker in workers {
        worker.join().unwrap();
    }
    assert!(!engine.is_composing());
}

// ---------------------------------------------------------------------------
// AI 后端
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
enum Seen {
    Request { id: u64, context: String, pinyin: String, candidates: Vec<String> },
    Cancel(u64),
}

fn recording_chooser() -> (Arc<dyn Fn(ChoiceEvent<'_>) + Send + Sync>, mpsc::Receiver<Seen>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let callback = Arc::new(move |event: ChoiceEvent<'_>| {
        let seen = match event {
            ChoiceEvent::Request { id, context, pinyin, candidates } => Seen::Request {
                id,
                context: context.to_string(),
                pinyin: pinyin.to_string(),
                candidates: candidates.to_vec(),
            },
            ChoiceEvent::Cancel { id } => Seen::Cancel(id),
        };
        let _ = tx.lock().unwrap().send(seen);
    });
    (callback, rx)
}

/// 等到下一个 Request 事件（中途的 Cancel 跳过）
fn next_request(rx: &mpsc::Receiver<Seen>) -> (u64, String, String, Vec<String>) {
    loop {
        match rx.recv_timeout(Duration::from_secs(5)).expect("chooser request") {
            Seen::Request { id, context, pinyin, candidates } => return (id, context, pinyin, candidates),
            Seen::Cancel(_) => continue,
        }
    }
}

#[test]
fn host_chooser_round_trip_promotes_the_delivered_candidate() {
    let engine = engine();
    let notified = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&notified);
    engine.set_notify(Some(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    })));
    let (callback, rx) = recording_chooser();
    engine.set_chooser(Some(callback));

    engine.set_context(Some("我对天发誓这是我的"));
    let before = type_letters(&engine, "shiyan");
    assert_eq!(top_text(&before), "实验");

    // 逐键输入时每个前缀都可能发请求，最后一个才是整串的
    let (id, context, pinyin, candidates) = loop {
        let request = next_request(&rx);
        if request.2 == "shiyan" {
            break request;
        }
    };
    assert_eq!(pinyin, "shiyan");
    assert_eq!(context, "我对天发誓这是我的");
    assert_eq!(candidates[0], "实验");
    assert!(candidates.iter().any(|c| c == "誓言"), "{candidates:?}");

    // 不在候选里的答案、过期的编号都不起作用
    assert_eq!(engine.deliver_choice(id + 1000, Some("誓言")), IME_CHOICE_STALE);
    assert_eq!(notified.load(Ordering::SeqCst), 0);

    assert_eq!(engine.deliver_choice(id, Some("誓言")), IME_CHOICE_ACCEPTED);
    assert_eq!(notified.load(Ordering::SeqCst), 1, "采纳后应当通知宿主刷新");
    // 同一个编号只能答复一次
    assert_eq!(engine.deliver_choice(id, Some("实验")), IME_CHOICE_STALE);

    let after = json(&engine.refresh_after_ai());
    assert_eq!(after["visible_candidates"][0]["text"], "誓言");
    assert_eq!(after["visible_candidates"][0]["ai_boosted"], true);
    assert_eq!(after["composed_full_sentence"], "誓言");
    // 被换下来的原首选还在
    assert!(after["visible_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["text"] == "实验"));

    let commit = json(&engine.key(IME_KEY_SPACE, 0));
    assert_eq!(commit["text"], "誓言");
}

#[test]
fn host_chooser_rejects_answers_outside_the_pool_and_handles_no_answer() {
    let engine = engine();
    let (callback, rx) = recording_chooser();
    engine.set_chooser(Some(callback));
    engine.set_context(Some("我对天发誓这是我的"));

    type_letters(&engine, "shiyan");
    let (id, ..) = loop {
        let request = next_request(&rx);
        if request.2 == "shiyan" {
            break request;
        }
    };
    assert_eq!(engine.deliver_choice(id, Some("石燕子")), IME_CHOICE_IMPLAUSIBLE);
    assert_eq!(top_text(&json(&format!(r#"{{"view":{}}}"#, engine.refresh_after_ai()))), "实验");
    engine.reset();

    // 换一段上文再来一次（上面那次刷新会为同一输入重新发请求，用上文把两轮的请求区分开）
    engine.set_context(Some("他对天发誓这是他的"));
    type_letters(&engine, "shiyan");
    let (id, ..) = loop {
        let request = next_request(&rx);
        if request.1 == "他对天发誓这是他的" && request.2 == "shiyan" {
            break request;
        }
    };
    assert_eq!(engine.deliver_choice(id, None), IME_CHOICE_NO_ANSWER);
    assert_eq!(json(&engine.refresh_after_ai())["visible_candidates"][0]["text"], "实验");
}

#[test]
fn finishing_the_composition_cancels_the_pending_request() {
    let engine = engine();
    let (callback, rx) = recording_chooser();
    engine.set_chooser(Some(callback));
    engine.set_context(Some("我对天发誓这是我的"));
    type_letters(&engine, "shiyan");
    let (id, ..) = loop {
        let request = next_request(&rx);
        if request.2 == "shiyan" {
            break request;
        }
    };
    // 用户不等结果直接上屏：请求作废，宿主收到取消
    let commit = json(&engine.key(IME_KEY_SPACE, 0));
    assert_eq!(commit["text"], "实验");
    let cancelled = loop {
        match rx.recv_timeout(Duration::from_secs(5)).expect("cancel event") {
            Seen::Cancel(cancelled) if cancelled == id => break cancelled,
            _ => continue,
        }
    };
    assert_eq!(cancelled, id);
    assert_eq!(engine.deliver_choice(id, Some("誓言")), IME_CHOICE_STALE);
}

#[test]
fn ai_result_is_applied_after_the_host_paged() {
    // 以前：引擎停在后面的页上时结果到达，刷新不重排、翻回第 0 页也不重排，也不会再有第二次通知，
    // 用户看到并提交的是 AI 之前的顺序
    let engine = engine();
    let notified = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&notified);
    engine.set_notify(Some(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    })));
    let (callback, rx) = recording_chooser();
    engine.set_chooser(Some(callback));
    engine.set_context(Some("我对天发誓这是我的"));
    let before = type_letters(&engine, "shiyan");
    assert_eq!(top_text(&before), "实验");
    let (id, ..) = loop {
        let request = next_request(&rx);
        if request.2 == "shiyan" {
            break request;
        }
    };

    // 宿主翻到后面的页
    let paged = json(&engine.key(IME_KEY_PAGE_DOWN, 0));
    assert_eq!(paged["view"]["page_index"], 1);

    assert_eq!(engine.deliver_choice(id, Some("誓言")), IME_CHOICE_ACCEPTED);
    assert_eq!(notified.load(Ordering::SeqCst), 1);
    let after = json(&engine.refresh_after_ai());
    assert_eq!(after["page_index"], 0);
    assert_eq!(after["visible_candidates"][0]["text"], "誓言");
    assert_eq!(after["visible_candidates"][0]["ai_boosted"], true);
    assert_eq!(json(&engine.candidates(0, 1))["candidates"][0]["text"], "誓言");
    assert_eq!(json(&engine.key(IME_KEY_SPACE, 0))["text"], "誓言");
}

#[test]
fn a_failed_model_load_does_not_disturb_the_pending_chooser_request() {
    // load_llm 先卸载已有模型；没装模型时它不应去动调度器，
    // 否则当前输入正在等的宿主选词结果到达时就不再触发刷新回调
    let engine = engine();
    let notified = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&notified);
    engine.set_notify(Some(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    })));
    let (callback, rx) = recording_chooser();
    engine.set_chooser(Some(callback));
    engine.set_context(Some("我对天发誓这是我的"));
    type_letters(&engine, "shiyan");
    let (id, ..) = loop {
        let request = next_request(&rx);
        if request.2 == "shiyan" {
            break request;
        }
    };

    assert!(engine.load_llm(&repo_root().join("no/such/model.gguf"), 0).is_err());
    assert!(!engine.is_llm_loaded());

    assert_eq!(engine.deliver_choice(id, Some("誓言")), IME_CHOICE_ACCEPTED);
    assert_eq!(notified.load(Ordering::SeqCst), 1);
    assert_eq!(json(&engine.refresh_after_ai())["visible_candidates"][0]["text"], "誓言");
    engine.reset();
    engine.set_chooser(None);
}

#[test]
fn replacing_the_chooser_cancels_through_the_old_callback() {
    let engine = engine();
    let (old_callback, old_rx) = recording_chooser();
    engine.set_chooser(Some(old_callback));
    engine.set_context(Some("我对天发誓这是我的"));
    type_letters(&engine, "shiyan");
    let (id, ..) = loop {
        let request = next_request(&old_rx);
        if request.2 == "shiyan" {
            break request;
        }
    };
    while old_rx.try_recv().is_ok() {}

    // 换成新的选词器：等待中的请求作废。以前这个 Cancel 发给了新回调（它从没见过这个编号），旧回调什么也收不到
    let (new_callback, new_rx) = recording_chooser();
    engine.set_chooser(Some(new_callback));
    assert_eq!(old_rx.try_recv(), Ok(Seen::Cancel(id)), "the old callback is told before set_chooser returns");
    assert!(new_rx.try_recv().is_err(), "the new callback never saw request {id}");
    assert_eq!(engine.deliver_choice(id, Some("誓言")), IME_CHOICE_STALE);

    // 新选词器照常工作；旧回调不再被调用
    engine.reset();
    engine.set_context(Some("他对天发誓这是他的"));
    type_letters(&engine, "shiyan");
    let (new_id, ..) = loop {
        let request = next_request(&new_rx);
        if request.1 == "他对天发誓这是他的" && request.2 == "shiyan" {
            break request;
        }
    };
    assert_eq!(engine.deliver_choice(new_id, Some("誓言")), IME_CHOICE_ACCEPTED);
    assert_eq!(json(&engine.refresh_after_ai())["visible_candidates"][0]["text"], "誓言");
    engine.reset();
    engine.set_chooser(None);
    assert!(old_rx.try_recv().is_err(), "nothing reaches a replaced callback");
}

#[test]
fn removing_the_chooser_stops_requests() {
    let engine = engine();
    let (callback, rx) = recording_chooser();
    engine.set_chooser(Some(callback));
    engine.set_context(Some("我对天发誓这是我的"));
    type_letters(&engine, "shiyan");
    next_request(&rx);
    engine.reset();
    engine.set_chooser(None);
    while rx.try_recv().is_ok() {}

    type_letters(&engine, "shiyan");
    std::thread::sleep(Duration::from_millis(150));
    assert!(rx.try_recv().is_err(), "卸载之后不应再收到请求");
    engine.reset();
}

#[test]
fn no_requests_without_context_for_short_inputs_or_single_characters() {
    let engine = engine();
    let (callback, rx) = recording_chooser();
    engine.set_chooser(Some(callback));
    // 没有上文的短输入、单字查询：规则重排足够，不去打扰模型
    engine.set_context(Some(""));
    type_letters(&engine, "shiyan");
    engine.reset();
    engine.set_context(Some("我对天发誓这是我的"));
    type_letters(&engine, "shi");
    engine.reset();
    std::thread::sleep(Duration::from_millis(150));
    let asked: Vec<(String, String)> = rx
        .try_iter()
        .filter_map(|event| match event {
            Seen::Request { context, pinyin, .. } => Some((context, pinyin)),
            Seen::Cancel(_) => None,
        })
        .collect();
    assert!(
        !asked.iter().any(|(context, pinyin)| context.is_empty() || pinyin == "shi"),
        "{asked:?}"
    );
}

#[test]
fn explicit_override_is_remembered_for_the_same_context() {
    let engine = engine();
    let select = |context: &str, want: &str| {
        engine.set_context(Some(context));
        let last = type_letters(&engine, "shiyan");
        let index = last["view"]["visible_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .position(|c| c["text"] == want)
            .unwrap_or_else(|| panic!("候选里应有 {want}"));
        assert!(index > 0);
        assert_eq!(json(&engine.select_candidate(index))["text"], want);
    };
    let top = |context: &str| -> (String, String) {
        engine.set_context(Some(context));
        let last = type_letters(&engine, "shiyan");
        engine.reset();
        let first = &last["view"]["visible_candidates"][0];
        (first["text"].as_str().unwrap().to_string(), first["tag"].as_str().unwrap().to_string())
    };

    select("我对天发誓这是我的", "誓言");
    assert_eq!(top("我对天发誓这是我的"), ("誓言".to_string(), "[记忆·上文]".to_string()));
    // 关掉之后不再按上文记忆排首位（记录还在，重新打开就恢复）
    engine.configure(r#"{"context_memory":false}"#).unwrap();
    assert_ne!(top("我对天发誓这是我的").1, "[记忆·上文]");
    engine.configure(r#"{"context_memory":true,"memory_blocks_model":false}"#).unwrap();
    assert_eq!(top("我对天发誓这是我的").1, "[记忆·上文]");
}

/// 空输入框里改过的长句：键盘重新打开（换一个引擎）再打，它排在首位；全键盘和九宫格各记各的
#[test]
fn a_corrected_sentence_is_remembered_after_the_keyboard_reopens() {
    let dir = std::env::temp_dir().join(format!("ime-ffi-sentence-{}", std::process::id()));
    let path = dir.join("user_dict.json");
    let _ = std::fs::remove_dir_all(&dir);
    for (t9, keys) in [(false, "womenxiacizaitaolunshiyan"), (true, "9663694224924826586744926")] {
        let open = || {
            let engine = ImeEngine::open(&lexicon_path(), Some(&path)).expect("open");
            engine.configure(&format!(r#"{{"t9_mode":{t9}}}"#)).unwrap();
            engine
        };
        let first = |engine: &ImeEngine| -> (String, String) {
            let view = type_letters(engine, keys)["view"].clone();
            engine.reset();
            let first = &view["visible_candidates"][0];
            (first["text"].as_str().unwrap().to_string(), first["tag"].as_str().unwrap().to_string())
        };
        let engine = open();
        let shown = first(&engine).0;
        let length = shown.chars().count();
        // 点选候选里另一个一样长的整句
        let candidates = type_letters(&engine, keys)["view"]["visible_candidates"].as_array().unwrap().clone();
        let index = candidates
            .iter()
            .position(|c| c["text"] != shown.as_str() && c["text"].as_str().unwrap().chars().count() == length)
            .expect("候选里应有另一个整句");
        let chosen = candidates[index]["text"].as_str().unwrap().to_string();
        assert_eq!(json(&engine.select_candidate(index))["text"], chosen.as_str());
        drop(engine);

        let engine = open();
        assert_eq!(first(&engine), (chosen, "[记忆·整句]".to_string()));
        engine.configure(r#"{"context_memory":false}"#).unwrap();
        assert_ne!(first(&engine).1, "[记忆·整句]");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 真模型的测试一个一个跑：各自都要加载一份模型，同时跑的话 phys_footprint 的读数互相干扰
static REAL_MODEL_TESTS: Mutex<()> = Mutex::new(());

fn real_model_test_turn() -> std::sync::MutexGuard<'static, ()> {
    REAL_MODEL_TESTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 真模型：敲 `letters`，等模型的结果，返回首选
fn top_after_model(engine: &ImeEngine, context: &str, letters: &str) -> String {
    engine.reset();
    engine.set_context(Some(context));
    type_letters(engine, letters);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while engine.ai_result_pending() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    json(&engine.refresh_after_ai())["visible_candidates"][0]["text"].as_str().unwrap().to_string()
}

/// 真模型：敲全的英文不会输给碰巧同音的中文，上文明确要中文时才出中文
#[test]
fn local_model_prefers_typed_english_unless_the_context_is_clear() {
    let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") else {
        eprintln!("跳过：没有设置 IME_LLM_TEST_MODEL");
        return;
    };
    if !ImeEngine::llm_supported() {
        eprintln!("跳过：这个构建没有启用 llama 特性");
        return;
    }
    let _turn = real_model_test_turn();
    let engine = engine();
    engine.load_llm(std::path::Path::new(&model), 0).expect("load model");
    for (context, letters, expected) in [
        // 原来分别是：速热、喝热、拉特、八色、萨拉的、cache 的、这个 cache 都有问题
        ("你", "sure", "sure"),
        ("会议上提到的", "here", "here"),
        ("不好意思我要", "late", "late"),
        ("这个岗位", "base", "base"),
        ("晚饭去吃", "salad", "salad"),
        ("页面显示", "cached", "cached"),
        ("", "zhegecachedyouwenti", "这个 cached 有问题"),
        // 规则先出中文的，原来分别是：图呢、吐纳、撒了、miles（猜的长词）
        ("模型训练完要再", "tune", "tune"),
        ("我要一个", "tuna", "tuna"),
        ("这双鞋正好在", "sale", "sale"),
        ("我今天跑了一个", "mile", "mile"),
        // 上文明确的，照样是中文
        ("他在洗车店给人", "cache", "擦车"),
        ("他的手指很", "cuda", "粗大"),
        ("感冒了要多", "here", "喝热"),
        ("这么多年他们依然相", "ai", "爱"),
        ("他的耳机只有", "dance", "单侧"),
        ("他又拿到了最佳导演", "timing", "提名"),
        ("这套教材一共有六个", "fence", "分册"),
    ] {
        assert_eq!(top_after_model(&engine, context, letters), expected, "{context}｜{letters}");
    }
}

/// 真模型：个人记忆形成之后，换了上文模型照样能把词换过来
#[test]
fn local_model_still_decides_by_context_after_memory_has_formed() {
    let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") else {
        eprintln!("跳过：没有设置 IME_LLM_TEST_MODEL");
        return;
    };
    if !ImeEngine::llm_supported() {
        eprintln!("跳过：这个构建没有启用 llama 特性");
        return;
    }
    let _turn = real_model_test_turn();
    let engine = engine();
    engine.load_llm(std::path::Path::new(&model), 0).expect("load model");
    let top_after_model = |context: &str, letters: &str| top_after_model(&engine, context, letters);
    // 在各自的上文里把「公式」用空格上屏三次，形成个人记忆
    for _ in 0..3 {
        assert_eq!(top_after_model("这道题要用到求根", "gongshi"), "公式");
        assert_eq!(json(&engine.key(IME_KEY_SPACE, 0))["text"], "公式");
    }
    // 换一个上文：模型把「攻势」排到首位（旧做法里个人记忆会挡住模型，首选仍是「公式」）
    assert_eq!(top_after_model("对方发起了猛烈的", "gongshi"), "攻势");
    engine.reset();
    // 旧做法作对照
    engine.configure(r#"{"memory_blocks_model":true}"#).unwrap();
    assert_eq!(top_after_model("对方发起了猛烈的", "gongshi"), "公式");
    engine.reset();
    engine.configure(r#"{"memory_blocks_model":false}"#).unwrap();

    // 选过一次的英文词也一样：没有上文、上文是英文时照选过的来，中文上文明确时仍出中文
    pick(&engine, "went", "went");
    assert_eq!(top_after_model("", "went"), "went");
    assert_eq!(top_after_model("Yesterday I ", "went"), "went");
    assert_eq!(top_after_model("他遇到的", "went"), "问题");

    // 选过猜的长词：以后它排在敲全的词前面，模型也不会换回去
    assert_eq!(top_after_model("我今天跑了一个", "mile"), "mile");
    engine.reset();
    pick(&engine, "mile", "miles");
    assert_eq!(top_after_model("我今天跑了一个", "mile"), "miles");
    engine.reset();
}

#[test]
fn local_model_is_reported_as_unsupported_or_missing() {
    let engine = engine();
    assert!(!engine.is_llm_loaded());
    let error = engine
        .load_llm(&repo_root().join("no/such/model.gguf"), 0)
        .expect_err("must fail");
    assert!(!error.is_empty());
    assert!(!engine.is_llm_loaded());
    engine.unload_llm();
    if !ImeEngine::llm_supported() {
        assert!(error.contains("llama"), "{error}");
    }
}

/// 真模型：已经装着模型时再加载，先卸载旧的。加载失败之后引擎里没有模型（以前旧模型留着，
/// 新旧两份在加载期间同时驻留）
#[test]
fn loading_a_model_unloads_the_installed_one_first() {
    let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") else {
        eprintln!("跳过：没有设置 IME_LLM_TEST_MODEL");
        return;
    };
    if !ImeEngine::llm_supported() {
        eprintln!("跳过：这个构建没有启用 llama 特性");
        return;
    }
    let _turn = real_model_test_turn();
    let engine = engine();
    let model = std::path::Path::new(&model);
    engine.load_llm(model, 0).expect("load model");
    assert!(engine.is_llm_loaded());
    let one_model = ime_phys_footprint();

    // 换模型（这里用同一个文件）：加载期间的峰值不应接近两份模型
    let peak = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sampler = {
        let (peak, stop) = (Arc::clone(&peak), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                peak.fetch_max(ime_phys_footprint(), Ordering::Relaxed);
                std::thread::sleep(Duration::from_micros(200));
            }
        })
    };
    engine.load_llm(model, 0).expect("reload model");
    stop.store(true, Ordering::Relaxed);
    sampler.join().unwrap();
    assert!(engine.is_llm_loaded());
    let peak = peak.load(Ordering::Relaxed);
    eprintln!(
        "footprint: one model {:.1} MiB, peak while replacing it {:.1} MiB",
        one_model as f64 / 1048576.0,
        peak as f64 / 1048576.0
    );
    if one_model > 0 {
        // 实测（qwen2.5-0.5b / Qwen3-0.6B，Q4_K_M）：先卸载再加载时峰值不超过单份 5 MiB，
        // 两份同时驻留时多 44–69 MiB。界限取在中间
        const DOUBLE_RESIDENT_MARGIN: u64 = 24 * 1024 * 1024;
        assert!(
            peak < one_model + DOUBLE_RESIDENT_MARGIN,
            "peak {peak} vs one model {one_model}: two models were resident at once"
        );
    }

    // 加载失败：旧模型已经卸掉，不会悄悄留着
    engine
        .load_llm(&repo_root().join("no/such/model.gguf"), 0)
        .expect_err("must fail");
    assert!(!engine.is_llm_loaded());

    // 之后还能再装上并正常工作
    engine.load_llm(model, 0).expect("load again");
    assert!(engine.is_llm_loaded());
    engine.unload_llm();
    assert!(!engine.is_llm_loaded());
}

/// 真模型的端到端测试：IME_LLM_TEST_MODEL 指向 GGUF 文件、并启用 llama 特性时才运行
#[test]
fn local_model_fixes_the_homophone_by_context() {
    let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") else {
        eprintln!("跳过：没有设置 IME_LLM_TEST_MODEL");
        return;
    };
    if !ImeEngine::llm_supported() {
        eprintln!("跳过：这个构建没有启用 llama 特性");
        return;
    }
    let _turn = real_model_test_turn();
    let engine = engine();
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    engine.set_notify(Some(Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    })));
    let before_load = ime_phys_footprint();
    engine.load_llm(std::path::Path::new(&model), 0).expect("load model");
    assert!(engine.is_llm_loaded());

    engine.set_context(Some("我对天发誓这是我的"));
    let before = type_letters(&engine, "shiyan");
    assert_eq!(top_text(&before), "实验");
    rx.recv_timeout(Duration::from_secs(20)).expect("模型结果应当触发刷新回调");
    wait_for_ai(&engine, &rx);
    let after = json(&engine.refresh_after_ai());
    assert_eq!(after["visible_candidates"][0]["text"], "誓言");
    assert_eq!(after["visible_candidates"][0]["ai_boosted"], true);
    let peak = ime_phys_footprint();
    eprintln!(
        "footprint: before load {:.1} MiB, after scoring {:.1} MiB",
        before_load as f64 / 1048576.0,
        peak as f64 / 1048576.0
    );
    assert_eq!(json(&engine.key(IME_KEY_SPACE, 0))["text"], "誓言");

    engine.unload_llm();
    assert!(!engine.is_llm_loaded());
    // 卸载后回到规则重排
    engine.set_context(Some("我对天发誓这是我的"));
    type_letters(&engine, "gongyuan");
    engine.reset();
}

/// 真模型：手指按在下一个字母键上时先停下，没打出字母就接着算；每个键都这样停一下，最后的首选和不停时一样
#[test]
fn local_model_pauses_while_the_next_key_is_pressed() {
    let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") else {
        eprintln!("跳过：没有设置 IME_LLM_TEST_MODEL");
        return;
    };
    if !ImeEngine::llm_supported() {
        eprintln!("跳过：这个构建没有启用 llama 特性");
        return;
    }
    let _turn = real_model_test_turn();
    let engine = engine();
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    engine.set_notify(Some(Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    })));
    engine.load_llm(std::path::Path::new(&model), 0).expect("load model");
    let top = || json(&engine.refresh_after_ai())["visible_candidates"][0]["text"].clone();

    engine.set_context(Some("我对天发誓这是我的"));
    type_letters(&engine, "shiyan");
    engine.hold_ai(true);
    while rx.recv_timeout(Duration::from_millis(30)).is_ok() {} // 前面几个键的结果可能已经出来了，先收掉
    assert!(rx.recv_timeout(Duration::from_millis(150)).is_err(), "停着的时候不该出结果");
    assert!(engine.ai_result_pending());
    engine.hold_ai(false);
    rx.recv_timeout(Duration::from_secs(20)).expect("接着算完应当触发刷新回调");
    assert_eq!(top(), "誓言");
    engine.reset();

    engine.set_context(Some("他在婚礼上许下了"));
    for c in "shiyan".chars() {
        engine.hold_ai(true);
        std::thread::sleep(Duration::from_millis(30));
        engine.key(IME_KEY_CHAR, c as u32);
        std::thread::sleep(Duration::from_millis(30));
    }
    while engine.ai_result_pending() {
        rx.recv_timeout(Duration::from_secs(20)).expect("模型结果应当触发刷新回调");
    }
    assert_eq!(top(), "誓言");
    engine.reset();
    engine.unload_llm();
}

/// 真模型：键盘收起时只释放推理上下文（`ime_trim_local_model_context`），模型仍挂在引擎上；
/// 再次输入时上下文在后台自动重建，模型照样按上文改对同音词，内存在释放后下降
#[test]
fn trimming_the_model_context_keeps_the_model_usable() {
    let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") else {
        eprintln!("跳过：没有设置 IME_LLM_TEST_MODEL");
        return;
    };
    if !ImeEngine::llm_supported() {
        eprintln!("跳过：这个构建没有启用 llama 特性");
        return;
    }
    let _turn = real_model_test_turn();
    let engine = engine();
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    engine.set_notify(Some(Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    })));
    engine.load_llm(std::path::Path::new(&model), 0).expect("load model");

    // 先打一次分，让上下文的缓冲都分配出来
    engine.set_context(Some("我对天发誓这是我的"));
    type_letters(&engine, "shiyan");
    rx.recv_timeout(Duration::from_secs(20)).expect("模型结果应当触发刷新回调");
    wait_for_ai(&engine, &rx);
    engine.reset();
    let warm = ime_phys_footprint();

    ime_trim_local_model_context();
    let trimmed = ime_phys_footprint();
    assert!(engine.is_llm_loaded(), "只释放上下文，模型仍挂在引擎上");
    eprintln!(
        "footprint: warm {:.1} MiB, after trimming the context {:.1} MiB",
        warm as f64 / 1048576.0,
        trimmed as f64 / 1048576.0
    );
    if warm > 0 {
        assert!(trimmed < warm, "释放上下文后内存应当下降：{warm} -> {trimmed}");
    }

    // 换一组拼音（不命中结果缓存），确认上下文自动重建后模型照常工作
    engine.set_context(Some("他在婚礼上许下了"));
    type_letters(&engine, "shiyan");
    rx.recv_timeout(Duration::from_secs(20)).expect("重建上下文后模型结果应当触发刷新回调");
    wait_for_ai(&engine, &rx);
    let after = json(&engine.refresh_after_ai());
    assert_eq!(after["visible_candidates"][0]["text"], "誓言");
    assert_eq!(after["visible_candidates"][0]["ai_boosted"], true);
    engine.reset();

    // 没有加载模型时调用也安全
    engine.unload_llm();
    ime_trim_local_model_context();
}

/// 真模型：模拟 iOS 收起键盘约 1 秒后销毁 `KeyboardViewController` / `ImeEngine`：
/// - 销毁引擎不会清空进程级 `SHARED_LLM`（`ime_is_local_model_cached` 仍为 true）；
/// - 同一进程下次呼出新建引擎加载同一模型时毫秒级直接复用；
/// - 内存压力（`ime_release_memory_caches`）或显式 `unload_llm` 后立即清空缓存（`ime_is_local_model_cached` 变回 false）。
#[test]
fn dropping_the_engine_keeps_the_model_cached_until_released() {
    let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") else {
        eprintln!("跳过：没有设置 IME_LLM_TEST_MODEL");
        return;
    };
    if !ImeEngine::llm_supported() {
        eprintln!("跳过：这个构建没有启用 llama 特性");
        return;
    }
    let _turn = real_model_test_turn();
    let model_path = std::path::Path::new(&model);
    let c_model = CString::new(model_path.to_str().unwrap()).unwrap();

    // 先确保干净起点
    ime_release_memory_caches();
    unsafe {
        assert!(!ime_is_local_model_cached(std::ptr::null()));
        assert!(!ime_is_local_model_cached(c_model.as_ptr()));
    }

    {
        let first = engine();
        first.load_llm(model_path, 0).expect("initial load");
        unsafe {
            assert!(ime_is_local_model_cached(std::ptr::null()));
            assert!(ime_is_local_model_cached(c_model.as_ptr()));
        }
        ime_trim_local_model_context();
        // first 在作用域末尾被 drop（模拟控制器收起 1 秒后被系统销毁）
    }

    unsafe {
        assert!(
            ime_is_local_model_cached(c_model.as_ptr()),
            "控制器与引擎销毁后 SHARED_LLM 应保留模型本体供下次呼出复用"
        );
    }

    // 新建第二个引擎：直接命中 SHARED_LLM 毫秒级复用，且打分正常
    let second = engine();
    let reuse_start = std::time::Instant::now();
    second.load_llm(model_path, 0).expect("reuse cached model");
    let reuse_elapsed = reuse_start.elapsed();
    assert!(
        reuse_elapsed < Duration::from_millis(50),
        "复用 SHARED_LLM 不应重新解析 GGUF，实际耗时 {reuse_elapsed:?}"
    );
    drop(second);

    // 无活跃引擎时收到内存压力（ime_release_memory_caches）：彻底释放 SHARED_LLM
    ime_release_memory_caches();
    unsafe {
        assert!(!ime_is_local_model_cached(std::ptr::null()));
        assert!(!ime_is_local_model_cached(c_model.as_ptr()));
    }
}

unsafe extern "C" fn c_chooser(user: *mut std::ffi::c_void, id: u64, request_json: *const c_char) {
    let sink = &*(user as *const Mutex<Vec<(u64, Option<String>)>>);
    let json = (!request_json.is_null()).then(|| CStr::from_ptr(request_json).to_str().unwrap().to_string());
    sink.lock().unwrap().push((id, json));
}

unsafe extern "C" fn c_notify(user: *mut std::ffi::c_void) {
    (*(user as *const AtomicUsize)).fetch_add(1, Ordering::SeqCst);
}

/// 等 `sink` 里出现拼音为 `pinyin` 的请求，返回它的编号和内容
fn wait_for_c_request(sink: &Mutex<Vec<(u64, Option<String>)>>, pinyin: &str) -> (u64, Value) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let found = sink.lock().unwrap().iter().rev().find_map(|(id, json)| {
            let value: Value = serde_json::from_str(json.as_deref()?).ok()?;
            (value["pinyin"] == pinyin).then_some((*id, value))
        });
        if let Some(found) = found {
            return found;
        }
        assert!(std::time::Instant::now() < deadline, "没有收到选词请求");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn c_abi_ai_result_is_applied_after_paging() {
    // 与 ai_result_is_applied_after_the_host_paged 相同的场景，走 C 接口
    let lexicon = CString::new(lexicon_path().to_str().unwrap()).unwrap();
    let sink: Mutex<Vec<(u64, Option<String>)>> = Mutex::new(Vec::new());
    let notified = AtomicUsize::new(0);
    unsafe {
        let engine = ime_engine_new(lexicon.as_ptr(), std::ptr::null(), std::ptr::null_mut());
        assert!(!engine.is_null());
        ime_engine_set_ai_notify(engine, Some(c_notify), &notified as *const _ as *mut _);
        ime_engine_set_chooser(engine, Some(c_chooser), &sink as *const _ as *mut _);
        let context = CString::new("我对天发誓这是我的").unwrap();
        ime_engine_set_context(engine, context.as_ptr());
        let mut before = Value::Null;
        for ch in "shiyan".chars() {
            before = json(&take(ime_engine_key(engine, IME_KEY_CHAR, ch as u32)));
        }
        assert_eq!(top_text(&before), "实验");
        let (id, _) = wait_for_c_request(&sink, "shiyan");

        // 宿主翻到后面的页，结果这时才到
        let paged = json(&take(ime_engine_key(engine, IME_KEY_PAGE_DOWN, 0)));
        assert_eq!(paged["view"]["page_index"], 1);
        let choice = CString::new("誓言").unwrap();
        assert_eq!(ime_engine_deliver_choice(engine, id, choice.as_ptr()), IME_CHOICE_ACCEPTED);
        assert_eq!(notified.load(Ordering::SeqCst), 1);

        let after = json(&take(ime_engine_refresh_after_ai(engine)));
        assert_eq!(after["page_index"], 0);
        assert_eq!(after["visible_candidates"][0]["text"], "誓言");
        assert_eq!(after["visible_candidates"][0]["ai_boosted"], true);
        let head = json(&take(ime_engine_candidates(engine, 0, 2)));
        assert_eq!(head["candidates"][0]["text"], "誓言");
        let commit = json(&take(ime_engine_key(engine, IME_KEY_SPACE, 0)));
        assert_eq!(commit["action"], "commit");
        assert_eq!(commit["text"], "誓言");

        ime_engine_set_chooser(engine, None, std::ptr::null_mut());
        ime_engine_set_ai_notify(engine, None, std::ptr::null_mut());
        ime_engine_free(engine);
    }
}

#[test]
fn c_abi_chooser_and_local_model() {
    let lexicon = CString::new(lexicon_path().to_str().unwrap()).unwrap();
    let sink: Mutex<Vec<(u64, Option<String>)>> = Mutex::new(Vec::new());
    let notified = AtomicUsize::new(0);
    unsafe {
        let engine = ime_engine_new(lexicon.as_ptr(), std::ptr::null(), std::ptr::null_mut());
        assert!(!engine.is_null());
        ime_engine_set_ai_notify(engine, Some(c_notify), &notified as *const _ as *mut _);
        ime_engine_set_chooser(engine, Some(c_chooser), &sink as *const _ as *mut _);

        let context = CString::new("我对天发誓这是我的").unwrap();
        ime_engine_set_context(engine, context.as_ptr());
        for ch in "shiyan".chars() {
            take(ime_engine_key(engine, IME_KEY_CHAR, ch as u32));
        }
        // 请求在引擎的后台线程上发出
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let (id, request) = loop {
            let found = sink.lock().unwrap().iter().rev().find_map(|(id, json)| {
                let value: Value = serde_json::from_str(json.as_deref()?).ok()?;
                (value["pinyin"] == "shiyan").then_some((*id, value))
            });
            if let Some(found) = found {
                break found;
            }
            assert!(std::time::Instant::now() < deadline, "没有收到选词请求");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(request["id"], id);
        assert_eq!(request["context"], "我对天发誓这是我的");
        assert_eq!(request["candidates"][0], "实验");

        let bad = CString::new("不存在").unwrap();
        assert_eq!(ime_engine_deliver_choice(engine, id, bad.as_ptr()), IME_CHOICE_IMPLAUSIBLE);
        assert_eq!(ime_engine_deliver_choice(engine, id, std::ptr::null()), IME_CHOICE_STALE);
        assert_eq!(ime_engine_deliver_choice(std::ptr::null_mut(), id, std::ptr::null()), IME_CHOICE_STALE);
        assert_eq!(notified.load(Ordering::SeqCst), 0);

        // 卸载：之后不再有回调
        ime_engine_reset(engine);
        ime_engine_set_chooser(engine, None, std::ptr::null_mut());
        let seen = sink.lock().unwrap().len();
        for ch in "shiyan".chars() {
            take(ime_engine_key(engine, IME_KEY_CHAR, ch as u32));
        }
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(sink.lock().unwrap().len(), seen);

        // 本地模型：不存在的文件
        assert!(!ime_engine_llm_loaded(engine));
        let missing = CString::new("/no/such/model.gguf").unwrap();
        let mut error: *mut c_char = std::ptr::null_mut();
        assert_eq!(ime_engine_load_llm(engine, missing.as_ptr(), 0, &mut error), -1);
        assert!(!take(error).is_empty());
        assert_eq!(ime_engine_load_llm(engine, std::ptr::null(), 0, std::ptr::null_mut()), -1);
        ime_engine_unload_llm(engine);
        assert!(!ime_engine_llm_loaded(engine));
        let _ = ime_llm_supported();

        ime_engine_free(engine);
    }
}

/// iOS 默认在常用词后面跟上表情；`{"emoji":false}` 关掉。选中表情只上屏表情
#[test]
fn emoji_candidates_are_on_by_default_and_can_be_turned_off() {
    let engine = engine();
    let view = type_letters(&engine, "mao");
    let candidates = view["view"]["visible_candidates"].as_array().unwrap().clone();
    let cat = candidates.iter().position(|c| c["text"] == "猫").expect("候选里应有「猫」");
    assert_eq!(candidates[cat + 1]["text"], "🐈", "{candidates:?}");
    assert_eq!(candidates[cat + 1]["tag"], "[表情]");
    assert_ne!(candidates[0]["tag"], "[表情]");
    let envelope = json(&engine.select_candidate(cat + 1));
    assert_eq!(envelope["text"], "🐈");

    engine.reset();

    // 英文词后面也跟（按小写查）：ok 后面是 👌 🆗
    let view = type_letters(&engine, "ok");
    let candidates = view["view"]["visible_candidates"].as_array().unwrap().clone();
    let ok = candidates.iter().position(|c| c["text"] == "ok").expect("候选里应有英文「ok」");
    assert_eq!(candidates[ok]["tag"], "[英文]");
    assert_eq!(candidates[ok + 1]["text"], "👌", "{candidates:?}");
    assert_eq!(candidates[ok + 2]["text"], "🆗", "{candidates:?}");
    engine.reset();

    assert!(engine.configure(r#"{"emoji":false}"#).is_ok());
    let view = type_letters(&engine, "mao");
    assert!(view["view"]["visible_candidates"].as_array().unwrap().iter().all(|c| c["tag"] != "[表情]"));
    engine.reset();
}

#[test]
fn chooser_memory_setting_accepts_the_four_policies_and_rejects_others() {
    let engine = engine();
    for policy in ["blocked", "contested", "always", "taught"] {
        assert!(engine.configure(&format!(r#"{{"chooser_memory":"{policy}"}}"#)).is_ok(), "{policy}");
    }
    assert!(engine.configure(r#"{"chooser_memory":"sometimes"}"#).is_err());
    assert!(engine.configure(r#"{"chooser_memory":true}"#).is_err());
}

/// iOS 默认 taught：首选只是用户接受首选养成的记忆时照样问选词器；首选是用户主动改选过的词、
/// 而且这串拼音只有它一个词有记忆时不问；用户在这串拼音上用过两个词之后又会问
#[test]
fn memory_top_asks_the_chooser_unless_the_user_taught_it() {
    let context = "我对天发誓这是我的";
    // 只认这次探测发出的请求（上文也要对上）：上屏阶段也打 shiyan，它的请求可能在清空之后才到
    let requested_for_full_input = |rx: &mpsc::Receiver<Seen>| -> bool {
        std::thread::sleep(Duration::from_millis(150));
        rx.try_iter().any(|event| {
            matches!(event, Seen::Request { pinyin, context: asked_context, .. } if pinyin == "shiyan" && asked_context == context)
        })
    };
    // 在和下文无关的上文里打 shiyan，选中 want；返回它在候选里的位置（0 是接受首选，大于 0 是主动改选）
    let commit = |engine: &ImeEngine, want: &str| -> usize {
        engine.set_context(Some("这一句和上面无关"));
        let last = type_letters(engine, "shiyan");
        let index = last["view"]["visible_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .position(|c| c["text"] == want)
            .unwrap_or_else(|| panic!("候选里应有 {want}"));
        let envelope = json(&engine.select_candidate(index));
        assert_eq!(envelope["text"], want);
        index
    };
    let memory_top = |engine: &ImeEngine, rx: &mpsc::Receiver<Seen>, want: &str| -> bool {
        while rx.try_recv().is_ok() {}
        engine.set_context(Some(context));
        let view = type_letters(engine, "shiyan");
        assert_eq!(top_text(&view), want);
        assert!(view["view"]["visible_candidates"][0]["tag"].as_str().unwrap().starts_with("[记忆"));
        let asked = requested_for_full_input(rx);
        engine.reset();
        asked
    };

    // 用户反复接受首选「实验」：首选带个人记忆标签，但只是习惯，上文明确时仍交给选词器
    let habit = engine();
    let (callback, rx) = recording_chooser();
    habit.set_chooser(Some(callback));
    for _ in 0..3 {
        assert_eq!(commit(&habit, "实验"), 0, "「实验」应是没有上文时的首选");
    }
    assert!(memory_top(&habit, &rx, "实验"), "只靠接受首选养成的记忆不该挡住选词器");
    // contested（原先的默认）：只有一个词有记忆，不问
    habit.configure(r#"{"chooser_memory":"contested"}"#).unwrap();
    assert!(!memory_top(&habit, &rx, "实验"));

    // 另一个用户把「誓言」主动改选出来（首选不是它）：教过的词，这串拼音只有它有记忆，不问
    let taught = engine();
    let (callback, rx) = recording_chooser();
    taught.set_chooser(Some(callback));
    assert!(commit(&taught, "誓言") > 0, "「誓言」应是主动改选");
    assert!(!memory_top(&taught, &rx, "誓言"), "用户教过的词不该再让选词器换掉");
    // 用户也用过「实验」：两个词都有记忆，有争议，又交给选词器
    commit(&taught, "实验");
    while rx.try_recv().is_ok() {}
    taught.set_context(Some(context));
    type_letters(&taught, "shiyan");
    assert!(requested_for_full_input(&rx), "两个词都有记忆时应请求选词器");
    taught.reset();
    // 换成 blocked：不问
    taught.configure(r#"{"chooser_memory":"blocked"}"#).unwrap();
    while rx.try_recv().is_ok() {}
    taught.set_context(Some(context));
    type_letters(&taught, "shiyan");
    assert!(!requested_for_full_input(&rx));
    taught.reset();
}

#[test]
fn ai_pending_follows_the_chooser_request() {
    let engine = engine();
    assert!(!engine.ai_result_pending());
    let (callback, rx) = recording_chooser();
    engine.set_chooser(Some(callback));
    engine.set_context(Some("我对天发誓这是我的"));
    type_letters(&engine, "shiyan");
    let (id, ..) = loop {
        let request = next_request(&rx);
        if request.2 == "shiyan" {
            break request;
        }
    };
    assert!(engine.ai_result_pending());
    unsafe {
        let raw = &engine as *const ImeEngine;
        assert!(ime_engine_ai_pending(raw));
    }
    assert_eq!(engine.deliver_choice(id, Some("誓言")), IME_CHOICE_ACCEPTED);
    assert!(!engine.ai_result_pending());
    unsafe {
        assert!(!ime_engine_ai_pending(&engine as *const ImeEngine));
        assert!(!ime_engine_ai_pending(std::ptr::null()));
    }
}

#[test]
fn c_abi_touch_backspace_on_tapped_syllable_and_snapshot_roundtrip() {
    let lexicon = CString::new(lexicon_path().to_str().unwrap()).unwrap();
    unsafe {
        assert!(ime_engine_snapshot(std::ptr::null()).is_null());
        assert!(ime_engine_restore_snapshot(std::ptr::null_mut(), std::ptr::null()).is_null());

        let engine = ime_engine_new(lexicon.as_ptr(), std::ptr::null(), std::ptr::null_mut());
        assert!(!engine.is_null());
        // 空闲时没有快照
        assert!(ime_engine_snapshot(engine).is_null());
        let bad = CString::new("{bad json").unwrap();
        assert_eq!(
            json(&take(ime_engine_restore_snapshot(engine, bad.as_ptr())))["action"],
            "pass"
        );
        assert_eq!(
            json(&take(ime_engine_restore_snapshot(engine, std::ptr::null())))["action"],
            "pass"
        );

        // 输入 nihaotamenzaizheli，先点选 hao（下标 1）锁定一个字，再点选 men（下标 3）按退格
        for ch in "nihaotamenzaizheli".chars() {
            take(ime_engine_key(engine, IME_KEY_CHAR, ch as u32));
        }
        let hao = json(&take(ime_engine_tap_syllable(engine, 1)));
        let hao_idx = hao["view"]["visible_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .position(|c| c["text"] == "好")
            .expect("hao 候选里应有「好」");
        take(ime_engine_select_candidate(engine, hao_idx as u32));

        let tapped_men = json(&take(ime_engine_tap_syllable(engine, 3)));
        assert_eq!(tapped_men["view"]["syllable_spans"][3]["code_key"], "men");

        // 按退格：删的是 men 末尾的 n（剩余字母变成 nihaotamezaizheli，前面的「他」没动过，ta 不和 me 并成英文词 tame），
        // 而不是删掉 ta 的 a（nihaotmenzaizheli），且改写区间 [7, 9) 保持蓝色高亮
        let after_bs = json(&take(ime_engine_key(engine, IME_KEY_BACKSPACE, 0)));
        assert_eq!(after_bs["view"]["preedit_text"], "ni'hao'ta'me'zai'zhe'li");
        assert_eq!(after_bs["view"]["edited_byte_range"], serde_json::json!([7, 9]));
        let before_snapshot_sentence = after_bs["view"]["composed_full_sentence"].clone();
        let before_snapshot_parts = after_bs["view"]["full_sentence_parts"].clone();

        // 导出快照，销毁旧引擎，模拟切换应用 / 截图后在全新引擎实例里恢复
        let raw_snap = ime_engine_snapshot(engine);
        assert!(!raw_snap.is_null());
        let snap_str = take(raw_snap);
        ime_engine_free(engine);

        let restored_engine = ime_engine_new(lexicon.as_ptr(), std::ptr::null(), std::ptr::null_mut());
        assert!(!restored_engine.is_null());
        let snap_c = CString::new(snap_str).unwrap();
        let restored = json(&take(ime_engine_restore_snapshot(restored_engine, snap_c.as_ptr())));
        assert_eq!(restored["action"], "update");
        assert!(ime_engine_is_composing(restored_engine));
        assert_eq!(restored["view"]["preedit_text"], "ni'hao'ta'me'zai'zhe'li");
        assert_eq!(restored["view"]["edited_byte_range"], serde_json::json!([7, 9]));
        assert_eq!(restored["view"]["composed_full_sentence"], before_snapshot_sentence);
        assert_eq!(restored["view"]["full_sentence_parts"], before_snapshot_parts);

        // 恢复后继续按退格可依次删掉 e、m 回到 ni'hao'ta'zai'zhe'li，再输入 mei 得到 ni'hao'ta'mei'zai'zhe'li
        let after_bs2 = json(&take(ime_engine_key(restored_engine, IME_KEY_BACKSPACE, 0)));
        assert_eq!(after_bs2["view"]["preedit_text"], "ni'hao'ta'm'zai'zhe'li");
        assert_eq!(after_bs2["view"]["edited_byte_range"], serde_json::json!([7, 8]));
        let after_bs3 = json(&take(ime_engine_key(restored_engine, IME_KEY_BACKSPACE, 0)));
        assert_eq!(after_bs3["view"]["preedit_text"], "ni'hao'ta'zai'zhe'li");
        assert!(after_bs3["view"]["edited_byte_range"].is_null());
        for ch in "mei".chars() {
            take(ime_engine_key(restored_engine, IME_KEY_CHAR, ch as u32));
        }
        let after_mei = json(&take(ime_engine_view(restored_engine)));
        assert_eq!(after_mei["preedit_text"], "ni'hao'ta'mei'zai'zhe'li");
        assert_eq!(after_mei["edited_byte_range"], serde_json::json!([7, 10]));

        ime_engine_free(restored_engine);
    }
}

#[test]
fn misread_pronunciation_hint_serializes_and_commits_clean_text() {
    let engine = engine();

    // 1) 高频现代词组验证
    for (py, want) in [
        ("shouzhongrenqun", "受众人群"),
        ("renshe", "人设"),
        ("nvpinduanju", "女频短剧"),
        ("fuhenvpinduanju", "符合女频短剧"),
    ] {
        let out = type_letters(&engine, py);
        assert_eq!(top_text(&out), want, "{py}");
        engine.reset();
    }

    // 2) hundun：#0 混沌（不含 pronunciation_hint 字段），#1 馄饨（含 pronunciation_hint）
    let hundun = type_letters(&engine, "hundun");
    let visible = hundun["view"]["visible_candidates"].as_array().unwrap();
    assert_eq!(visible[0]["text"], "混沌");
    assert!(visible[0].get("pronunciation_hint").is_none());
    assert_eq!(visible[1]["text"], "馄饨");
    assert_eq!(visible[1]["pronunciation_hint"], "馄 (hun) 饨 (tun)");

    let paged = json(&engine.candidates(0, 5));
    assert_eq!(paged["candidates"][1]["text"], "馄饨");
    assert_eq!(paged["candidates"][1]["pronunciation_hint"], "馄 (hun) 饨 (tun)");

    // 3) 点选「馄饨」时只上屏纯词文本，绝不把拼音提示带进输入框
    let commit = json(&engine.select_candidate(1));
    assert_eq!(commit["action"], "commit");
    assert_eq!(commit["text"], "馄饨");

    // 4) 个人记忆置顶后再次输入 hundun，依然保留正音提示
    let hundun_learned = type_letters(&engine, "hundun");
    let learned_top = &hundun_learned["view"]["visible_candidates"][0];
    assert_eq!(learned_top["text"], "馄饨");
    assert_eq!(learned_top["pronunciation_hint"], "馄 (hun) 饨 (tun)");
    engine.reset();

    // 5) 正确读音 huntun 不应出现 pronunciation_hint
    let huntun = type_letters(&engine, "huntun");
    let huntun_top = &huntun["view"]["visible_candidates"][0];
    assert_eq!(huntun_top["text"], "馄饨");
    assert!(huntun_top.get("pronunciation_hint").is_none());
    engine.reset();
}

#[test]
fn personal_prefix_recall_and_colloquial_compounds_rank_first() {
    let engine = engine();

    // 先正常输入一次 xionghan -> 凶悍（空格确认首选），随后敲 xiongh 首选立即联想「凶悍」
    let xh_full = type_letters(&engine, "xionghan");
    assert_eq!(top_text(&xh_full), "凶悍");
    assert_eq!(json(&engine.key(IME_KEY_SPACE, 0))["text"], "凶悍");

    let xh_prefix = type_letters(&engine, "xiongh");
    assert_eq!(top_text(&xh_prefix), "凶悍");
    engine.reset();

    for (py, want) in [
        ("furenqu", "富人区"),
        ("zaya", "咋呀"),
        ("chigongjiafande", "吃公家饭的"),
        ("chenxianzaiai", "趁现在 AI"),
        ("chuntangping", "纯躺平"),
        ("gonghu", "公户"),
        ("sihangkehu", "私行客户"),
        ("jiewa", "接娃"),
        ("baixindeqian", "百姓的钱"),
        ("baixindeqiansanqifenzhang", "百姓的钱三七分账"),
        ("daiweijin", "戴围巾"),
        ("daierding", "戴耳钉"),
        ("daiyinxingyanjing", "戴隐形眼镜"),
        ("fangdaihuanlema", "房贷还了吗"),
        ("zuoyejiaoleba", "作业交了吧"),
        ("jipiaodingleba", "机票订了吧"),
        ("qinglesantianjia", "请了三天假"),
    ] {
        let out = type_letters(&engine, py);
        assert_eq!(top_text(&out), want, "{py}");
        engine.reset();
    }
}

#[test]
fn si_prioritizes_four_and_numeral_unit_phrases_rank_first() {
    let engine = engine();

    // 1) 单音节 `si` 首选「四」，且常用同音字排在模糊音「是」之前、纠错项不跟表情
    let si = type_letters(&engine, "si");
    assert_eq!(top_text(&si), "四");
    let si_cands = si["view"]["visible_candidates"].as_array().unwrap();
    let pos_si = si_cands.iter().position(|c| c["text"] == "四").unwrap();
    assert_eq!(pos_si, 0);
    let pos_si_shi = si_cands.iter().position(|c| c["text"] == "是");
    if let Some(shi_idx) = pos_si_shi {
        assert!(
            shi_idx >= 5,
            "模糊音「是」不应挤入 si 的前排精确同音字之前: {si_cands:?}"
        );
        assert_ne!(
            si_cands.get(shi_idx + 1).and_then(|c| c["tag"].as_str()),
            Some("[表情]"),
            "纠错候选后不应插入表情"
        );
    }
    engine.reset();

    // 2) 全拼与前后鼻音混输下的「数词 + 单位/量词」构式及同音正词保护
    for (py, want) in [
        ("sipingfang", "四平方"),
        ("sipinfang", "四平方"),
        ("erpingfang", "二平方"),
        ("wupingfang", "五平方"),
        ("liupingfang", "六平方"),
        ("qipingfang", "七平方"),
        ("bapingfang", "八平方"),
        ("jiupingfang", "九平方"),
        ("shipingfang", "十平方"),
        ("ershipingfang", "二十平方"),
        ("sanshipingfang", "三十平方"),
        ("sishipingfang", "四十平方"),
        ("qishipingfang", "七十平方"),
        ("sipingfangmi", "四平方米"),
        ("qipingfangmi", "七平方米"),
        ("sipingmi", "四平米"),
        ("sigongjin", "四公斤"),
        ("qigongjin", "七公斤"),
        ("bagongli", "八公里"),
        ("sikuaiqian", "四块钱"),
        ("sanjinpingguo", "三斤苹果"),
        ("sipingshui", "四瓶水"),
        ("fanlesibei", "翻了四倍"),
        ("sishi", "四十"),
        ("sanshi", "三十"),
        ("shisi", "十四"),
        // 高频非数词同音整词不受影响
        ("shihezi", "石河子"),
        ("shiyingli", "适应力"),
        ("jixingqi", "急性期"),
        ("jiudian", "酒店"),
        ("liucheng", "流程"),
        ("wutai", "舞台"),
        ("baike", "百科"),
    ] {
        let out = type_letters(&engine, py);
        assert_eq!(top_text(&out), want, "{py}");
        engine.reset();
    }

    // 3) 开启本地大模型后，`sipingfang` 与 `sipinfang` 首选依然稳定为「四平方」
    if let Ok(model) = std::env::var("IME_LLM_TEST_MODEL") {
        if ImeEngine::llm_supported() {
            let _turn = real_model_test_turn();
            let (tx, rx) = mpsc::channel();
            let tx = Mutex::new(tx);
            engine.set_notify(Some(Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            })));
            engine
                .load_llm(std::path::Path::new(&model), 0)
                .expect("load model");
            for py in ["sipingfang", "sipinfang"] {
                let before = type_letters(&engine, py);
                assert_eq!(top_text(&before), "四平方", "{py} before LLM");
                wait_for_ai(&engine, &rx);
                let after = json(&engine.refresh_after_ai());
                assert_eq!(
                    after["visible_candidates"][0]["text"], "四平方",
                    "{py} after LLM"
                );
                engine.reset();
            }
            engine.unload_llm();
        }
    }
}

#[test]
fn fuzzy_nasal_syllable_spans_never_strand_g_and_gangshoushiwan_ranks_first() {
    let engine = engine();

    // 1) 当输入 `gangshou` 首选落入前后鼻音纠错 `gan'shou`（「感受」）时，
    //    音节栏切分必须是 `gang` (0..4) + `shou` (4..8)，绝不能把 `g` 粘到后一音节成 `gan` + `gshou`
    let gs = type_letters(&engine, "gangshou");
    let spans = gs["view"]["syllable_spans"].as_array().unwrap();
    let codes: Vec<&str> = spans.iter().map(|s| s["code_key"].as_str().unwrap()).collect();
    assert_eq!(codes, vec!["gang", "shou"]);
    assert_eq!(spans[0]["start"], 0);
    assert_eq!(spans[0]["end"], 4);
    assert_eq!(spans[1]["start"], 4);
    assert_eq!(spans[1]["end"], 8);
    assert_eq!(gs["view"]["preedit_text"], "gang'shou");
    engine.reset();

    // 2) 动结补语构式「刚/先/快 + 动词 + 完」首选与音节切分验证
    for (py, want, want_preedit) in [
        ("gangshoushiwan", "刚收拾完", "gang'shou'shi'wan"),
        ("kuaishoushiwan", "快收拾完", "kuai'shou'shi'wan"),
        ("xianshoushiwan", "先收拾完", "xian'shou'shi'wan"),
        ("gangzhengliwan", "刚整理完", "gang'zheng'li'wan"),
        ("xianzhengliwan", "先整理完", "xian'zheng'li'wan"),
        ("gangtaolunwan", "刚讨论完", "gang'tao'lun'wan"),
        ("shoushiwan", "收拾完", "shou'shi'wan"),
        ("bianyiwan", "编译完", "bian'yi'wan"),
    ] {
        let out = type_letters(&engine, py);
        assert_eq!(top_text(&out), want, "{py}");
        assert_eq!(out["view"]["preedit_text"], want_preedit, "{py} preedit");
        engine.reset();
    }
}

#[test]
fn separable_verb_object_phrases_rank_first_unpinned_and_pinned() {
    let engine = engine();

    for (py, want) in [
        ("jiaoleshuile", "交了税了"),
        ("jiaoleshui", "交了税"),
        ("baoleshui", "报了税"),
        ("tuileshui", "退了税"),
        ("jiaolefeile", "交了费了"),
        ("qinglejiale", "请了假了"),
        ("kailehuile", "开了会了"),
        ("qianlezile", "签了字了"),
        ("cilezhile", "辞了职了"),
        ("baolejingle", "报了警了"),
        ("tuilehuole", "退了货了"),
        ("falehuole", "发了货了"),
        ("shuilejiaole", "睡了觉了"),
        ("gualehaole", "挂了号了"),
    ] {
        let out = type_letters(&engine, py);
        assert_eq!(top_text(&out), want, "{py}");
        engine.reset();
    }

    // 场景 A：用户先点选双字前缀「交了」固定前两音节，整句预览为「交了税了」，剩余 `shuile` 首选为「税了」
    let first = type_letters(&engine, "jiaoleshuile");
    let cands = first["view"]["visible_candidates"].as_array().unwrap();
    let jiaole_idx = cands.iter().position(|c| c["text"] == "交了").unwrap();
    let after_pin = json(&engine.select_candidate(jiaole_idx));
    assert_eq!(after_pin["view"]["composed_full_sentence"], "交了税了");
    assert_eq!(top_text(&after_pin), "税了");
    engine.reset();

    // 场景 B：触屏逐音节点击固定 `jiao` ->「交」、`le` ->「了」（复现截图里两个独立单字固定态），回到整句模式首选仍为「交了税了」
    type_letters(&engine, "jiaoleshuile");
    let s0 = json(&engine.tap_syllable(0));
    let jiao_idx = s0["view"]["visible_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .position(|c| c["text"] == "交")
        .unwrap();
    engine.select_candidate(jiao_idx);
    let s1 = json(&engine.tap_syllable(1));
    let le_idx = s1["view"]["visible_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .position(|c| c["text"] == "了")
        .unwrap();
    let after_two_syl_pins = json(&engine.select_candidate(le_idx));
    assert_eq!(after_two_syl_pins["view"]["composed_full_sentence"], "交了税了");
    assert_eq!(top_text(&after_two_syl_pins), "交了税了");
    engine.reset();
}

#[test]
fn english_brands_morphology_mixed_sentences_and_raw_fallback_work() {
    let engine = engine();

    // 1. iPhone：规范大小写首选 + 原样小写备选 + 干净单段预编辑
    let iph = type_letters(&engine, "iphone");
    assert_eq!(top_text(&iph), "iPhone");
    assert_eq!(iph["view"]["preedit_text"], "iphone");
    let iph_cands = iph["view"]["visible_candidates"].as_array().unwrap();
    assert!(
        iph_cands.iter().any(|c| c["text"] == "iphone"),
        "expected raw lowercase fallback 'iphone' in {iph_cands:?}"
    );
    engine.reset();

    // 2. 专名补充表、前缀补全、无空格中英混输与 i+<词根> 形态合成
    for (py, want) in [
        ("iphon", "iPhone"),
        ("macboo", "MacBook"),
        ("airpod", "AirPods"),
        ("wodeiphone", "我的 iPhone"),
        ("yongiphonepaizhao", "用 iPhone 拍照"),
        ("ipad", "iPad"),
        ("maileyitaiipad", "买了一台 iPad"),
        ("airpods", "AirPods"),
        ("daizheairpods", "戴着 AirPods"),
        ("macbook", "MacBook"),
        ("imac", "iMac"),
        ("icloud", "iCloud"),
        ("xcode", "Xcode"),
        ("swiftui", "SwiftUI"),
        ("wechat", "WeChat"),
        ("dakaiwechat", "打开 WeChat"),
        ("tiktok", "TikTok"),
        ("youtube", "YouTube"),
        ("typec", "TypeC"),
        ("oled", "OLED"),
        ("hdmi", "HDMI"),
        ("url", "URL"),
        ("imovie", "iMovie"),
        ("ibook", "iBook"),
        ("iphoto", "iPhoto"),
        ("ideal", "ideal"),
        ("image", "image"),
    ] {
        let out = type_letters(&engine, py);
        assert_eq!(top_text(&out), want, "{py}");
        engine.reset();
    }

    // 3. 与中文全拼/高频简拼重叠的词条保持中文第 1 位、规范英文在黄金第 2 位
    for (py, first_want, second_want) in [
        ("bilibili", "哔哩哔哩", "Bilibili"),
        ("ssd", "深深的", "SSD"),
        ("nile", "你了", "Nile"),
    ] {
        let out = type_letters(&engine, py);
        let cands = out["view"]["visible_candidates"].as_array().unwrap();
        assert_eq!(cands[0]["text"], first_want, "{py} #1");
        assert_eq!(cands[1]["text"], second_want, "{py} #2");
        assert_eq!(cands[1]["tag"], "[黄金英文位]", "{py} #2");
        engine.reset();
    }

    // 没敲完的拼音不是英文词：照敲的字母排在第二名的整句后面
    let out = type_letters(&engine, "youxuandesh");
    let cands = out["view"]["visible_candidates"].as_array().unwrap();
    let typed = cands.iter().position(|c| c["text"] == "youxuandesh").expect("照敲的字母也要有");
    assert!(typed >= 2, "照敲的字母不该占第 2 位");
}

/// 候选栏里的文字，从首选开始
fn texts(envelope: &Value) -> Vec<String> {
    let list = envelope["view"]["visible_candidates"].as_array().unwrap();
    list.iter().map(|c| c["text"].as_str().unwrap().to_string()).collect()
}

/// 在空输入框里敲 `letters`，点选 `text`
fn pick(engine: &ImeEngine, letters: &str, text: &str) {
    let list = texts(&type_letters(engine, letters));
    let index = list.iter().position(|t| t == text).unwrap_or_else(|| panic!("{letters} 里没有 {text}：{list:?}"));
    let committed = json(&engine.select_candidate(index));
    assert_eq!(committed["text"], text, "{committed}");
    engine.reset();
    engine.set_context(Some(""));
}

/// 敲 `letters` 时的候选栏
fn typed(engine: &ImeEngine, letters: &str) -> Vec<String> {
    let list = texts(&type_letters(engine, letters));
    engine.reset();
    list
}

#[test]
fn a_fully_typed_english_word_comes_before_longer_guesses() {
    let engine = engine();
    for (word, capitalized, longer) in [
        ("apple", "Apple", "AppleWatch"),
        ("home", "Home", "HomePod"),
        ("what", "What", "WhatsApp"),
        ("java", "Java", "JavaScript"),
        // 和中文撞车的也一样：长词本来排在「插图」「林肯」前面，换成敲全的词后还在前面
        ("chat", "Chat", "ChatGPT"),
        ("link", "Link", "LinkedIn"),
    ] {
        assert_eq!(typed(&engine, word)[..3], [word, capitalized, longer], "{word}");
    }
    // 「戴 AppleWatch」是常见搭配，也不能越过敲全的词
    engine.set_context(Some("他今天戴"));
    assert_eq!(typed(&engine, "apple")[0], "apple");
    engine.set_context(None);

    // 没敲全的照旧补全；中文排第一的，英文还在第 2 位，不另外加首字母大写的
    assert_eq!(typed(&engine, "iphon")[0], "iPhone");
    assert_eq!(typed(&engine, "typesc")[0], "TypeScript");
    let women = typed(&engine, "women");
    assert_eq!(women[..2], ["我们", "women"]);
    assert!(!women.contains(&"Women".to_string()), "{women:?}");
    // 首字母大写的不挤掉完整匹配的中文
    assert_eq!(typed(&engine, "nice")[..3], ["nice", "你测", "Nice"]);
}

#[test]
fn picked_english_words_are_remembered() {
    let engine = engine();
    // 长词、首字母大写的、照敲的，选过哪个下次就先出哪个
    for choice in ["AppleWatch", "Apple", "apple", "AppleWatch", "apple"] {
        pick(&engine, "apple", choice);
        assert_eq!(typed(&engine, "apple")[0], choice);
    }
    // 和中文撞车的词也记得住，也改得回来
    assert_eq!(typed(&engine, "like")[..2], ["立刻", "like"]);
    pick(&engine, "like", "like");
    assert_eq!(typed(&engine, "like")[..2], ["like", "立刻"]);
    pick(&engine, "like", "立刻");
    assert_eq!(typed(&engine, "like")[0], "立刻");

    // 只管敲全的那串字母：句子中间、没敲全的都不受影响，候选栏一个字都不变
    let others = ["womenqu", "nic", "nicesuan", "shout", "peisage"];
    let before = others.map(|letters| typed(&engine, letters));
    for (letters, choice) in
        [("women", "women"), ("nice", "Nice"), ("nice", "nice"), ("shouting", "shouting"), ("sage", "sage")]
    {
        pick(&engine, letters, choice);
        assert_eq!(typed(&engine, letters)[0], choice);
    }
    assert_eq!(others.map(|letters| typed(&engine, letters)), before);
    assert_eq!(before.map(|list| list[0].clone())[..4], ["我们去", "昵称", "你测算", "手套"]);

    // 没敲完的拼音不是词，选了也不记
    pick(&engine, "youxuandesh", "youxuandesh");
    assert_ne!(typed(&engine, "youxuandesh")[0], "youxuandesh");
}

#[test]
fn a_longer_word_used_before_stays_behind_the_typed_word() {
    let engine = engine();
    let commit_top = |letters: &str, text: &str| {
        assert_eq!(top_text(&type_letters(&engine, letters)), text);
        engine.key(IME_KEY_SPACE, 0);
        engine.reset();
    };
    commit_top("github", "GitHub");
    pick(&engine, "github", "github");
    pick(&engine, "github", "GitHub");
    // 没敲全时照旧直接出用过的词，敲全了 git 就先出 Git
    assert_eq!(typed(&engine, "gith")[0], "GitHub");
    assert_eq!(typed(&engine, "git")[..2], ["Git", "GitHub"]);
    // 敲 git 时选过它，才让它排第一
    pick(&engine, "git", "GitHub");
    assert_eq!(typed(&engine, "git")[0], "GitHub");
}

#[test]
fn logistics_compounds_time_delivery_suffixes_and_diverse_pool_work() {
    let engine = engine();
    for (py, want) in [
        ("shunfengbiaokuai", "顺丰标快"),
        ("shunfengtekuai", "顺丰特快"),
        ("shunfengsuyun", "顺丰速运"),
        ("shunfengkuaiyun", "顺丰快运"),
        ("shunfengtongcheng", "顺丰同城"),
        ("shunfengxiaoge", "顺丰小哥"),
        ("shunfengkuaidi", "顺丰快递"),
        ("jingdongbiaokuai", "京东标快"),
        ("jingdongtekuai", "京东特快"),
        ("jingdongkuaidi", "京东快递"),
        ("jingdongwuliu", "京东物流"),
        ("jingdongziying", "京东自营"),
        ("zhongtongkuaidi", "中通快递"),
        ("yundakuaidi", "韵达快递"),
        ("jitusudi", "极兔速递"),
        ("cainiaoyizhan", "菜鸟驿站"),
        ("tongchengjisong", "同城急送"),
        ("cirida", "次日达"),
        ("gerida", "隔日达"),
        ("dangrida", "当日达"),
        ("xiaoshida", "小时达"),
        ("biaokuai", "标快"),
    ] {
        let out = type_letters(&engine, py);
        assert_eq!(top_text(&out), want, "{py}");
        engine.reset();
    }

    // 即使启用真实本地大模型（如手机端 Qwen2.5-0.5B），在有/无上文下输入 shunfengbiaokuai 也稳定保持「顺丰标快」首选
    if let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") {
        if ImeEngine::llm_supported() {
            let _turn = real_model_test_turn();
            let (tx, rx) = mpsc::channel();
            let tx = Mutex::new(tx);
            engine.set_notify(Some(Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            })));
            engine.load_llm(std::path::Path::new(&model), 0).expect("load model");
            for ctx in [None, Some("发个"), Some("寄快递选")] {
                engine.set_context(ctx);
                let initial = type_letters(&engine, "shunfengbiaokuai");
                assert_eq!(top_text(&initial), "顺丰标快", "ctx={ctx:?} initial");
                wait_for_ai(&engine, &rx);
                let refreshed = json(&engine.refresh_after_ai());
                assert_eq!(
                    refreshed["visible_candidates"][0]["text"],
                    "顺丰标快",
                    "ctx={ctx:?} after AI"
                );
                engine.reset();
            }
            engine.unload_llm();
        }
    }
}

#[test]
fn colloquial_sile_phrases_rank_first_with_and_without_local_llm() {
    let engine = engine();
    for (py, want) in [
        ("mafansile", "麻烦死了"),
        ("shengqisile", "生气死了"),
        ("xintengsile", "心疼死了"),
        ("weiqusile", "委屈死了"),
        ("gaoxiaosile", "搞笑死了"),
        ("mojisile", "磨叽死了"),
        ("xiarensile", "吓人死了"),
        ("gangasile", "尴尬死了"),
        ("bahetongsile", "把合同撕了"),
        ("bahaibaosile", "把海报撕了"),
        ("jingongsile", "进公司了"),
        ("youyisile", "有意思了"),
        ("mafanshile", "麻烦事了"),
        ("weikuanfuleba", "尾款付了吧"),
        ("weikuanfule", "尾款付了"),
        ("weikuanjiaoleba", "尾款交了吧"),
        ("weikuanshenmeshihoufu", "尾款什么时候付"),
        ("huokuanfuleba", "货款付了吧"),
        ("fangzufuleba", "房租付了吧"),
        ("zhangdanfuleba", "账单付了吧"),
        ("daikuanhuanleba", "贷款还了吧"),
        ("tuikuandaoleba", "退款到了吧"),
        ("quankuanmaileba", "全款买了吧"),
        ("fuleba", "服了吧"),
    ] {
        let out = type_letters(&engine, py);
        assert_eq!(top_text(&out), want, "{py}");
        engine.reset();
    }

    // 启用真实端侧大模型（Qwen2.5-0.5B）后，无上文与常见聊天上文下均稳定输出「麻烦死了」「尾款付了吧」等
    if let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") {
        if ImeEngine::llm_supported() {
            let _turn = real_model_test_turn();
            let (tx, rx) = mpsc::channel();
            let tx = Mutex::new(tx);
            engine.set_notify(Some(Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            })));
            engine.load_llm(std::path::Path::new(&model), 0).expect("load model");
            for (ctx, py, want) in [
                (None, "mafansile", "麻烦死了"),
                (Some("这件事"), "mafansile", "麻烦死了"),
                (Some("真是"), "mafansile", "麻烦死了"),
                (None, "shengqisile", "生气死了"),
                (None, "weiqusile", "委屈死了"),
                (None, "gaoxiaosile", "搞笑死了"),
                (None, "xiarensile", "吓人死了"),
                (None, "bahetongsile", "把合同撕了"),
                (Some("把"), "hetongsile", "合同撕了"),
                (Some("遇到一件"), "mafanshile", "麻烦事了"),
                (None, "weikuanfuleba", "尾款付了吧"),
                (Some("双十一"), "weikuanfuleba", "尾款付了吧"),
                (Some("尾款"), "fuleba", "付了吧"),
                (None, "huokuanfuleba", "货款付了吧"),
                (None, "fangzufuleba", "房租付了吧"),
                (None, "zhangdanfuleba", "账单付了吧"),
                (None, "weikuanshenmeshihoufu", "尾款什么时候付"),
                (None, "daikuanhuanleba", "贷款还了吧"),
                (None, "tuikuandaoleba", "退款到了吧"),
                (None, "quankuanmaileba", "全款买了吧"),
            ] {
                engine.set_context(ctx);
                let initial = type_letters(&engine, py);
                assert_eq!(top_text(&initial), want, "ctx={ctx:?} py={py} initial");
                wait_for_ai(&engine, &rx);
                let refreshed = json(&engine.refresh_after_ai());
                assert_eq!(
                    refreshed["visible_candidates"][0]["text"],
                    want,
                    "ctx={ctx:?} py={py} after AI"
                );
                engine.reset();
            }
            // 专业语境及需世界知识消歧的同音整句由端侧大模型稳定优选（如「显存位宽」「依照前款」「尾款结了吧」「豪绅出了钱百姓才会出」）
            for (ctx, py, want_after_ai) in [
                (Some("显存"), "weikuan", "位宽"),
                (Some("依照"), "qiankuan", "前款"),
                (None, "weikuanjieleba", "尾款结了吧"),
                (None, "haoshenchuleqianbaixingcaihuichu", "豪绅出了钱百姓才会出"),
            ] {
                engine.set_context(ctx);
                let _ = type_letters(&engine, py);
                wait_for_ai(&engine, &rx);
                let refreshed = json(&engine.refresh_after_ai());
                assert_eq!(
                    refreshed["visible_candidates"][0]["text"],
                    want_after_ai,
                    "ctx={ctx:?} py={py} after AI"
                );
                engine.reset();
            }
            engine.unload_llm();
        }
    }
}

#[test]
fn c_abi_voice_vocabulary_and_correction_smoke() {
    unsafe {
        let lexicon = CString::new(lexicon_path().to_str().unwrap()).unwrap();
        let engine = ime_engine_new(lexicon.as_ptr(), std::ptr::null(), std::ptr::null_mut());
        assert!(!engine.is_null());

        assert_eq!(take(ime_engine_voice_vocabulary(engine, 100)), "[]");

        let text = CString::new("你好世界").unwrap();
        assert_eq!(take(ime_engine_correct_voice_text(engine, text.as_ptr())), "你好世界");

        assert!(ime_engine_correct_voice_text(engine, std::ptr::null()).is_null());
        let bad_utf8 = CString::new(vec![0xFF, 0xFE]).unwrap();
        assert!(ime_engine_correct_voice_text(engine, bad_utf8.as_ptr()).is_null());

        ime_engine_free(engine);
    }
}

#[test]
fn desktop_keys_and_set_english_c_abi() {
    let engine = engine();
    engine
        .configure(r#"{"page_size":5,"touch_syllable_editing":false}"#)
        .expect("configure desktop settings");

    // 1) 输入 zhedan -> 下移高亮第 2 项「这单生意」后按桌面空格直接上屏，且不污染 zhedan
    let view0 = type_letters(&engine, "zhedan");
    assert_eq!(top_text(&view0), "这单");
    assert_eq!(view0["view"]["selected_candidate_index"], 0);
    assert!(view0["view"].get("full_sentence_selected").is_none());

    let after_down = json(&engine.key(IME_KEY_DOWN, 0));
    assert_eq!(after_down["action"], "update");
    assert_eq!(after_down["view"]["selected_candidate_index"], 1);
    let second_text = after_down["view"]["visible_candidates"][1]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(second_text, "这单生意");

    let commit_selected = json(&engine.key(IME_KEY_SPACE_SELECTED, 0));
    assert_eq!(commit_selected["action"], "commit");
    assert_eq!(commit_selected["text"], "这单生意");
    assert!(engine.user_dict_count() >= 1);

    // 2) 上方向键从第 0 项切到「整句」行，视图输出 full_sentence_selected: true
    let _ = type_letters(&engine, "nihao");
    let up = json(&engine.key(IME_KEY_UP, 0));
    assert_eq!(up["view"]["full_sentence_selected"], true);
    let back_down = json(&engine.key(IME_KEY_DOWN, 0));
    assert!(back_down["view"].get("full_sentence_selected").is_none());
    let commit_digit = json(&engine.key(IME_KEY_DIGIT, 1));
    assert_eq!(commit_digit["action"], "commit");
    assert_eq!(commit_digit["text"], "你好");

    // 3) 翻页后桌面 AI 刷新不会把用户拉回第 0 页
    let _ = type_letters(&engine, "shi");
    let p1 = json(&engine.key(IME_KEY_PAGE_DOWN, 0));
    assert_eq!(p1["view"]["page_index"], 1);
    let desktop_refreshed = json(&engine.refresh_after_ai_desktop());
    assert_eq!(desktop_refreshed["page_index"], 1);
    engine.reset();

    // 4) 幂等设置英文模式（输入中途切英文会先把原样字母上屏）
    assert!(!engine.is_english());
    let same_cn = json(&engine.set_english(false));
    assert_eq!(same_cn["action"], "update");
    assert!(!engine.is_english());

    let _ = type_letters(&engine, "hello");
    let to_en = json(&engine.set_english(true));
    assert_eq!(to_en["action"], "commit");
    assert_eq!(to_en["text"], "hello");
    assert!(engine.is_english());

    let same_en = json(&engine.set_english(true));
    assert_eq!(same_en["action"], "update");
    assert!(engine.is_english());

    let back_cn = json(&engine.set_english(false));
    assert_eq!(back_cn["action"], "update");
    assert!(!engine.is_english());

    // 5) 桌面光标逐字移动 + Home/End + Delete
    let _ = type_letters(&engine, "nihao");
    let _ = engine.key(IME_KEY_HOME, 0);
    let _ = engine.key(IME_KEY_CURSOR_RIGHT_CHAR, 0);
    let _ = engine.key(IME_KEY_DELETE, 0);
    let _ = engine.key(IME_KEY_END, 0);
    let after_edit = json(&engine.key(IME_KEY_ENTER, 0));
    assert_eq!(after_edit["action"], "commit");
    assert_eq!(after_edit["text"], "nhao");
}

#[test]
fn t9_mode_decoding_syllable_lock_and_idle_predictions() {
    let engine = engine();
    assert_eq!(ime_ffi_abi_version(), IME_FFI_ABI_VERSION);

    // 1) 全键盘模式下数字键原样 pass，不影响原有行为
    assert_eq!(json(&engine.key(IME_KEY_CHAR, '6' as u32))["action"], "pass");

    // 2) 开启 T9 九宫格模式：输入 64426 -> 你好，视图自带可读 preedit 与 t9_syllables
    engine.configure(r#"{"t9_mode":true}"#).unwrap();
    let mut last = Value::Null;
    for ch in "64426".chars() {
        last = json(&engine.key(IME_KEY_CHAR, ch as u32));
    }
    assert_eq!(last["action"], "update");
    assert_eq!(top_text(&last), "你好");
    assert_eq!(last["view"]["preedit_text"], "ni'hao");
    let syls = last["view"]["t9_syllables"].as_array().unwrap();
    assert!(syls.iter().any(|s| s["syllable"] == "ni" && s["start"] == 0 && s["end"] == 2));
    assert!(syls.iter().any(|s| s["syllable"] == "mi" && s["start"] == 0 && s["end"] == 2));

    // 3) 音节筛选栏锁定 "mi" 后，首选不能再以「你」开头，且筛选栏推进到 2..5
    let locked = json(&engine.select_t9_syllable("mi", 0, 2));
    assert_eq!(locked["action"], "update");
    assert!(!top_text(&locked).starts_with('你'));
    let next_syls = locked["view"]["t9_syllables"].as_array().unwrap();
    assert!(next_syls.iter().any(|s| s["start"] == 2 && s["syllable"] == "hao"));

    // 再次点选 "mi" 解锁恢复「你好」
    let unlocked = json(&engine.select_t9_syllable("mi", 0, 2));
    assert_eq!(top_text(&unlocked), "你好");

    // 4) T9 模式下回车直接上屏当前中文整句（而非原始数字 "64426"）
    let committed = json(&engine.key(IME_KEY_ENTER, 0));
    assert_eq!(committed["action"], "commit");
    assert_eq!(committed["text"], "你好");
    assert!(!engine.is_composing());

    // 5) 空闲上下文联想：空上文给出高频起手词，设置上文后给出 Bigram 联想
    engine.set_context(Some(""));
    let empty_pred = json(&engine.predict_next(12));
    let empty_arr = empty_pred.as_array().unwrap();
    assert_eq!(empty_arr.len(), 12);
    assert_eq!(empty_arr[0], "我");

    engine.set_context(Some("今天"));
    let ctx_pred = json(&engine.predict_next(12));
    assert_eq!(ctx_pred.as_array().unwrap().len(), 12);

    // 6) 切回全键盘模式清空组合且恢复数字 pass
    let _ = engine.key(IME_KEY_CHAR, '6' as u32);
    assert!(engine.is_composing());
    engine.configure(r#"{"t9_mode":false}"#).unwrap();
    assert!(!engine.is_composing());
    assert_eq!(json(&engine.key(IME_KEY_CHAR, '6' as u32))["action"], "pass");

    // 7) P1 · 01 回归：声母筛选锁（9->w->6、7->s、976->w）绝不提交数字
    engine.configure(r#"{"t9_mode":true}"#).unwrap();
    let _ = engine.key(IME_KEY_CHAR, '9' as u32);
    let _ = engine.select_t9_syllable("w", 0, 1);
    let _ = engine.key(IME_KEY_CHAR, '6' as u32);
    let commit_wo = json(&engine.key(IME_KEY_ENTER, 0));
    assert_eq!(commit_wo["action"], "commit");
    assert_eq!(commit_wo["text"], "我");

    let _ = engine.key(IME_KEY_CHAR, '7' as u32);
    let _ = engine.select_t9_syllable("s", 0, 1);
    let commit_s = json(&engine.key(IME_KEY_ENTER, 0));
    assert_eq!(commit_s["action"], "commit");
    assert!(!commit_s["text"].as_str().unwrap().bytes().any(|b| b.is_ascii_digit()));

    for ch in "976".chars() {
        let _ = engine.key(IME_KEY_CHAR, ch as u32);
    }
    let locked_wsm = json(&engine.select_t9_syllable("w", 0, 1));
    assert_eq!(top_text(&locked_wsm), "为什么");
    engine.reset();

    // 8) P1 · 03 回归：跨布局快照隔离（T9 快照不能在全键盘恢复，全键盘快照不能在 T9 恢复；同布局恢复保留锁定）
    for ch in "64426".chars() {
        let _ = engine.key(IME_KEY_CHAR, ch as u32);
    }
    let _ = engine.select_t9_syllable("mi", 0, 2);
    let t9_snap = engine.snapshot().expect("t9 snapshot");
    assert!(t9_snap.contains("\"t9_mode\":true"), "{t9_snap}");

    engine.configure(r#"{"t9_mode":false}"#).unwrap();
    assert_eq!(json(&engine.restore_snapshot(&t9_snap))["action"], "pass");
    assert!(!engine.is_composing());

    // 在全键盘拍快照，切回 T9 后同样拒绝恢复
    let _ = type_letters(&engine, "nihao");
    let qwerty_snap = engine.snapshot().expect("qwerty snapshot");
    assert!(qwerty_snap.contains("\"t9_mode\":false"), "{qwerty_snap}");

    engine.configure(r#"{"t9_mode":true}"#).unwrap();
    assert_eq!(json(&engine.restore_snapshot(&qwerty_snap))["action"], "pass");
    assert!(!engine.is_composing());

    // 同为 T9 恢复 T9 快照：完整保留锁定状态 "mi"
    let restored_t9 = json(&engine.restore_snapshot(&t9_snap));
    assert_eq!(restored_t9["action"], "update");
    assert!(!top_text(&restored_t9).starts_with('你'));
    engine.reset();
}

/// 等待后台写盘线程把 `needle` 写入 `path`
fn wait_for_user_dict_contains(path: &std::path::Path, needle: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(content) = std::fs::read_to_string(path) {
            if content.contains(needle) {
                return;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {} to contain {:?}",
            path.display(),
            needle
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn find_candidate_index(engine: &ImeEngine, target: &str) -> Option<usize> {
    let page = json(&engine.candidates(0, 120));
    page["candidates"]
        .as_array()?
        .iter()
        .position(|c| c["text"].as_str() == Some(target))
}

/// 复审 A 回归：在完整词库与内置回退词库上，686(nun)、句中 64+686 及 fallback 下的 583(lve)/683(nve)/782(rua)
/// 均不可被锁定或经由 Enter/Space/Shift 吐出原始数字编码（如 `"6 8 6"` / `"你 6 8 6"`）。
#[test]
fn t9_audit_a_no_raw_digit_commit_across_both_lexicons() {
    let fallback = repo_root().join("platforms/ios/Resources/fallback_lexicon.bin");
    let mut paths = vec![("full", lexicon_path())];
    if fallback.exists() {
        paths.push(("fallback", fallback));
    }
    for (name, lex_path) in paths {
        let eng = ImeEngine::open(&lex_path, None).expect("open");
        eng.configure(r#"{"t9_mode":true,"ai_enabled":false}"#).unwrap();

        // 1) 686：侧栏不含 nun；直接通过 FFI 尝试锁 nun 也会被拒绝；Enter/Space 均不提交数字
        let mut last = Value::Null;
        for ch in "686".chars() {
            last = json(&eng.key(IME_KEY_CHAR, ch as u32));
        }
        let rail = last["view"]["t9_syllables"].as_array().unwrap();
        assert!(
            !rail.iter().any(|o| o["syllable"] == "nun"),
            "{name}: 686 rail must not contain nun: {rail:?}"
        );
        let after_try = json(&eng.select_t9_syllable("nun", 0, 3));
        assert!(
            !after_try["view"]["t9_syllables"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["syllable"] == "nun" && o["is_locked"] == true),
            "{name}: direct lock of nun must be rejected"
        );
        for commit_key in [IME_KEY_ENTER, IME_KEY_SPACE] {
            let res = json(&eng.key(commit_key, 0));
            if res["action"] == "commit" {
                let txt = res["text"].as_str().unwrap_or("");
                assert!(
                    !txt.bytes().any(|b| b.is_ascii_digit()),
                    "{name}: 686 key={commit_key} committed digits: {txt:?}"
                );
            }
            eng.reset();
            for ch in "686".chars() {
                let _ = eng.key(IME_KEY_CHAR, ch as u32);
            }
        }
        eng.reset();

        // 2) 句中 64(ni) + 686：锁 ni 后焦点在 2，侧栏不含 nun，强锁 nun 被拒绝，Enter 绝不吐出 "你 6 8 6"
        for ch in "64686".chars() {
            let _ = eng.key(IME_KEY_CHAR, ch as u32);
        }
        let locked_ni = json(&eng.select_t9_syllable("ni", 0, 2));
        let rail_mid = locked_ni["view"]["t9_syllables"].as_array().unwrap();
        assert!(
            !rail_mid.iter().any(|o| o["syllable"] == "nun"),
            "{name}: 64686@2 rail must not contain nun: {rail_mid:?}"
        );
        let _ = eng.select_t9_syllable("nun", 2, 5);
        let enter_res = json(&eng.key(IME_KEY_ENTER, 0));
        if enter_res["action"] == "commit" {
            let txt = enter_res["text"].as_str().unwrap_or("");
            assert!(
                !txt.bytes().any(|b| b.is_ascii_digit()),
                "{name}: 64686 committed digits: {txt:?}"
            );
        }
        eng.reset();
    }
}

/// 复审 B 回归：九宫格简拼（如 `256 -> 不可能`、`976 -> 为什么`）点选中间单键音节：
/// - 候选中无任何原始数字 / `[英文大写]`；
/// - 首位提供等宽单字候选，侧栏展示对应单键声母（如 `k`/`s`）；
/// - 选中替换字后保留前后简拼原字，不把「不可能」改坏成「啊咯」或「啊 5 吗」。
#[test]
fn t9_audit_b_tap_middle_abbrev_syllable_no_digits_and_preserves_siblings() {
    let eng = engine();
    eng.configure(r#"{"t9_mode":true,"ai_enabled":false}"#).unwrap();

    // 1) 256 -> 不可能，点选中间 k（index 1）
    for ch in "256".chars() {
        let _ = eng.key(IME_KEY_CHAR, ch as u32);
    }
    let tapped = json(&eng.tap_syllable(1));
    let page = json(&eng.candidates(0, 60));
    let cands = page["candidates"].as_array().unwrap();
    assert!(!cands.is_empty());
    assert!(
        cands.iter().all(|c| {
            let t = c["text"].as_str().unwrap_or("");
            !t.bytes().any(|b| b.is_ascii_digit()) && c["tag"].as_str() != Some("[英文大写]")
        }),
        "256 tap k must not include digits/[英文大写]: {cands:?}"
    );
    assert!(
        cands[0]["consumed_len"] == 1 && !cands[0]["text"].as_str().unwrap().is_ascii(),
        "256 tap k top candidate should be same-width Hanzi: {:?}",
        cands[0]
    );
    let rail = tapped["view"]["t9_syllables"].as_array().unwrap();
    assert!(
        rail.iter().any(|o| o["syllable"] == "k" && o["start"] == 1 && o["end"] == 2),
        "256 tap k rail should offer k: {rail:?}"
    );
    // 选一个等宽单字（如「看」）：应保留前字「不」与后字「能」，不退化成「啊...」
    let kan_idx = cands
        .iter()
        .position(|c| c["text"] == "看" && c["consumed_len"] == 1)
        .expect("256 tap k should offer 看");
    let after_kan = json(&eng.select_candidate(kan_idx));
    assert_eq!(after_kan["action"], "update");
    assert_eq!(after_kan["view"]["composed_full_sentence"], "不看能");
    let committed = json(&eng.commit_full_sentence());
    assert_eq!(committed["action"], "commit");
    assert_eq!(committed["text"], "不看能");

    // 选跨键 2 字/单字（如「咯」占 56）：应保留前字「不」，变成「不咯」而非「啊咯」
    for ch in "256".chars() {
        let _ = eng.key(IME_KEY_CHAR, ch as u32);
    }
    let _ = eng.tap_syllable(1);
    let page2 = json(&eng.candidates(0, 80));
    if let Some(lo_idx) = page2["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .position(|c| c["text"] == "咯")
    {
        let after_lo = json(&eng.select_candidate(lo_idx));
        let final_text = if after_lo["action"] == "commit" {
            after_lo["text"].as_str().unwrap().to_string()
        } else {
            json(&eng.commit_full_sentence())["text"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(final_text, "不咯", "picking 咯 after tap k must preserve 不");
    } else {
        eng.reset();
    }

    // 2) 976 -> 为什么，点选中间 s（index 1）
    for ch in "976".chars() {
        let _ = eng.key(IME_KEY_CHAR, ch as u32);
    }
    let tapped_wsm = json(&eng.tap_syllable(1));
    let wsm_page = json(&eng.candidates(0, 60));
    let wsm_cands = wsm_page["candidates"].as_array().unwrap();
    assert!(
        wsm_cands.iter().all(|c| {
            let t = c["text"].as_str().unwrap_or("");
            !t.bytes().any(|b| b.is_ascii_digit())
        }),
        "976 tap s must not contain digits: {wsm_cands:?}"
    );
    assert_eq!(wsm_cands[0]["consumed_len"], 1, "976 tap s should put same-width Hanzi before 破");
    assert!(
        tapped_wsm["view"]["t9_syllables"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["syllable"] == "s" && o["start"] == 1 && o["end"] == 2),
        "976 tap s rail should include s"
    );
    let shi_idx = wsm_cands
        .iter()
        .position(|c| c["text"] == "是" && c["consumed_len"] == 1)
        .expect("976 tap s should include 是");
    let after_shi = json(&eng.select_candidate(shi_idx));
    assert_eq!(after_shi["action"], "update");
    assert_eq!(after_shi["view"]["composed_full_sentence"], "为是么");
    eng.reset();
}

/// 复审 C 回归：通过九宫格 `326'426`、全键盘 `fangan` 以及旧版无 `syllable_code` JSON 学会「反感」后，
/// 在九宫格锁定 `fang` + `an` 或显式输入 `3264'26` 时，无论空上文还是「我很」上文，
/// 首选均为「方案」，「反感」彻底不出现在候选列表中。
#[test]
fn t9_audit_c_user_dict_syllable_boundary_prevents_fangan_leak() {
    let base_dir = std::env::temp_dir().join(format!("ime-t9-audit-c-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base_dir);
    std::fs::create_dir_all(&base_dir).unwrap();

    let assert_fangan_clean = |dict_path: &std::path::Path, label: &str| {
        let eng = ImeEngine::open(&lexicon_path(), Some(dict_path)).expect("reopen");
        eng.configure(r#"{"t9_mode":true,"ai_enabled":false}"#).unwrap();
        for ctx in ["", "我很"] {
            // 方式 1：326426 锁定 fang + an
            eng.reset();
            eng.set_context(Some(ctx));
            for ch in "326426".chars() {
                let _ = eng.key(IME_KEY_CHAR, ch as u32);
            }
            let _ = eng.select_t9_syllable("fang", 0, 4);
            let locked = json(&eng.select_t9_syllable("an", 4, 6));
            let cands = json(&eng.candidates(0, 40));
            let texts: Vec<&str> = cands["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|c| c["text"].as_str())
                .collect();
            assert_eq!(
                top_text(&locked),
                "方案",
                "{label} ctx={ctx:?} locked fang+an top should be 方案, got {texts:?}"
            );
            assert!(
                !texts.contains(&"反感"),
                "{label} ctx={ctx:?} locked fang+an must not leak 反感: {texts:?}"
            );

            // 方式 2：显式分词 3264'26
            eng.reset();
            eng.set_context(Some(ctx));
            for ch in "3264'26".chars() {
                let _ = eng.key(IME_KEY_CHAR, ch as u32);
            }
            let split_cands = json(&eng.candidates(0, 40));
            let split_texts: Vec<&str> = split_cands["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|c| c["text"].as_str())
                .collect();
            assert_eq!(
                split_texts.first().copied(),
                Some("方案"),
                "{label} ctx={ctx:?} explicit 3264'26 top should be 方案, got {split_texts:?}"
            );
            assert!(
                !split_texts.contains(&"反感"),
                "{label} ctx={ctx:?} explicit 3264'26 must not leak 反感: {split_texts:?}"
            );
        }
    };

    // 路径 1：九宫格学习 326'426 -> 反感
    let p1 = base_dir.join("t9_learn.json");
    {
        let eng = ImeEngine::open(&lexicon_path(), Some(&p1)).expect("open");
        eng.configure(r#"{"t9_mode":true,"ai_enabled":false}"#).unwrap();
        eng.set_context(Some("我很"));
        for ch in "326'426".chars() {
            let _ = eng.key(IME_KEY_CHAR, ch as u32);
        }
        let idx = find_candidate_index(&eng, "反感").expect("326'426 should have 反感");
        assert_eq!(json(&eng.select_candidate(idx))["text"], "反感");
    }
    wait_for_user_dict_contains(&p1, "反感");
    assert_fangan_clean(&p1, "t9_learn");

    // 路径 2：全键盘学习 fangan -> 反感
    let p2 = base_dir.join("qwerty_learn.json");
    {
        let eng = ImeEngine::open(&lexicon_path(), Some(&p2)).expect("open");
        eng.configure(r#"{"t9_mode":false,"ai_enabled":false}"#).unwrap();
        eng.set_context(Some("我很"));
        let _ = type_letters(&eng, "fangan");
        let idx = find_candidate_index(&eng, "反感").expect("fangan should have 反感");
        assert_eq!(json(&eng.select_candidate(idx))["text"], "反感");
    }
    wait_for_user_dict_contains(&p2, "反感");
    assert_fangan_clean(&p2, "qwerty_learn");

    // 路径 3：旧版落盘 JSON（无 syllable_code 字段，仅归一化 key "fangan"）
    let p3 = base_dir.join("legacy.json");
    let now_ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let legacy_json = format!(
        r#"{{"records":{{"fangan\t反感":{{"text":"反感","code_key":"fangan","dynamic_score":12.0,"last_updated_secs":{now_ts},"commit_count":5,"explicit_count":3}}}},"custom_words":{{"fangan":["反感"]}},"user_bigrams":{{}},"decay_lambda":0.0000011}}"#
    );
    std::fs::write(&p3, legacy_json).unwrap();
    assert_eq!(ImeEngine::open(&lexicon_path(), Some(&p3)).expect("open").user_dict_count(), 1, "旧版文件读得进来");
    assert_fangan_clean(&p3, "legacy_no_syllable_code");

    let _ = std::fs::remove_dir_all(&base_dir);
}

/// 复审 D 回归：九宫格跨读音改选学习落盘重开生效（6 个实测用例），同时隔离无关上文并尊重手动锁音节。
#[test]
fn t9_audit_d_cross_reading_learning_persists_and_respects_context_and_locks() {
    let base_dir = std::env::temp_dir().join(format!("ime-t9-audit-d-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base_dir);
    std::fs::create_dir_all(&base_dir).unwrap();
    let dict_path = base_dir.join("user_dict.json");

    let cases = [
        ("943326", "这单"),
        ("62326", "那单"),
        ("9426842674", "西安天气"),
        ("62226", "拿包"),
        ("627426", "拿票"),
        ("6347426", "没票"),
    ];

    {
        let eng = ImeEngine::open(&lexicon_path(), Some(&dict_path)).expect("open");
        eng.configure(r#"{"t9_mode":true,"ai_enabled":false}"#).unwrap();
        for (digits, target) in cases {
            eng.reset();
            eng.set_context(Some("我想了解"));
            for ch in digits.chars() {
                let _ = eng.key(IME_KEY_CHAR, ch as u32);
            }
            let idx = find_candidate_index(&eng, target)
                .unwrap_or_else(|| panic!("digits={digits} missing target {target}"));
            let commit = json(&eng.select_candidate(idx));
            assert_eq!(commit["action"], "commit");
            assert_eq!(commit["text"], target);
        }
    }
    wait_for_user_dict_contains(&dict_path, "没票");

    // 落盘重开：同上文「我想了解」下全部 6 个跨读音词一次改选即跃升第 1 位
    let eng = ImeEngine::open(&lexicon_path(), Some(&dict_path)).expect("reopen");
    eng.configure(r#"{"t9_mode":true,"ai_enabled":false}"#).unwrap();
    for (digits, target) in cases {
        eng.reset();
        eng.set_context(Some("我想了解"));
        let mut last = Value::Null;
        for ch in digits.chars() {
            last = json(&eng.key(IME_KEY_CHAR, ch as u32));
        }
        assert_eq!(
            top_text(&last),
            target,
            "after reload under 我想了解, {digits} should rank {target} #1, got {:?}",
            last["view"]["visible_candidates"]
        );
    }

    // 1) 上文隔离：仅在「我想了解」改选过 1 次「这单」，换到不相关上文「我把文章」不应劫持「写到」
    eng.reset();
    eng.set_context(Some("我把文章"));
    let mut unrelated = Value::Null;
    for ch in "943326".chars() {
        unrelated = json(&eng.key(IME_KEY_CHAR, ch as u32));
    }
    assert_eq!(
        top_text(&unrelated),
        "写到",
        "unrelated context 我把文章 should still rank 写到 #1"
    );

    // 2) 音节锁定优先：仍在「我想了解」下手动锁定 xie，必须服从锁定返回「写到」而非学过的「这单」
    eng.reset();
    eng.set_context(Some("我想了解"));
    for ch in "943326".chars() {
        let _ = eng.key(IME_KEY_CHAR, ch as u32);
    }
    let locked_xie = json(&eng.select_t9_syllable("xie", 0, 3));
    assert_eq!(
        top_text(&locked_xie),
        "写到",
        "explicit lock xie under 我想了解 must override learned 这单"
    );

    let _ = std::fs::remove_dir_all(&base_dir);
}

/// 复审第 5 节成对回归：`2483292653` 同时覆盖「出发早了」与「出发晚了」；
/// 启用端侧大模型时，「我们今天 + 2483292653」两句都在前五，「当前 + 路径 / 这个 + 前提」不被跨读音词误改。
/// 「我们今天出发早了 / 出发晚了」都说得通，模型给的分几乎一样（同一个模型的三种量化：-0.1 / +0.3 / +0.8 nat），所以不规定谁是首选。
#[test]
fn t9_audit_paired_chufa_and_contextual_collocations() {
    let eng = engine();
    eng.configure(r#"{"t9_mode":true,"ai_enabled":false}"#).unwrap();
    for ch in "2483292653".chars() {
        let _ = eng.key(IME_KEY_CHAR, ch as u32);
    }
    let cands = json(&eng.candidates(0, 40));
    let texts: Vec<&str> = cands["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["text"].as_str())
        .collect();
    assert!(texts.contains(&"出发早了"), "2483292653 missing 出发早了: {texts:?}");
    assert!(texts.contains(&"出发晚了"), "2483292653 missing 出发晚了: {texts:?}");
    eng.reset();

    if let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") {
        if ImeEngine::llm_supported() {
            let _turn = real_model_test_turn();
            let (tx, rx) = mpsc::channel();
            let tx = Mutex::new(tx);
            eng.set_notify(Some(Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            })));
            eng.configure(r#"{"t9_mode":true,"ai_enabled":true}"#).unwrap();
            eng.load_llm(std::path::Path::new(&model), 0).expect("load model");
            for (ctx, digits, expect) in [
                ("我们今天", "2483292653", None),
                ("当前", "585464", Some("路径")),
                ("这个", "742684", Some("前提")),
                ("", "22649632423452334", Some("帮我带杯咖啡")),
                ("", "6343245293663787426", Some("没带卡怎么取钱")),
            ] {
                eng.reset();
                eng.set_context(Some(ctx));
                for ch in digits.chars() {
                    let _ = eng.key(IME_KEY_CHAR, ch as u32);
                }
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while eng.ai_result_pending() && std::time::Instant::now() < deadline {
                    let _ = rx.recv_timeout(Duration::from_millis(50));
                }
                let refreshed = json(&eng.refresh_after_ai());
                let Some(expect) = expect else {
                    let top5: Vec<&str> = refreshed["visible_candidates"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .take(5)
                        .filter_map(|c| c["text"].as_str())
                        .collect();
                    assert!(
                        top5.contains(&"出发早了") && top5.contains(&"出发晚了"),
                        "T9+LLM ctx={ctx} digits={digits} should keep both in top5, got {top5:?}"
                    );
                    continue;
                };
                assert_eq!(
                    refreshed["visible_candidates"][0]["text"],
                    expect,
                    "T9+LLM ctx={ctx} digits={digits}"
                );
            }
            eng.unload_llm();
        }
    }
}

#[test]
fn exact_sentences_markov_dedup_and_bigram_attested_outliers_rank_cleanly() {
    let eng = engine();

    // 1) 无上文精确整句、泛化学校句式、不想/让娃/让孩子、地名及方向/属性搭配、与反向对照
    for (py, want) in [
        ("woshibuxiangrangwazhuxiao", "我是不想让娃住校"),
        ("tabuxiangrangwazhuxiao", "他不想让娃住校"),
        ("wobuxiangranghaizizhuxiao", "我不想让孩子住校"),
        ("woshibuxiangranghaizizhuxiao", "我是不想让孩子住校"),
        ("haizibuxiangzhuxiao", "孩子不想住校"),
        ("silihaoxiangdouyaozhuxiao", "私立好像都要住校"),
        ("silihaoxiangyaozhuxiao", "私立好像要住校"),
        ("silikeyizhuxiao", "私立可以住校"),
        ("silixuexiaodouyaozhuxiao", "私立学校都要住校"),
        ("siligaozhongdouyaozhuxiao", "私立高中都要住校"),
        ("gonglihaoxiangdouyaozhuxiao", "公立好像都要住校"),
        ("minbanhaoxiangdouyaozhuxiao", "民办好像都要住校"),
        ("gaozhonghaoxiangdouyaozhuxiao", "高中好像都要住校"),
        ("silidexuexiao", "私立的学校"),
        ("silidouhengui", "私立都很贵"),
        ("sili", "私立"),
        ("buxiang", "不想"),
        ("quchongsheng", "去冲绳"),
        ("woquchongsheng", "我去冲绳"),
        ("woxiangquchongsheng", "我想去冲绳"),
        ("xiangquchongsheng", "想去冲绳"),
        ("mingtianquchongsheng", "明天去冲绳"),
        ("zaichongsheng", "在冲绳"),
        ("quchongshengwan", "去冲绳玩"),
        ("chongshenglvyou", "冲绳旅游"),
        ("chongshengjiudian", "冲绳酒店"),
        ("chongshengtianqi", "冲绳天气"),
        ("chongshenggonglue", "冲绳攻略"),
        ("chongshenghaibian", "冲绳海边"),
        ("chongshengjipiao", "冲绳机票"),
        ("chongshengdehai", "冲绳的海"),
        ("ququfu", "去曲阜"),
        ("hainansheng", "海南省"),
        ("bailin", "柏林"),
        ("chaozhou", "潮州"),
        ("suanmo", "蒜末"),
        // 反向本义对照：不可误伤
        ("shiliqiangda", "实力强大"),
        ("shilixiajiang", "视力下降"),
        ("zhuxiaozhanghao", "注销账号"),
        ("zhuxiaoyonghu", "注销用户"),
        ("woyaozhuxiaozhanghao", "我要注销账号"),
        ("yidianyebuxiang", "一点也不像"),
        ("chongshengxiaoshuo", "重生小说"),
        ("yuhuochongsheng", "浴火重生"),
        ("baixindeqian", "百姓的钱"),
        ("nashishayingqide", "那是啥引起的"),
        ("qunatang", "去拿糖"),
        ("sipinfang", "四平方"),
    ] {
        eng.reset();
        eng.set_context(Some(""));
        let out = type_letters(&eng, py);
        assert_eq!(top_text(&out), want, "input={py}");
    }

    // 2) 有上文规则排序回归
    for (ctx, py, want) in [
        ("私立好像都要", "zhuxiao", "住校"),
        ("我看", "silihaoxiangdouyaozhuxiao", "私立好像都要住校"),
        ("公立不用，", "silihaoxiangdouyaozhuxiao", "私立好像都要住校"),
        ("说实话，", "woshibuxiangrangwazhuxiao", "我是不想让娃住校"),
        ("我想去", "chongsheng", "冲绳"),
        ("我现在在", "chongsheng", "冲绳"),
        ("下个月打算去", "chongsheng", "冲绳"),
        ("账号需要", "zhuxiao", "注销"),
        ("浴火", "chongsheng", "重生"),
    ] {
        eng.reset();
        eng.set_context(Some(ctx));
        let out = type_letters(&eng, py);
        assert_eq!(top_text(&out), want, "ctx={ctx} input={py}");
    }

    // `chongsheng` 单输时，「冲绳」必须位于首屏前三位（紧随「重生」及表情之后，不被模糊音纠错词批量挤到后页）
    eng.reset();
    eng.set_context(Some(""));
    let cs = type_letters(&eng, "chongsheng");
    let cs_top3: Vec<&str> = cs["view"]["visible_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .take(3)
        .filter_map(|c| c["text"].as_str())
        .collect();
    assert!(
        cs_top3.contains(&"冲绳"),
        "冲绳应进入 chongsheng 首屏前三位（紧随重生及表情之后）: {cs_top3:?}"
    );

    // `sili` 单输时，前 2 位均应为精确同音词（私立、私利），模糊纠错词「实力」最多占第 3 位专席
    eng.reset();
    eng.set_context(Some(""));
    let sl = type_letters(&eng, "sili");
    let sl_top3: Vec<&str> = sl["view"]["visible_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .take(3)
        .filter_map(|c| c["text"].as_str())
        .collect();
    assert_eq!(&sl_top3[..2], &["私立", "私利"], "sili 前两位应为精确词: {sl_top3:?}");

    // 3) 被动接受默认首选「重生」1 次后，同会话内不得污染「去冲绳」「冲绳旅游」
    eng.reset();
    eng.set_context(Some(""));
    let _ = type_letters(&eng, "chongsheng");
    let committed = json(&eng.key(IME_KEY_SPACE, 0));
    assert_eq!(committed["text"], "重生");
    for (py, want) in [("quchongsheng", "去冲绳"), ("chongshenglvyou", "冲绳旅游")] {
        eng.reset();
        eng.set_context(Some(""));
        let out = type_letters(&eng, py);
        assert_eq!(
            top_text(&out),
            want,
            "passive accept of 重生 must not poison {py}"
        );
    }

    if let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") {
        if ImeEngine::llm_supported() {
            let _turn = real_model_test_turn();
            let model_name = std::path::Path::new(&model)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let (tx, rx) = mpsc::channel();
            let tx = Mutex::new(tx);
            eng.set_notify(Some(Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            })));
            eng.configure(r#"{"ai_enabled":true}"#).unwrap();
            eng.load_llm(std::path::Path::new(&model), 0).expect("load model");
            let wait_and_top = |ctx: &str, py: &str| -> String {
                eng.reset();
                eng.set_context(Some(ctx));
                let _ = type_letters(&eng, py);
                let deadline = std::time::Instant::now() + Duration::from_secs(15);
                while eng.ai_result_pending() && std::time::Instant::now() < deadline {
                    let _ = rx.recv_timeout(Duration::from_millis(50));
                }
                let refreshed = json(&eng.refresh_after_ai());
                refreshed["visible_candidates"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .to_string()
            };
            // 双模型（Qwen2.5-0.5B 与 Qwen3-0.6B）均必须稳定通过的核心用例（含已被动上屏「重生」后的「去冲绳」「冲绳旅游」）
            for (ctx, py, want) in [
                ("", "woshibuxiangrangwazhuxiao", "我是不想让娃住校"),
                ("", "tabuxiangrangwazhuxiao", "他不想让娃住校"),
                ("", "wobuxiangranghaizizhuxiao", "我不想让孩子住校"),
                ("", "haizibuxiangzhuxiao", "孩子不想住校"),
                ("", "silihaoxiangdouyaozhuxiao", "私立好像都要住校"),
                ("", "silihaoxiangyaozhuxiao", "私立好像要住校"),
                ("", "silikeyizhuxiao", "私立可以住校"),
                ("", "silixuexiaodouyaozhuxiao", "私立学校都要住校"),
                ("", "siligaozhongdouyaozhuxiao", "私立高中都要住校"),
                ("", "gonglihaoxiangdouyaozhuxiao", "公立好像都要住校"),
                ("", "minbanhaoxiangdouyaozhuxiao", "民办好像都要住校"),
                ("", "gaozhonghaoxiangdouyaozhuxiao", "高中好像都要住校"),
                ("", "quchongsheng", "去冲绳"),
                ("", "chongshenglvyou", "冲绳旅游"),
                ("", "woxiangquchongsheng", "我想去冲绳"),
                ("", "quchongshengwan", "去冲绳玩"),
                ("我看", "silihaoxiangdouyaozhuxiao", "私立好像都要住校"),
                ("公立不用，", "silihaoxiangdouyaozhuxiao", "私立好像都要住校"),
                ("私立好像都要", "zhuxiao", "住校"),
                ("说实话，", "woshibuxiangrangwazhuxiao", "我是不想让娃住校"),
                ("账号需要", "zhuxiao", "注销"),
                ("浴火", "chongsheng", "重生"),
            ] {
                assert_eq!(
                    wait_and_top(ctx, py),
                    want,
                    "LLM({model_name}) ctx={ctx:?} input={py}"
                );
            }
            // 主推默认模型 Qwen2.5-0.5B 额外严格验收有上文地名与属性短语
            if model_name.contains("qwen2.5") {
                for (ctx, py, want) in [
                    ("我想去", "chongsheng", "冲绳"),
                    ("我现在在", "chongsheng", "冲绳"),
                    ("下个月打算去", "chongsheng", "冲绳"),
                    ("", "woquchongsheng", "我去冲绳"),
                    ("", "chongshengjiudian", "冲绳酒店"),
                    ("", "chongshenggonglue", "冲绳攻略"),
                ] {
                    assert_eq!(
                        wait_and_top(ctx, py),
                        want,
                        "LLM({model_name}) ctx={ctx:?} input={py}"
                    );
                }
            }
            eng.unload_llm();
        }
    }
}

#[test]
fn fallback_base_lexicon_protects_exact_input_without_bigrams() {
    let fallback_path = repo_root().join("platforms/ios/Resources/fallback_lexicon.bin");
    if !fallback_path.exists() {
        return;
    }
    let eng = ImeEngine::open(&fallback_path, None).expect("open fallback lexicon");

    // 即使在无二元搭配表（bigram_count == 0）的内置基础词库下，精确输入的「sili…」也不应被模糊音纠错「实力…」抢占首位
    for py in [
        "silihaoxiangdouyaozhuxiao",
        "silidexuexiao",
        "silidouhengui",
        "sili",
    ] {
        eng.reset();
        let out = type_letters(&eng, py);
        let top = top_text(&out);
        let top_tag = out["view"]["visible_candidates"][0]["tag"]
            .as_str()
            .unwrap_or("");
        assert!(
            !top.starts_with("实力") && !top_tag.starts_with("[纠错"),
            "fallback lexicon input={py} must not be hijacked by fuzzy 实力: top={top:?} tag={top_tag:?}"
        );
    }
    // 基础词库单输 `sili` 时，「私利」「私立」均位于前 2 精确候选
    eng.reset();
    let sl = type_letters(&eng, "sili");
    let sl_top2: Vec<&str> = sl["view"]["visible_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .take(2)
        .filter_map(|c| c["text"].as_str())
        .collect();
    assert!(
        sl_top2.contains(&"私立") && sl_top2.contains(&"私利"),
        "fallback lexicon sili top2 should contain 私立 & 私利: {sl_top2:?}"
    );
    // 反向对照在基础词库下同样不可退化
    for (py, want) in [
        ("shiliqiangda", "实力强大"),
        ("baixindeqian", "百姓的钱"),
        ("sipinfang", "四平方"),
    ] {
        eng.reset();
        let out = type_letters(&eng, py);
        assert_eq!(top_text(&out), want, "fallback lexicon reverse control input={py}");
    }
}

#[test]
fn paired_context_head_priority_newline_boundary_and_tail_contrast_visibility() {
    let eng = engine();

    // 1) 中心语优先 + 受事话题 O-V + 紧邻二跳守卫 + 兼语动词句末处所守卫（无模型即须全部准确）
    for (ctx, py, want) in [
        ("学生账号需要", "zhuxiao", "注销"),
        ("学生账户需要", "zhuxiao", "注销"),
        ("学生学籍需要", "zhuxiao", "注销"),
        ("学生会员需要", "zhuxiao", "注销"),
        ("这个学生账号需要", "zhuxiao", "注销"),
        ("学生需要", "zhuxiao", "住校"),
        ("私立需要", "zhuxiao", "住校"),
        ("公立需要", "zhuxiao", "住校"),
        ("已经修复", "bingbianyihao", "并编译好"),
        ("初步", "jianli", "建立"),
        ("生活", "zili", "自理"),
        ("诺贝尔", "hepingjiang", "和平奖"),
        ("多读书对身心", "youyi", "有益"),
        ("这门传统手工", "jiyi", "技艺"),
        ("行政", "quanli", "权力"),
        ("", "buxiangranghaizishoushang", "不想让孩子受伤"),
        ("", "wobuxiangranghaizishoushang", "我不想让孩子受伤"),
        ("", "tabuxiangranghaizishoushang", "他不想让孩子受伤"),
        ("", "wobuxiangranghaizizhuxiao", "我不想让孩子住校"),
        // 统一换行边界：末尾换行代表另起新行，绝不跨行继承上一行话题或二元衔接
        ("我想去\n", "chongsheng", "重生"),
        ("高中都要\n", "zhuxiao", "注销"),
        ("学生账号需要\n", "zhuxiao", "注销"),
        ("初步\n", "jianli", "建立"),
    ] {
        eng.reset();
        eng.set_context(Some(ctx));
        let out = type_letters(&eng, py);
        assert_eq!(
            top_text(&out),
            want,
            "No-AI paired regression ctx={ctx:?} input={py}"
        );
    }

    // 2) 高歧义精确整句在无明确学校线索时，目标同音整句备选须在首页前 5 位内一键可见
    for (py, want_alt) in [
        ("wobuxiangzhuxiao", "我不想住校"),
        ("woshibuxiangrangtazhuxiao", "我是不想让他住校"),
        ("womenxuexiaokeyizhuxiao", "我们学校可以住校"),
        ("gaozhongshengxuyaozhuxiao", "高中生需要住校"),
    ] {
        eng.reset();
        eng.set_context(Some(""));
        let out = type_letters(&eng, py);
        let top5: Vec<&str> = out["view"]["visible_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .take(5)
            .filter_map(|c| c["text"].as_str())
            .collect();
        assert!(
            top5.contains(&want_alt),
            "input={py} should show contrast sentence {want_alt:?} in top5, got {top5:?}"
        );
    }

    // 3) 真实本地大模型（Qwen2.5 / Qwen3）配对验收：含连打/分段一致、受事 O-V、紧邻二跳不反杀、换行断行
    if let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") {
        if ImeEngine::llm_supported() {
            let _turn = real_model_test_turn();
            let model_name = std::path::Path::new(&model)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let (tx, rx) = mpsc::channel();
            let tx = Mutex::new(tx);
            eng.set_notify(Some(Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            })));
            eng.configure(r#"{"ai_enabled":true}"#).unwrap();
            eng.load_llm(std::path::Path::new(&model), 0).expect("load model");
            let wait_and_view = |ctx: &str, py: &str| -> Value {
                eng.reset();
                eng.set_context(Some(ctx));
                let _ = type_letters(&eng, py);
                let deadline = std::time::Instant::now() + Duration::from_secs(15);
                while eng.ai_result_pending() && std::time::Instant::now() < deadline {
                    let _ = rx.recv_timeout(Duration::from_millis(50));
                }
                json(&eng.refresh_after_ai())
            };
            for (ctx, py, want) in [
                ("学生账号需要", "zhuxiao", "注销"),
                ("学生账户需要", "zhuxiao", "注销"),
                ("学生学籍需要", "zhuxiao", "注销"),
                ("这个学生账号需要", "zhuxiao", "注销"),
                ("学生需要", "zhuxiao", "住校"),
                ("", "xueshengzhanghaoxuyaozhuxiao", "学生账号需要注销"),
                ("", "haiziyaozhuxiaoshoujihao", "孩子要注销手机号"),
                ("", "gonglixuyaozhuxiao", "公立需要住校"),
                ("", "gonglihaoxiangxuyaozhuxiao", "公立好像需要住校"),
                ("已经修复", "bingbianyihao", "并编译好"),
                ("初步", "jianli", "建立"),
                ("生活", "zili", "自理"),
                ("诺贝尔", "hepingjiang", "和平奖"),
                ("汽车在高速公路上", "xingshi", "行驶"),
                ("多读书对身心", "youyi", "有益"),
                ("这门传统手工", "jiyi", "技艺"),
                ("行政", "quanli", "权力"),
                ("", "buxiangranghaizishoushang", "不想让孩子受伤"),
                ("", "wobuxiangranghaizishoushang", "我不想让孩子受伤"),
                ("", "haizishoushangyoudongxi", "孩子手上有东西"),
                ("我想去\n", "chongsheng", "重生"),
                ("高中都要\n", "zhuxiao", "注销"),
                ("学生账号需要\n", "zhuxiao", "注销"),
            ] {
                let view = wait_and_view(ctx, py);
                let got = view["visible_candidates"][0]["text"]
                    .as_str()
                    .unwrap_or("");
                assert_eq!(
                    got, want,
                    "LLM({model_name}) paired regression ctx={ctx:?} input={py}"
                );
            }
            // 模型刷新后，高歧义整句备选仍稳定位于前 5 位内
            for (py, want_alt) in [
                ("wobuxiangzhuxiao", "我不想住校"),
                ("woshibuxiangrangtazhuxiao", "我是不想让他住校"),
                ("womenxuexiaokeyizhuxiao", "我们学校可以住校"),
                ("gaozhongshengxuyaozhuxiao", "高中生需要住校"),
            ] {
                let view = wait_and_view("", py);
                let top5: Vec<&str> = view["visible_candidates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .take(5)
                    .filter_map(|c| c["text"].as_str())
                    .collect();
                assert!(
                    top5.contains(&want_alt),
                    "LLM({model_name}) input={py} should keep {want_alt:?} visible in top5, got {top5:?}"
                );
            }
            eng.unload_llm();
        }
    }
}

#[test]
fn colloquial_endings_survive_rerank_and_commit() {
    // 按键逐个送入，检查首帧、异步刷新和真实提交。分段输入的期望值只含尚未上屏的部分。
    let cases = [
        ("", "fulianwu", "妇联五"),
        ("", "neirongliba", "内容里吧"),
        ("", "kuaidigaimingtianle", "快递改明天了"),
        ("", "kuaidiyougaimingtianle", "快递又改明天了"),
        ("", "zheshizaqujian", "这是咋取件"),
        // 换主语、时间、语气或动作，验证组合能力。
        ("", "wenjianliba", "文件里吧"),
        ("", "wenzhangliba", "文章里吧"),
        ("", "neironglima", "内容里吗"),
        ("", "huiyigaimingtianle", "会议改明天了"),
        ("", "kuaidigaihoutianle", "快递改后天了"),
        ("", "zaqujian", "咋取件"),
        ("", "zenmequjian", "怎么取件"),
        ("", "zenmejijian", "怎么寄件"),
        // 同音的名词、带宾语的动作、原有整词不能被句尾规则强拆。
        ("", "wozenmeshenghuo", "我怎么生活"),
        ("", "zenmefahuo", "怎么发货"),
        ("", "jiagequjian", "价格区间"),
        ("", "qujianma", "取件码"),
        ("", "qujian", "区间"),
        ("", "fulianwuguan", "妇联无关"),
        ("", "gaimingzile", "改名字了"),
        ("", "yinggaimingtianle", "应该明天了"),
        ("", "mutouliba", "木头篱笆"),
        ("", "zheshizaqujianta", "这是咋去见他"),
        // 同一句话在不同位置提交前缀。
        ("这是咋", "qujian", "取件"),
        ("这是", "zaqujian", "咋取件"),
        ("内容", "liba", "里吧"),
        ("快递", "gaimingtianle", "改明天了"),
        ("快递", "yougaimingtianle", "又改明天了"),
        ("妇联", "wu", "五"),
    ];
    let fallback = repo_root().join("platforms/ios/Resources/fallback_lexicon.bin");
    let mut paths = vec![lexicon_path()];
    if fallback.is_file() {
        paths.push(fallback);
    }
    for path in paths {
        for with_model in [false, true] {
            let eng = ImeEngine::open(&path, None).expect("open lexicon");
            let (tx, rx) = mpsc::channel();
            let _turn = if with_model {
                let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") else { continue };
                if !ImeEngine::llm_supported() {
                    continue;
                }
                let turn = real_model_test_turn();
                let tx = Mutex::new(tx);
                eng.set_notify(Some(Arc::new(move || {
                    let _ = tx.lock().unwrap().send(());
                })));
                eng.load_llm(std::path::Path::new(&model), 4).expect("load model");
                Some(turn)
            } else {
                None
            };
            eng.configure(&format!(r#"{{"ai_enabled":{with_model}}}"#)).unwrap();
            for (ctx, py, want) in cases {
                eng.reset();
                eng.set_context(Some(ctx));
                let initial = type_letters(&eng, py);
                assert_eq!(top_text(&initial), want, "{path:?} initial {ctx:?} {py}");
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while eng.ai_result_pending() && std::time::Instant::now() < deadline {
                    let _ = rx.recv_timeout(Duration::from_millis(50));
                }
                assert!(!eng.ai_result_pending(), "timeout {ctx:?} {py}");
                let view = json(&eng.refresh_after_ai());
                assert_eq!(view["visible_candidates"][0]["text"], want, "{path:?} {ctx:?} {py}");
                assert_eq!(view["composed_full_sentence"], want, "preview {ctx:?} {py}");
                let commit = json(&eng.key(IME_KEY_SPACE, 0));
                assert_eq!(commit["action"], "commit", "{ctx:?} {py}");
                assert_eq!(commit["text"], want, "commit {ctx:?} {py}");
            }
            if with_model {
                eng.unload_llm();
            }
        }
    }
}

#[test]
fn colloquial_endings_adversarial_and_top5_alternatives() {
    // 验证句尾构式校准的泛化能力、反例不误伤（发火/颓废/收获/该/全部无/换行边界），
    // 以及日常高歧义整句对（如「他怎么发货/发火」「你咋发货/发火」「他咋发火了/发货了」）在无模型与大模型下均稳居前 5 候选。
    // 「公司里吗 / 公司立马」「系统里吗 / 系统立马」都说得通：前者像说完了的问句，后者像没说完的半句，不规定大模型选哪个。
    let exact_both_modes = [
        // 泛化正例：改期重括（改下+周一）、开业改明天、句尾「而」让位「二」、增补方位词「评论里吧/文档里吧」
        ("", "kaiyegaimingtianle", "开业改明天了"),
        ("", "kuaidigaixiazhouyile", "快递改下周一了"),
        ("", "nezhaer", "哪吒二"),
        ("", "heishenhuaer", "黑神话二"),
        ("", "diyibuer", "第一部二"),
        ("", "pinglunliba", "评论里吧"),
        ("", "wendangliba", "文档里吧"),
        // 反例防护：疑问词后高频同音词、无主语/副词「该」、非序号词尾「全部无」、换行清上下文边界
        ("", "nizenmetuifei", "你怎么颓废"),
        ("", "tazenmetuifei", "他怎么颓废"),
        ("他今年怎么", "shouhuo", "收获"),
        ("", "yegaimingtianle", "也该明天了"),
        ("", "dougaimingtianle", "都该明天了"),
        ("", "quanbuwu", "全部无"),
        ("全部", "wu", "无"),
        ("这是咋\n", "qujian", "区间"),
    ];
    let exact_llm_only = [
        ("", "jintiangaizhoumole", "今天该周末了"),
    ];
    // 规则必须排在首位；打开大模型后只要求前两位：「怎么收获 / 怎么收货」都说得通；
    // 「封神二」官方的 Q5_0 模型文件会排在「风神而」后面（差 0.8 nat），自己量化的文件排得对
    let exact_by_rules = [
        ("", "zenmeshouhuo", "怎么收获"),
        ("", "fengshener", "封神二"),
    ];
    let top5_pairs = [
        ("tazenmefahuo", "他怎么发货", "他怎么发火"),
        ("nizafahuo", "你咋发货", "你咋发火"),
        ("tazafahuole", "他咋发火了", "他咋发货了"),
        ("tazenmefahuole", "他怎么发火了", "他怎么发货了"),
        ("nizenmetuifei", "你怎么颓废", "你怎么退费"),
        ("zenmeshouhuo", "怎么收获", "怎么收货"),
        ("gongsilima", "公司里吗", "公司立马"),
        ("xitonglima", "系统里吗", "系统立马"),
        ("shoujilima", "手机里吗", "手机立马"),
        ("neirongliba", "内容里吧", "内容篱笆"),
        ("neironglima", "内容里吗", "内容立马"),
        ("zheshizaqujian", "这是咋取件", "这是咋区间"),
    ];

    for with_model in [false, true] {
        let eng = ImeEngine::open(&lexicon_path(), None).expect("open lexicon");
        let (tx, rx) = mpsc::channel();
        let _turn = if with_model {
            let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") else { continue };
            if !ImeEngine::llm_supported() {
                continue;
            }
            let turn = real_model_test_turn();
            let tx = Mutex::new(tx);
            eng.set_notify(Some(Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            })));
            eng.load_llm(std::path::Path::new(&model), 4).expect("load model");
            Some(turn)
        } else {
            None
        };
        eng.configure(&format!(r#"{{"ai_enabled":{with_model}}}"#)).unwrap();

        let wait_view = |ctx: &str, py: &str| {
            eng.reset();
            eng.set_context(Some(ctx));
            let _ = type_letters(&eng, py);
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while eng.ai_result_pending() && std::time::Instant::now() < deadline {
                let _ = rx.recv_timeout(Duration::from_millis(50));
            }
            assert!(!eng.ai_result_pending(), "timeout {ctx:?} {py}");
            json(&eng.refresh_after_ai())
        };

        for (ctx, py, want) in exact_both_modes {
            let view = wait_view(ctx, py);
            assert_eq!(
                view["visible_candidates"][0]["text"], want,
                "with_model={with_model} ctx={ctx:?} py={py}"
            );
        }
        if with_model {
            for (ctx, py, want) in exact_llm_only {
                let view = wait_view(ctx, py);
                assert_eq!(
                    view["visible_candidates"][0]["text"], want,
                    "llm ctx={ctx:?} py={py}"
                );
            }
        }
        for (ctx, py, want) in exact_by_rules {
            let view = wait_view(ctx, py);
            let allowed = if with_model { 2 } else { 1 };
            assert!(
                (0..allowed).any(|i| view["visible_candidates"][i]["text"] == want),
                "with_model={with_model} ctx={ctx:?} py={py} 前 {allowed} 位里没有「{want}」"
            );
        }
        for (py, a, b) in top5_pairs {
            let view = wait_view("", py);
            let top5: Vec<&str> = view["visible_candidates"]
                .as_array()
                .unwrap()
                .iter()
                .take(5)
                .filter_map(|c| c["text"].as_str())
                .collect();
            assert!(
                top5.contains(&a) && top5.contains(&b),
                "with_model={with_model} py={py} should keep both {a:?} and {b:?} in top5, got {top5:?}"
            );
        }

        if with_model {
            eng.unload_llm();
        }
    }
}

#[test]
fn aspectual_adverb_bonus_only_applies_to_attested_verbs() {
    // 防止「已/刚/先/快」等体副词误给副词或纯名词（如 `极其/机器/汽车/材料/天气`）叠高额动作奖分，
    // 导致 `yijiqi` 错出不成话的「已极其」或 `yiqiche`/`gangcailiao` 错出「已汽车/刚材料」，同时保住真实动结短语。
    let exact_both_modes = [
        ("", "yijiqi", "以极其"),
        ("", "yijiqikuaidesudu", "以极其快的速度"),
        ("", "yiqiche", "一汽车"),
        ("", "gangcailiao", "钢材料"),
        ("", "gangshoushiwan", "刚收拾完"),
        ("", "gangbianyihao", "刚编译好"),
        ("代码", "yibianyihao", "已编译好"),
        ("", "xianzhengliyixia", "先整理一下"),
    ];
    let exact_llm_only = [
        ("", "yijiqixiangguan", "以及其相关"),
        ("", "yijiqixiangguanxuanxiang", "以及其相关选项"),
    ];

    for with_model in [false, true] {
        let eng = ImeEngine::open(&lexicon_path(), None).expect("open lexicon");
        let (tx, rx) = mpsc::channel();
        let _turn = if with_model {
            let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") else { continue };
            if !ImeEngine::llm_supported() {
                continue;
            }
            let turn = real_model_test_turn();
            let tx = Mutex::new(tx);
            eng.set_notify(Some(Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            })));
            eng.load_llm(std::path::Path::new(&model), 4).expect("load model");
            Some(turn)
        } else {
            None
        };
        eng.configure(&format!(r#"{{"ai_enabled":{with_model}}}"#)).unwrap();

        let wait_view = |ctx: &str, py: &str| {
            eng.reset();
            eng.set_context(Some(ctx));
            let _ = type_letters(&eng, py);
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while eng.ai_result_pending() && std::time::Instant::now() < deadline {
                let _ = rx.recv_timeout(Duration::from_millis(50));
            }
            assert!(!eng.ai_result_pending(), "timeout {ctx:?} {py}");
            json(&eng.refresh_after_ai())
        };

        for (ctx, py, want) in exact_both_modes {
            let view = wait_view(ctx, py);
            assert_eq!(
                view["visible_candidates"][0]["text"], want,
                "with_model={with_model} ctx={ctx:?} py={py}"
            );
        }
        // `yijiqi` 首页前 3 必须依次给出「以极其」「已集齐」「以及」，且不应把不成话的「已极其」排在前 5
        let yijiqi_view = wait_view("", "yijiqi");
        let top5: Vec<&str> = yijiqi_view["visible_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .take(5)
            .filter_map(|c| c["text"].as_str())
            .collect();
        assert_eq!(top5[0], "以极其");
        assert_eq!(top5[1], "已集齐");
        assert_eq!(top5[2], "以及");
        assert!(!top5.contains(&"已极其"), "yijiqi top5 should not contain 已极其, got {top5:?}");

        if with_model {
            for (ctx, py, want) in exact_llm_only {
                let view = wait_view(ctx, py);
                assert_eq!(
                    view["visible_candidates"][0]["text"], want,
                    "llm ctx={ctx:?} py={py}"
                );
            }
            eng.unload_llm();
        }
    }
}

#[test]
fn unified_evidence_channel_prevents_historical_regressions() {
    // 永久锁死曾被后续调权打回的 4 类历史复现：
    // 1) 0c2 中心语素动宾（补快递费 / 不要补快递费）与 0a 离合动宾（游了半小时泳）经 TransitionScore 统一汇入直接证据通道；
    // 2) 离合动宾禁止把 bg(吃饭, 完) 误投射给不合语法的 `*吃饭完了`，保住「吃饭晚了 / 都吃饭晚了」；
    // 3) 候选池第 1c 轮高置信单段替补优先于多段笛卡尔积 + 介词处所透明桥接，保住「汽车在高速公路上行驶」。
    let cases = [
        ("", "bukuaidifei", "补快递费"),
        ("", "buyaobukuaidifei", "不要补快递费"),
        ("", "youlebanxiaoshiyong", "游了半小时泳"),
        ("", "chifanwanle", "吃饭晚了"),
        ("", "douchifanwanle", "都吃饭晚了"),
        ("", "qichezaigaosugonglushangxingshi", "汽车在高速公路上行驶"),
    ];
    for with_model in [false, true] {
        let eng = ImeEngine::open(&lexicon_path(), None).expect("open lexicon");
        let (tx, rx) = mpsc::channel();
        let _turn = if with_model {
            let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") else { continue };
            if !ImeEngine::llm_supported() {
                continue;
            }
            let turn = real_model_test_turn();
            let tx = Mutex::new(tx);
            eng.set_notify(Some(Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            })));
            eng.load_llm(std::path::Path::new(&model), 4).expect("load model");
            Some(turn)
        } else {
            None
        };
        eng.configure(&format!(r#"{{"ai_enabled":{with_model}}}"#)).unwrap();

        for (ctx, py, want) in cases {
            eng.reset();
            eng.set_context(Some(ctx));
            let initial = type_letters(&eng, py);
            assert_eq!(top_text(&initial), want, "initial with_model={with_model} py={py}");
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while eng.ai_result_pending() && std::time::Instant::now() < deadline {
                let _ = rx.recv_timeout(Duration::from_millis(50));
            }
            assert!(!eng.ai_result_pending(), "timeout py={py}");
            let view = json(&eng.refresh_after_ai());
            assert_eq!(
                view["visible_candidates"][0]["text"], want,
                "final with_model={with_model} py={py}"
            );
        }

        if with_model {
            eng.unload_llm();
        }
    }
}

#[test]
fn polyphone_reading_emission_and_preverb_action_evidence() {
    // 1) 极端不对称多音词次要读音的贝叶斯发射先验（`bian'yi -> 便宜`、`da'zhao -> 打着`、`xie'guan -> 血管` 等）：
    //    防止端侧小模型仅凭汉字序列把主读音（`pian'yi` / `da'zhe` / `xue'guan`）词频误算到次要读音上，
    //    同时不伤及正常主读音（`pian'yi -> 便宜`）与 4 字成语整词（`bian'yi'xing'shi -> 便宜行事`）。
    // 2) `0c3 (1)` 体副词 + 词库实证动作动词（`先+编译`）汇入直接证据通道：
    //    中性上文（`好的，修吧，修完以后|`、`修完以后|`、`那我们|`）下稳定输出「还是先编译」，
    //    强生物语境（`病毒|`）下端侧模型仍正常翻回「还是先变异」。
    let both_models_cases = [
        ("", "ranhouyegeiwobianyi", "然后也给我编译"),
        ("代码改好后", "ranhouyegeiwobianyi", "然后也给我编译"),
        ("", "geiwobianyi", "给我编译"),
        ("", "ranhouyegeiwopianyi", "然后也给我便宜"),
        ("", "bianyixingshi", "便宜行事"),
        ("团战", "dazhaohaole", "大招好了"),
        ("帮我", "xieguan", "协管"),
        ("", "haishixianbianyi", "还是先编译"),
        ("好的，修吧，修完以后", "haishixianbianyi", "还是先编译"),
        ("修完以后", "haishixianbianyi", "还是先编译"),
        ("那我们", "haishixianbianyi", "还是先编译"),
    ];
    for with_model in [false, true] {
        let eng = ImeEngine::open(&lexicon_path(), None).expect("open lexicon");
        let (tx, rx) = mpsc::channel();
        let mut model_name = String::new();
        let _turn = if with_model {
            let Some(model) = std::env::var_os("IME_LLM_TEST_MODEL") else { continue };
            if !ImeEngine::llm_supported() {
                continue;
            }
            model_name = std::path::Path::new(&model)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let turn = real_model_test_turn();
            let tx = Mutex::new(tx);
            eng.set_notify(Some(Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            })));
            eng.load_llm(std::path::Path::new(&model), 4).expect("load model");
            Some(turn)
        } else {
            None
        };
        eng.configure(&format!(r#"{{"ai_enabled":{with_model}}}"#)).unwrap();

        let wait_top = |ctx: &str, py: &str| -> String {
            eng.reset();
            eng.set_context(Some(ctx));
            let _ = type_letters(&eng, py);
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            while eng.ai_result_pending() && std::time::Instant::now() < deadline {
                let _ = rx.recv_timeout(Duration::from_millis(50));
            }
            assert!(!eng.ai_result_pending(), "timeout ctx={ctx:?} py={py}");
            let view = json(&eng.refresh_after_ai());
            view["visible_candidates"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_string()
        };

        for (ctx, py, want) in both_models_cases {
            assert_eq!(
                wait_top(ctx, py),
                want,
                "with_model={with_model} ({model_name}) ctx={ctx:?} py={py}"
            );
        }

        if with_model && model_name.contains("qwen2.5") {
            assert_eq!(
                wait_top("病毒", "haishixianbianyi"),
                "还是先变异",
                "qwen2.5 biological context must still pick 还是先变异"
            );
            assert_eq!(
                wait_top("得", "shuidou"),
                "水痘",
                "qwen2.5 reading emission prior must protect 水痘 from 谁都"
            );
        }

        if with_model {
            assert_eq!(
                wait_top("", "kuaidizenmegaidizhi"),
                "快递怎么改地址",
                "fused 怎么改 + demonstrative 该地址 guard must produce 快递怎么改地址 ({model_name})"
            );

            // 空闲态下一词异步重排（复用已常驻的本地模型，零额外内存）：
            // 首次调用立即返回 Bigram 首帧并派发后台任务；通知到达后再次调用命中缓存返回重排结果。
            eng.reset();
            eng.set_context(Some("这台电脑的"));
            let _first: Vec<String> =
                serde_json::from_str(&eng.predict_next(8)).expect("valid json array");
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while eng.next_words_ai_pending() && std::time::Instant::now() < deadline {
                let _ = rx.recv_timeout(Duration::from_millis(50));
            }
            assert!(
                !eng.next_words_ai_pending(),
                "next-word async rerank timed out ({model_name})"
            );
            let reranked: Vec<String> =
                serde_json::from_str(&eng.predict_next(8)).expect("valid json array");
            assert!(!reranked.is_empty());
            assert_ne!(
                reranked[0], "显卡",
                "异步本地模型重排应把更自然的电脑属性词提到首位 ({model_name}): {reranked:?}"
            );
            // 再次查询命中缓存：不再挂起异步任务
            assert!(!eng.next_words_ai_pending());
        }

        if with_model {
            eng.unload_llm();
        }
    }
}

#[test]
fn visible_candidates_preserve_two_backups_and_homophone_ramp_protects_common_words() {
    let eng = engine();

    // 1) 同音词主动改选 1 次后，句内加分受 2.0 档位约束，绝不长期压过高频常用词（审计 4.2）
    eng.reset();
    let mut sess_haishi = type_letters(&eng, "haishi");
    let cands_h = sess_haishi["view"]["visible_candidates"].as_array().unwrap();
    if let Some(pos) = cands_h.iter().position(|c| c["text"] == "海事") {
        let _ = json(&eng.select_candidate(pos));
    } else {
        // 翻查全部候选点选「海事」
        let all = json(&eng.candidates(0, 40));
        if let Some(pos) = all["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .position(|c| c["text"] == "海事")
        {
            let _ = json(&eng.select_candidate(pos));
        }
    }
    eng.reset();
    sess_haishi = type_letters(&eng, "haishishuoshujutongbu");
    assert_eq!(
        top_text(&sess_haishi),
        "还是说数据同步",
        "偶选 1 次「海事」后，不应在长句里长期压过「还是说数据同步」"
    );

    // 2) 实际可见候选栏（非仅内部候选池）保留至少 2 条备选整句，daluzaishou 必须在前五可见「大陆在售」（审计 4.3 & 4.9）
    eng.reset();
    let dalu = type_letters(&eng, "daluzaishou");
    let top5: Vec<&str> = dalu["view"]["visible_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .take(5)
        .filter_map(|c| c["text"].as_str())
        .collect();
    assert!(
        top5.contains(&"大陆在售"),
        "daluzaishou 必须在真实可见前 5 位保留「大陆在售」，实际: {top5:?}"
    );

    // 3) 九宫格带触屏边缘落点提示的 C ABI / 引擎入口可正常容错并回退
    eng.reset();
    assert!(eng.configure(r#"{"t9_mode":true}"#).is_ok());
    for ch in ['6', '4', '4', '2'] {
        let _ = json(&eng.t9_key_with_touch(ch as u32, 0, 0.0));
    }
    let out = json(&eng.t9_key_with_touch('5' as u32, '6' as u32, 1.35));
    let t9_top5: Vec<&str> = out["view"]["visible_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .take(5)
        .filter_map(|c| c["text"].as_str())
        .collect();
    assert!(
        t9_top5.contains(&"你好"),
        "t9_key_with_touch 边缘落点提示(5->6)应在可见前 5 位捞回「你好」，实际: {t9_top5:?}"
    );
}
