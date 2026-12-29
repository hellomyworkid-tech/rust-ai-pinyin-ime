#!/usr/bin/env python3
"""Nova 20 句体感测试：冷启动口径 vs 逐键体感口径。

两种口径都走产品实际后端 tree_lm（与星语同源），beam 20 + 上文 + gpt2：

  - 冷启动：只在最后一键算一次，每句清树。测"单帧最坏情况"吞吐，全量评测用它。
  - 逐键体感：每键都投递 Nova 请求，中间键按击键间隔等待但不采纳结果
    （generation 丢弃），只有末键采纳。tree_lm 会让在途 beam 跑完写前缀缓存，
    末键命中缓存只算增量——这是用户真实打字的体感。

输出每句首选文字、总耗时、末键延迟（p50/p95），并用官方打分器打分。
产物写到 data/eval/perf20/（已 gitignore 的 data/eval/compare/ 之下）。

用法：
  python scripts/nova_perf_20.py [击键间隔ms]   默认 80ms
"""
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NOVA_EVAL = Path(os.environ.get("NOVA_EVAL_DIR", "D:/WorkSpace/nova-eval"))
DATA = NOVA_EVAL / "data" / "nova-eval.tsv"
OUT = ROOT / "data" / "eval" / "compare" / "perf20"
OUT.mkdir(parents=True, exist_ok=True)

REPLAY = ROOT / "tools" / "rust-replay" / "target" / "release" / "rust-replay.exe"
MODEL = "C:/Users/ABC/AppData/Local/RustAiPinyinIME/local_llm/models/nova-1-gpt2.gguf"
CHARMAP = "C:/Users/ABC/AppData/Local/RustAiPinyinIME/local_llm/models/nova-gpt2-v1-charmap.tsv"
INTERVAL = int(sys.argv[1]) if len(sys.argv) > 1 else 80


def base_env():
    env = dict(os.environ)
    env.update({
        "NOVA_EVAL_NOVA": "1", "NOVA_EVAL_NOVA_ENGINE": "gpt2",
        "NOVA_EVAL_NOVA_MODEL": "nova-1-gpt2", "NOVA_EVAL_NOVA_MODEL_PATH": MODEL,
        "NOVA_EVAL_NOVA_CHARMAP": CHARMAP, "NOVA_EVAL_NOVA_INPROC": "1",
        "NOVA_EVAL_NOVA_BACKEND": "tree", "NOVA_EVAL_NOVA_PROMPT_PREFIX": "",
        "NOVA_EVAL_NOVA_BEAM": "20", "NOVA_EVAL_NOVA_TOPK": "256",
        "NOVA_EVAL_NOVA_TIMEOUT_MS": "3000", "NOVA_EVAL_WAIT_SEC": "20",
    })
    return env


def run(label, subset, env):
    out = OUT / f"{label}.tsv"
    log = OUT / f"{label}.log"
    proc = subprocess.run(
        [str(REPLAY), str(subset), str(out), "zrm", "off", "ctx", "20"],
        capture_output=True, text=True, env=env,
    )
    text = proc.stdout + proc.stderr
    log.write_text(text, encoding="utf-8")
    if proc.returncode != 0:
        print(f"[{label}] 失败：\n{text[-1500:]}")
        sys.exit(1)
    total = re.search(r"done: \d+ cases in ([\d.]+)s", text)
    lat = re.search(r"last-key latency:.*?p50=(\d+).*?p95=(\d+).*?avg=(\d+)", text)
    print(f"[{label}] 总耗时 {total.group(1)}s" if total else f"[{label}] 耗时未知", end="")
    if lat:
        print(f"  末键延迟 p50={lat.group(1)}ms p95={lat.group(2)}ms avg={lat.group(3)}ms")
    else:
        print()
    return out


def score(out, subset):
    # 用 20 句子集打分，避免全量 5736 句里未测的按空计分污染指标。
    r = subprocess.run(
        [sys.executable, "-m", "nova_eval.score", "--json", "--data", str(subset), str(out)],
        cwd=str(NOVA_EVAL), capture_output=True, text=True,
    )
    if r.returncode != 0:
        print("打分失败:", r.stderr[-800:])
        return None
    d = json.loads(r.stdout)["all"]
    return d


def main():
    for p in (DATA, REPLAY, Path(MODEL), Path(CHARMAP)):
        if not p.exists():
            print(f"缺少资产: {p}")
            sys.exit(1)
    subset = OUT / "subset20.tsv"
    with DATA.open(encoding="utf-8") as src, subset.open("w", encoding="utf-8") as dst:
        for i, line in enumerate(src):
            if i > 20:
                break
            dst.write(line)

    print(f"20 句 Nova 体感测试（tree_lm + beam20 + gpt2 + 上文），击键间隔 {INTERVAL}ms\n")
    cold = run("cold", subset, base_env())
    per_key_env = base_env()
    per_key_env["NOVA_EVAL_PER_KEY"] = "1"
    per_key_env["NOVA_EVAL_KEY_INTERVAL_MS"] = str(INTERVAL)
    perkey = run("perkey", subset, per_key_env)

    print("\n===== 准确率（官方打分器） =====")
    for label, out in (("冷启动", cold), ("逐键体感", perkey)):
        d = score(out, subset)
        if d:
            print(f"{label}: 整句 {d['exact']}/{d['n']}={d['exact_rate']*100:.1f}%  "
                  f"字正确率 {d['char_acc']*100:.2f}%")
    print(f"\n产物: {OUT}")


if __name__ == "__main__":
    main()
