#!/usr/bin/env python3
"""星语同题对比：同一份 nova-eval.tsv，星语本体与本引擎各回放一遍，
用星语官方打分器评分，输出逐句 diff。

用法：
  python scripts/xingyu_compare.py [句数上限] [--no-nova]
    不传 / 0：全量 5736 句（慢，发版前用）
    正整数：只跑前 N 句（日常快速验证）
    --no-nova：两侧都关模型，只比规则基线（最快）

口径（两侧一致）：自然码双拼、带上文、Nova gpt2 模型、beam 20、不开 Qwen；
本引擎走产品实际后端 tree_lm（与星语同源），不用旧 llama.cpp 后端。
产物写到 data/eval/compare/。
"""
import csv
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NOVA_EVAL = Path(os.environ.get("NOVA_EVAL_DIR", "D:/WorkSpace/nova-eval"))
DATA = NOVA_EVAL / "data" / "nova-eval.tsv"
OUT = ROOT / "data" / "eval" / "compare"
OUT.mkdir(parents=True, exist_ok=True)

args = [a for a in sys.argv[1:] if not a.startswith("--")]
no_nova = "--no-nova" in sys.argv
limit = int(args[0]) if args else 0

XINGYU_REPLAY = ROOT / "tools" / "xingyu-replay" / "target" / "release" / "xingyu-replay.exe"
RUST_REPLAY = ROOT / "tools" / "rust-replay" / "target" / "release" / "rust-replay.exe"


def run(cmd, log_path, env=None):
    e = dict(os.environ)
    if env:
        e.update(env)
    with log_path.open("w", encoding="utf-8") as log:
        print("  $", " ".join(str(c) for c in cmd[:4]), "...", flush=True)
        r = subprocess.run([str(c) for c in cmd], stdout=log, stderr=subprocess.STDOUT, env=e)
    if r.returncode != 0:
        print(f"命令失败（退出码 {r.returncode}），见 {log_path}")
        sys.exit(r.returncode)


def score(out_file, score_file, data_file):
    with score_file.open("w", encoding="utf-8") as f:
        subprocess.run(
            [sys.executable, "-m", "nova_eval.score", "--json", "--data", str(data_file), str(out_file)],
            cwd=str(NOVA_EVAL), stdout=f, check=True,
        )


