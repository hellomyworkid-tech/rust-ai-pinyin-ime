#!/usr/bin/env python3
"""生成 20 句中英混输小测试集（全拼 + 英文原样），用于分段混合解码的准确度/性能对比。

口径与 `data/eval/english_cases.tsv` / `test_seamless_bilingual_mixed_input` 一致：
全拼输入，英文词靠英文词库+音系学识别，规范大小写由词库给出。
TSV 列与 nova-eval.tsv 对齐：id / split / domain / sentence / zrm / pinyin / context。
回放工具用 `pinyin` 模式取 cols[5]（全拼列）逐键送码。
"""
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "data" / "eval" / "compare" / "perf20"
OUT.mkdir(parents=True, exist_ok=True)

# (上下文, 期望上屏文本, 全拼编码) —— 全拼串与文本逐段对应，无空格。
CASES = [
    ("", "我在用Rust写API", "wozaiyongrustxieapi"),
    ("", "这个bug很难修复", "zhegebughennanxiufu"),
    ("", "去GitHub下载opensource项目", "qugithubxiazaiopensourcexiangmu"),
    ("查一下", "CPU", "cpu"),
    ("我最近在学", "Python", "python"),
    ("这个项目是用", "Rust", "rust"),
    ("我们公司用的是", "Docker", "docker"),
    ("前端框架用的是", "React", "react"),
    ("手机上的", "App", "app"),
    ("代码里有一个", "bug", "bug"),
    ("缓存用的是", "Redis", "redis"),
    ("", "做一个PPT演示", "zuoyigepptyanshi"),
    ("", "打开Excel表格", "dakaiexcelbiaoge"),
    ("", "我在学Python编程", "wozaixuepythonbiancheng"),
    ("", "这个bug很难修", "zhegebughennanxiu"),
    ("", "先打开WiFi设置", "xiandakaiwifishezhi"),
    ("", "读取JSON文件", "duqujsonwenjian"),
    ("", "调用API接口", "diaoyongapijiekou"),
    ("", "给他发一个email", "geitafayigeemail"),
    ("", "这段Python代码", "zheduanpythondaima"),
]


def main():
    path = OUT / "mixed20.tsv"
    with path.open("w", encoding="utf-8", newline="") as f:
        f.write("id\tsplit\tdomain\tsentence\tzrm\tpinyin\tcontext\n")
        for i, (ctx, gold, code) in enumerate(CASES, 1):
            f.write(f"{i}\tmixed20\tmixed\t{gold}\t{code}\t{code}\t{ctx}\n")
    print(f"写入 {path}（{len(CASES)} 句，全拼模式）")


if __name__ == "__main__":
    main()
