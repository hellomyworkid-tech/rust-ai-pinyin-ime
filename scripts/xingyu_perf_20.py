#!/usr/bin/env python3
"""星语 20 句体感测试：冷启动口径 vs 逐键体感口径。

与 scripts/nova_perf_20.py 用同一份 20 句子集、同样两种口径，便于直接对比：

  - 冷启动：不设击键间隔，连续逐键送码。星语 process_key 是同步的，
    末键延迟 = 最后一键 process_key 的耗时。
  - 逐键体感：每键之间 sleep 击键间隔（默认 80ms），末键延迟仍是末键
    process_key 耗时。星语逐键增量打分，间隔不影响结果，只影响总耗时。

注意口径差异：星语 process_key 同步返回时候选已就绪；本引擎是异步调度，
末键延迟测的是"末键按下到候选就绪"的墙钟时间。两者都对应"打完末键到候选出来"
的用户体感，但机制不同，对比时需说明。

产物写到 data/eval/compare/perf20/（已 gitignore）。

用法：
  python scripts/xingyu_perf_20.py [击键间隔ms]   默认 80ms
"""
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NOVA_EVAL = Path(os.environ.get("NOVA_EVAL_DIR", "D:/WorkSpace/nova-eval"))
OUT = ROOT / "data" / "eval" / "compare" / "perf20"
OUT.mkdir(parents=True, exist_ok=True)

REPLAY = ROOT / "tools" / "xingyu-replay" / "target" / "release" / "xingyu-replay.exe"
DLL = "C:/Program Files/Nova/nova-1.0.6.99/rime.dll"
SHARED = "C:/Program Files/Nova/nova-1.0.6.99/data"
SUBSET = OUT / "subset20.tsv"
INTERVAL = int(sys.argv[1]) if len(sys.argv) > 1 else 80


def run(label, extra):
    out = OUT / f"xingyu_{label}.tsv"
    log = OUT / f"xingyu_{label}.log"
    cmd = [str(REPLAY), str(SUBSET), str(out),
           "--dll", DLL, "--shared", SHARED,
           "--context-prop", "nova_lm_history", "--wait", "3"] + extra
    proc = subprocess.run(cmd, capture_output=True, text=True)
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


def score(out):
    r = subprocess.run(
        [sys.executable, "-m", "nova_eval.score", "--json", "--data", str(SUBSET), str(out)],
        cwd=str(NOVA_EVAL), capture_output=True, text=True,
    )
    if r.returncode != 0:
        print("打分失败:", r.stderr[-800:])
        return None
    return json.loads(r.stdout)["all"]


def main():
    for p in (SUBSET, REPLAY, Path(DLL), Path(SHARED)):
        if not p.exists():
            print(f"缺少资产: {p}")
            sys.exit(1)

    print(f"星语 20 句体感测试（gpt2 + 上文），击键间隔 {INTERVAL}ms\n")
    cold = run("cold", [])
    perkey = run("perkey", ["--key-interval", str(INTERVAL)])

    print("\n===== 准确率（官方打分器） =====")
    for label, out in (("冷启动", cold), ("逐键体感", perkey)):
        d = score(out)
        if d:
            print(f"{label}: 整句 {d['exact']}/{d['n']}={d['exact_rate']*100:.1f}%  "
                  f"字正确率 {d['char_acc']*100:.2f}%")
    print(f"\n产物: {OUT}")


if __name__ == "__main__":
    main()
