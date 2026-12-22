use ime_lexicon::{CompiledLexicon, TrigramLm};
use std::path::PathBuf;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut arpa: Option<PathBuf> = None;
    let mut lexicon: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut verify_path: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--arpa" => {
                i += 1;
                arpa = args.get(i).map(PathBuf::from);
            }
            "--lexicon" => {
                i += 1;
                lexicon = args.get(i).map(PathBuf::from);
            }
            "--output" | "-o" => {
                i += 1;
                output = args.get(i).map(PathBuf::from);
            }
            "--verify" => {
                i += 1;
                verify_path = args.get(i).map(PathBuf::from);
            }
            other => {
                eprintln!("未知参数: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    if let Some(vp) = verify_path {
        let t0 = Instant::now();
        let loaded = TrigramLm::load_mmap(&vp).unwrap_or_else(|e| {
            eprintln!("加载失败 {}: {e}", vp.display());
            std::process::exit(1);
        });
        let mmap_elapsed = t0.elapsed();
        let tv = Instant::now();
        loaded.verify().unwrap_or_else(|e| {
            eprintln!("校验失败 {}: {e}", vp.display());
            std::process::exit(1);
        });
        let size_kb = std::fs::metadata(&vp).map(|m| m.len() / 1024).unwrap_or(0);
        println!("校验通过，三元语言模型镜像: {} ({size_kb} KB)", vp.display());
        println!(
            "  - 一元 / 二元 / 三元 : {} / {} / {}",
            loaded.unigram_count(),
            loaded.bigram_count(),
            loaded.trigram_count()
        );
        println!(
            "  - Mmap / 校验耗时    : {:?} / {:?}",
            mmap_elapsed,
            tv.elapsed()
        );
        return;
    }

    let (Some(arpa_path), Some(out_path)) = (arpa, output) else {
        eprintln!("用法: trigram-builder --arpa <lm_sc.arpa> [--lexicon <merged_lexicon.bin>] --output <trigram_lm.bin>\n      trigram-builder --verify <trigram_lm.bin>");
        std::process::exit(2);
    };

    let t0 = Instant::now();
    let lex = lexicon.map(|p| {
        eprintln!("正在加载词库以计算多音词读音先验: {}", p.display());
        CompiledLexicon::load_mmap(&p).unwrap_or_else(|e| {
            eprintln!("加载词库失败: {e}");
            std::process::exit(1);
        })
    });

    eprintln!("正在编译 ARPA 三元语言模型: {}", arpa_path.display());
    let bytes = TrigramLm::build_from_arpa(&arpa_path, lex.as_ref()).unwrap_or_else(|e| {
        eprintln!("编译失败: {e}");
        std::process::exit(1);
    });
    TrigramLm::write_atomic(&out_path, &bytes).unwrap_or_else(|e| {
        eprintln!("写入失败: {e}");
        std::process::exit(1);
    });

    let loaded = TrigramLm::load_mmap(&out_path).unwrap_or_else(|e| {
        eprintln!("回读校验失败: {e}");
        std::process::exit(1);
    });
    loaded.verify().unwrap_or_else(|e| {
        eprintln!("校验和失败: {e}");
        std::process::exit(1);
    });
    eprintln!(
        "完成: {} ({:.2} MB, {} uni / {} bi / {} tri, 耗时 {:.2}s)",
        out_path.display(),
        bytes.len() as f64 / (1024.0 * 1024.0),
        loaded.unigram_count(),
        loaded.bigram_count(),
        loaded.trigram_count(),
        t0.elapsed().as_secs_f64()
    );
}
