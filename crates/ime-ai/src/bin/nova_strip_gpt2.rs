//! 把星语 v1 `gpt2.gguf` 裁成 llama.cpp 主线可加载的 GGUF（只删 `ent.*`/`seg.*` 附加张量）。
//!
//! 用法：cargo run --release -p ime-ai --features managed-llm --bin nova-strip-gpt2 -- <src.gguf> <dest.gguf>

use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 2 {
        eprintln!("用法: nova-strip-gpt2 <原始 gpt2.gguf> <输出.gguf>");
        std::process::exit(2);
    }
    let src = PathBuf::from(&args[0]);
    let dest = PathBuf::from(&args[1]);
    match ime_ai::managed_llm::strip_nova_gpt2_extra_tensors(&src, &dest) {
        Ok(stripped) => {
            println!(
                "{} -> {}（{}）",
                src.display(),
                dest.display(),
                if stripped { "已裁掉 ent/seg 附加张量" } else { "无需裁剪，已复制" }
            );
        }
        Err(e) => {
            eprintln!("裁剪失败: {e}");
            std::process::exit(1);
        }
    }
}
