//! tree_lm 后端「只放 KV、保留权重」的回归测试（需要真实模型与垫片，默认跳过）。
//!
//! ```text
//! IME_NOVA_TREE_TEST_MODEL=/path/to/nova-1-lite.gguf \
//!     cargo test --release -p ime-llm --features nova-tree --test tree_release -- --nocapture
//! ```
//!
//! 垫片（`nova_tree_shim.dll` / `libnova_tree_shim.dylib`）按 `NovaTreeScorer::load` 的候选路径找，
//! 放在模型同目录即可。
//!
//! 断言两件事：
//! 1. `release_context()` 真的放掉 KV（首次返回字节数 > 0，紧接着第二次返回 0）；
//! 2. 重建之后同一条前缀、同一批 target 的 logprob 与释放前**逐位相同**——KV 只是缓存，
//!    重建（`TreeLM::init_kv` + 从 root 重算）不能改变分数，否则 iOS 上「收起键盘」
//!    会悄悄改变候选排序，而且不会有任何崩溃提示。
#![cfg(feature = "nova-tree")]

use ime_ai::{NovaScoreSession, NovaScorer};
use ime_llm::NovaTreeScorer;
use std::path::Path;

/// 走一遍「begin → 两层 append → logprob」，返回所有 logprob。
/// 释放前后各调一次，序列必须完全一致。
fn score_once(scorer: &NovaTreeScorer, base: &[i64], targets: &[i64]) -> Vec<f64> {
    let mut session: Box<dyn NovaScoreSession> = scorer.begin(base).expect("begin 失败");
    let root = session.root();
    let first = session.append(&[(root, targets[0])]).expect("append 第一层失败");
    let children: Vec<(usize, i64)> = targets[1..].iter().map(|&t| (first[0], t)).collect();
    let nodes = session.append(&children).expect("append 第二层失败");
    let mut out = Vec::new();
    out.extend(session.logprob(first[0], targets).expect("logprob 第一层失败"));
    out.extend(session.logprob(nodes[0], targets).expect("logprob 第二层失败"));
    out
}

#[test]
fn release_context_frees_kv_and_keeps_scores() {
    let Some(path) = std::env::var_os("IME_NOVA_TREE_TEST_MODEL").filter(|p| !p.is_empty()) else {
        eprintln!("跳过模型测试：未设置 IME_NOVA_TREE_TEST_MODEL");
        return;
    };
    let scorer = NovaTreeScorer::load(Path::new(&path), 1, 512).expect("加载 tree_lm 模型失败");
    let vocab = scorer.vocab_size() as i64;
    assert!(vocab > 1000, "词表大小异常：{vocab}");
    // 用任意合法 token 就够：这里验证的是「KV 重建前后同输入同输出」，不关心语义。
    let base = vec![vocab / 3, vocab / 5, vocab / 7];
    let targets = vec![vocab / 11, vocab / 13, vocab / 17];

    let before = score_once(&scorer, &base, &targets);

    let freed = scorer.release_context();
    assert!(freed > 0, "release_context 应当释放 KV / 掩码 / 计算缓冲");
    assert_eq!(scorer.release_context(), 0, "已经释放过，再放一次应当返回 0");

    let after = score_once(&scorer, &base, &targets);
    assert_eq!(before.len(), after.len());
    for (a, b) in before.iter().zip(after.iter()) {
        assert_eq!(
            a.to_bits(),
            b.to_bits(),
            "KV 重建后 logprob 必须逐位相同：{a} vs {b}"
        );
    }

    println!(
        "[tree release] 释放 {} KiB（cap 512），{} 个 logprob 释放前后逐位一致",
        freed / 1024,
        before.len()
    );
}