def main():
    print("===== 1/4 星语回放 =====")
    xcmd = [XINGYU_REPLAY, DATA, OUT / "xingyu_out.tsv",
            "--context-prop", "nova_lm_history", "--wait", "3"]
    if limit > 0:
        xcmd += ["--limit", str(limit)]
    run(xcmd, OUT / "xingyu.log")

    print("===== 2/4 本引擎回放 =====")
    env = {}
    if not no_nova:
        model = "C:/Users/ABC/AppData/Local/RustAiPinyinIME/local_llm/models/nova-1-gpt2.gguf"
        charmap = "C:/Users/ABC/AppData/Local/RustAiPinyinIME/local_llm/models/nova-gpt2-v1-charmap.tsv"
        env = {
            "NOVA_EVAL_NOVA": "1", "NOVA_EVAL_NOVA_ENGINE": "gpt2",
            "NOVA_EVAL_NOVA_MODEL": "nova-1-gpt2", "NOVA_EVAL_NOVA_MODEL_PATH": model,
            "NOVA_EVAL_NOVA_CHARMAP": charmap, "NOVA_EVAL_NOVA_INPROC": "1",
            # 走产品实际后端 tree_lm（与星语同源，beam 20 与星语公布口径一致）。
            # 旧 llama.cpp 后端会 NoKvSlot / 词库整句失效，结果无效，不要用它对比。
            "NOVA_EVAL_NOVA_BACKEND": "tree",
            "NOVA_EVAL_NOVA_PROMPT_PREFIX": "", "NOVA_EVAL_NOVA_BEAM": "20",
            "NOVA_EVAL_NOVA_TOPK": "256", "NOVA_EVAL_NOVA_TIMEOUT_MS": "3000",
            "NOVA_EVAL_WAIT_SEC": "20",
        }
    rcmd = [RUST_REPLAY, DATA, OUT / "rust_out.tsv", "zrm", "off", "ctx", str(limit)]
    run(rcmd, OUT / "rust.log", env)

    print("===== 3/4 打分 =====")
    # limit 模式下先切出已测 id 的子集，避免未测句子按空计分污染指标。
    ids = set()
    for p in (OUT / "xingyu_out.tsv", OUT / "rust_out.tsv"):
        for line in p.open(encoding="utf-8"):
            if "\t" in line:
                ids.add(line.split("\t", 1)[0])
    data_for_score = DATA
    if limit > 0:
        data_for_score = OUT / f"nova-eval-{limit}.tsv"
        with DATA.open(encoding="utf-8") as src, data_for_score.open("w", encoding="utf-8") as dst:
            header = src.readline()
            dst.write(header)
            for line in src:
                if line.split("\t", 1)[0] in ids:
                    dst.write(line)
    score(OUT / "xingyu_out.tsv", OUT / "xingyu_score.json", data_for_score)
    score(OUT / "rust_out.tsv", OUT / "rust_score.json", data_for_score)
    for name in ("xingyu", "rust"):
        d = json.loads((OUT / f"{name}_score.json").read_text(encoding="utf-8"))
        a = d["all"]
        print(f"  {name}: 整句全对 {a['exact']}/{a['n']} = {a['exact_rate']*100:.2f}%, "
              f"字正确率 {a['char_acc']*100:.2f}%")

    print("===== 4/4 逐句 diff =====")
    def load(p):
        d = {}
        for line in p.open(encoding="utf-8"):
            if "\t" in line:
                i, t = line.rstrip("\n").split("\t", 1)
                d[i] = t
        return d
    x, r = load(OUT / "xingyu_out.tsv"), load(OUT / "rust_out.tsv")
    all_rows = list(csv.DictReader(data_for_score.open(encoding="utf-8"), delimiter="\t", quoting=csv.QUOTE_NONE))
    by_id = {row["id"]: row for row in all_rows}
    # 只统计实际跑过的句子：limit 模式下全量打分器的 0 分没有意义。
    tested = sorted(set(x) | set(r), key=lambda i: int(i))
    rows = [by_id[i] for i in tested if i in by_id]
    table = str.maketrans({"她": "他", "它": "他", "地": "的", "得": "的"})
    def ok(got, gold):
        return got.replace("其它", "其他").translate(table) == gold.replace("其它", "其他").translate(table)
    both = xonly = ronly = neither = 0
    diffs = []
    for row in rows:
        i, gold = row["id"], row["sentence"]
        xo, ro = ok(x.get(i, ""), gold), ok(r.get(i, ""), gold)
        if xo and ro:
            both += 1
        elif xo:
            xonly += 1
            diffs.append((i, gold, x.get(i, ""), r.get(i, "")))
        elif ro:
            ronly += 1
        else:
            neither += 1
    n = len(rows) or 1
    print(f"句数 {len(rows)}")
    print(f"双侧都对    {both:5} ({both/n*100:.2f}%)")
    print(f"仅星语对    {xonly:5} ({xonly/n*100:.2f}%)  <- 本引擎待改进")
    print(f"仅本引擎对  {ronly:5} ({ronly/n*100:.2f}%)")
    print(f"双侧都错    {neither:5} ({neither/n*100:.2f}%)")
    with (OUT / "diff.tsv").open("w", encoding="utf-8") as f:
        f.write("id\t标准\t星语\t本引擎\n")
        for i, gold, xt, rt in diffs:
            f.write(f"{i}\t{gold}\t{xt}\t{rt}\n")
    print(f"待改进清单: {OUT / 'diff.tsv'} ({len(diffs)} 句)")


if __name__ == "__main__":
    main()
